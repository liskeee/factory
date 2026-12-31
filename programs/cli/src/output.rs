use std::io::{self, Write};

use contracts::{
    ConsentView, EntryView, ExecutorView, Failure, FlowView, HarnessView, InterruptedSession,
    LimitsView, ReceiptView, Reply, ReportView, Response, SessionView, Spread, StatusView, utc,
};

use crate::{client, receipts};

// Standard output is written here alone, and flushed, since what stays in its buffer would fail
// unseen at the exit. A reader that is gone ends the output and leaves the command its status, and
// gives `false`; any other write that fails is a failure of the command.
fn print(
    content: impl FnOnce(&mut io::StdoutLock<'static>) -> io::Result<()>,
) -> Result<bool, Failure> {
    let mut out = io::stdout().lock();
    match content(&mut out).and_then(|()| out.flush()) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(false),
        Err(error) => Err(client::local(format!("standard output: {error}"))),
    }
}

pub fn write(bytes: &[u8]) -> Result<bool, Failure> {
    print(|out| out.write_all(bytes))
}

// Writes the object of `--json`. A command that changes the store tells its identity there, and a failure has the field
// always.
pub fn json(response: &Response, identity: Option<&str>) -> Result<bool, Failure> {
    let mut object = response.with_nulls();
    match response {
        Response::Refused(_) => object["refused"]["identity"] = identity.into(),
        Response::Ok(_) if identity.is_some() => object["ok"]["identity"] = identity.into(),
        Response::Ok(_) => {}
    }
    print(|out| writeln!(out, "{object}"))
}

pub fn reply(reply: Reply, done: &str, as_json: bool) -> Result<bool, Failure> {
    reply_to(None, reply, done, as_json)
}

// the same with the identity of the command that it answers
pub fn reply_to(
    identity: Option<&str>,
    reply: Reply,
    done: &str,
    as_json: bool,
) -> Result<bool, Failure> {
    if as_json {
        return json(&Response::Ok(reply), identity);
    }
    print(|out| {
        plain(out, &reply, done)?;
        match identity {
            Some(identity) => writeln!(out, "command {identity}"),
            None => Ok(()),
        }
    })
}

fn plain(out: &mut impl Write, reply: &Reply, done: &str) -> io::Result<()> {
    match reply {
        // the command that asked says what it did, what it waits for or where the files are, and it makes the state of
        // the executor a reply `status`
        Reply::Done | Reply::Stopping { .. } | Reply::Export { .. } | Reply::Executor { .. } => {
            writeln!(out, "{done}")?;
        }
        // with none the command says why
        Reply::Interrupted { sessions } if sessions.is_empty() => writeln!(out, "{done}")?,
        Reply::Interrupted { sessions } => {
            for session in sessions {
                writeln!(out, "{}", interrupted(session))?;
            }
        }
        // to a lookup alone: this program sends each command once, and gets none for it
        Reply::Receipt { .. } => write!(out, "{}", receipt(&receipts::view(reply)))?,
        Reply::Receipts { receipts } if receipts.is_empty() => {
            writeln!(out, "no command waits for a reply")?;
        }
        Reply::Receipts { receipts } => {
            let lines: Vec<_> = receipts.iter().map(receipt).collect();
            write!(out, "{}", lines.join("\n"))?;
        }
        Reply::Backup { path, bytes } => writeln!(out, "backed up to {path} ({bytes} bytes)")?,
        Reply::FlowAdded { flow } => writeln!(out, "added flow {flow}")?,
        Reply::Flow { text, .. } => match text.ends_with('\n') {
            true => write!(out, "{text}")?,
            false => writeln!(out, "{text}")?,
        },
        Reply::SkillAdded { skill } => writeln!(out, "added skill {skill}")?,
        Reply::Skills { skills } => {
            for skill in skills {
                let scope = skill.project.as_deref().unwrap_or("all projects");
                writeln!(out, "{} [{scope}]", skill.skill)?;
            }
        }
        Reply::StandingAnswerAdded { id } => writeln!(out, "added standing answer {id}")?,
        Reply::StandingAnswers { answers } => {
            for answer in answers {
                let scope = answer.project.as_deref().unwrap_or("all projects");
                writeln!(out, "{:>3}  [{scope}] {}", answer.id, answer.text)?;
            }
        }
        Reply::WorkFiled { work } => writeln!(out, "filed {work}")?,
        Reply::Work { .. } => write!(out, "{}", work(reply))?,
        Reply::Works { works } => {
            // the engine lists each child work directly below its parent
            let mut above = None;
            for work in works {
                let below = work.parent.is_some() && work.parent.as_ref() == above;
                if !below {
                    above = Some(&work.work);
                }
                writeln!(
                    out,
                    "{}{}  {}  {}  {}  {}",
                    if below { "  " } else { "" },
                    work.work,
                    work.project,
                    work.flow,
                    work.harness,
                    status_line(&work.status)
                )?;
            }
        }
        Reply::Files { files } => {
            let width = files.iter().map(|file| file.path.len()).max().unwrap_or(0);
            for file in files {
                writeln!(out, "{:<width$}  {}", file.path, file.changed_by)?;
            }
        }
        Reply::Content { content } => out.write_all(&content.0)?,
        Reply::Pending {
            decisions,
            harnesses,
        } => {
            if decisions.is_empty() && harnesses.is_empty() {
                writeln!(out, "nothing waits for the owner")?;
            }
            let works = decisions.iter().map(|decision| {
                let waiting = format!("{} {}", decision.project, decision.work);
                (waiting, &decision.description, &decision.commands)
            });
            let held = harnesses.iter().map(|held| {
                let waiting = format!("harness {}", held.harness);
                (waiting, &held.description, &held.commands)
            });
            for (waiting, description, commands) in works.chain(held) {
                writeln!(out, "{waiting}: {description}")?;
                for command in commands {
                    writeln!(out, "    {command}")?;
                }
            }
        }
        Reply::Flows {
            project,
            harness,
            flows,
        } => {
            // the cost is counted for one harness and one project, so a harness alone shows none
            let harness = project.as_ref().and(harness.as_deref());
            for flow in flows {
                write!(out, "{}", flow_text(flow, harness))?;
            }
        }
        Reply::Project { .. } => write!(out, "{}", project(reply))?,
        Reply::HarnessAdded { harness } => writeln!(out, "added harness {harness}")?,
        Reply::Harnesses { harnesses } => write!(out, "{}", harness_lines(harnesses))?,
        Reply::Harness { .. } => write!(out, "{}", harness(reply))?,
        Reply::Status {
            engine,
            executor,
            suspended,
            store_bytes,
            last_backup,
            findings,
        } => {
            if let Some(engine) = engine {
                writeln!(out, "engine: {}", program(&engine.state, &engine.version))?;
            }
            if let Some(executor) = executor {
                writeln!(out, "{}", executor_line(executor))?;
            }
            match (executor, suspended, store_bytes) {
                (Some(_), Some(suspended), Some(bytes)) => {
                    let not = if *suspended { "" } else { "not " };
                    writeln!(out, "factory work: {not}suspended\nstore: {bytes} bytes")?;
                    let backup = last_backup.as_deref().unwrap_or("none");
                    writeln!(out, "last backup: {backup}")?;
                    for finding in findings.iter().flatten() {
                        writeln!(out, "finding: {finding}")?;
                    }
                }
                // the sessions stand in the status of the executor alone
                (Some(executor), ..) if engine.is_none() => {
                    for session in executor.sessions.iter().flatten() {
                        let (work, step) = (&session.work, &session.step);
                        writeln!(out, "session {work} {step}, {} s", session.seconds)?;
                    }
                }
                _ => {}
            }
        }
        Reply::Readiness { ready, checks } => {
            for check in checks {
                writeln!(
                    out,
                    "{:<7}  {}: {}",
                    check.outcome, check.subject, check.description
                )?;
            }
            writeln!(out, "{}", if *ready { "ready" } else { "not ready" })?;
        }
    }
    Ok(())
}

pub fn interrupted(session: &InterruptedSession) -> String {
    let ended = match session.ended {
        true => "ended",
        false => "could not confirm the end of",
    };
    format!(
        "{ended} the session of {} at {}",
        session.work, session.step
    )
}

// a command with what became of it, where one that the engine never accepted has no state
fn receipt(view: &ReceiptView) -> String {
    let words: Vec<_> = view.command.iter().chain(&view.target).cloned().collect();
    let command = match words.is_empty() {
        true => String::new(),
        false => format!(": {}", words.join(" ")),
    };
    let (unknown, retry) = match view.retry_safe {
        true => ("never accepted", "safe"),
        false => ("not known to the restored store", "not safe"),
    };
    let mut lines = format!(
        "command {}{command}\nstate: {}\nretry: {retry}\n",
        view.identity,
        view.state.as_deref().unwrap_or(unknown),
    );
    match (&view.accepted_at, &view.sent_at) {
        (Some(accepted_at), _) => lines += &format!("accepted: {accepted_at}\n"),
        (None, Some(sent_at)) => lines += &format!("sent: {sent_at}\n"),
        (None, None) => {}
    }
    if let Some(failure) = &view.failure {
        lines += &format!("failure: {}: {}\n", failure.code, failure.description);
    }
    lines
}

fn program(state: &str, version: &Option<String>) -> String {
    match version {
        Some(version) => format!("{state}, version {version}"),
        None => state.into(),
    }
}

fn executor_line(view: &ExecutorView) -> String {
    let mut line = format!("executor: {}", program(&view.state, &view.version));
    match view.sessions.iter().flatten().count() {
        0 => {}
        1 => line += ", 1 session",
        sessions => line += &format!(", {sessions} sessions"),
    }
    if view.stopped_by_owner {
        line += ", stopped by the owner";
    }
    line
}

// columns divided by two spaces: the name, the state, the sessions of the limit and the limit state
fn harness_lines(harnesses: &[HarnessView]) -> String {
    let rows: Vec<[String; 4]> = harnesses
        .iter()
        .map(|view| {
            let limits = match &view.limits {
                None => "limits unknown".to_string(),
                Some(limits) => {
                    let windows: Vec<String> = limits
                        .windows
                        .iter()
                        .map(|window| format!("{} {} %", window.window, window.used_percent))
                        .chain([format!("read {}", limits.read_at)])
                        .collect();
                    windows.join(", ")
                }
            };
            [
                view.harness.clone(),
                view.state.clone(),
                format!("{} of {}", view.sessions_running, view.session_limit),
                limits,
            ]
        })
        .collect();
    let width = |column: usize| rows.iter().map(|row| row[column].len()).max().unwrap_or(0);
    let widths = [width(0), width(1), width(2)];
    rows.iter()
        .map(|row| {
            format!(
                "{:w0$}  {:w1$}  {:w2$}  {}\n",
                row[0],
                row[1],
                row[2],
                row[3],
                w0 = widths[0],
                w1 = widths[1],
                w2 = widths[2]
            )
        })
        .collect()
}

fn harness(reply: &Reply) -> String {
    let Reply::Harness {
        harness,
        built_in,
        state,
        reason,
        program,
        session_limit,
        session_limit_default,
        sessions_running,
        classes,
        versions_run_against,
        version_installed,
        limits,
        warnings,
    } = reply
    else {
        return String::new();
    };
    let origin = if *built_in {
        "built in"
    } else {
        "added by the owner"
    };
    let mut text = format!("harness {harness} ({origin})\n");
    match reason {
        Some(reason) => text.push_str(&format!("state: held: {reason}\n")),
        None => text.push_str(&format!("state: {state}\n")),
    }
    let program = program.as_deref();
    text.push_str(&format!(
        "program: {}\n",
        program.unwrap_or("none named on this machine")
    ));
    text.push_str(&format!(
        "sessions: {sessions_running} of {session_limit}\nsession limit: {session_limit} (default {session_limit_default})\n",
    ));
    if classes.is_empty() {
        text.push_str("classes: the default model of the harness\n");
    } else {
        text.push_str("classes:\n");
        let width = classes
            .iter()
            .map(|class| class.class.len())
            .max()
            .unwrap_or(0);
        for class in classes {
            let effort = class
                .effort
                .as_ref()
                .map_or_else(String::new, |effort| format!(", effort {effort}"));
            let overridden = if class.overridden {
                " (overridden)"
            } else {
                ""
            };
            text.push_str(&format!(
                "  {:width$}  {}{effort}{overridden}\n",
                class.class, class.model
            ));
        }
    }
    let run_against = match versions_run_against.is_empty() {
        true => "none".to_string(),
        false => versions_run_against.join(", "),
    };
    text.push_str(&format!(
        "versions: run against {run_against}, installed {}\n",
        version_installed.as_deref().unwrap_or("unknown")
    ));
    text.push_str(&limits_block(limits.as_ref()));
    for warning in warnings {
        text.push_str(&format!("warning: {warning}\n"));
    }
    text
}

fn limits_block(limits: Option<&LimitsView>) -> String {
    let Some(limits) = limits else {
        return "limits: unknown\n".into();
    };
    let width = limits
        .windows
        .iter()
        .map(|window| window.window.len())
        .max()
        .unwrap_or(0);
    let mut text = format!("limits, read {}:\n", limits.read_at);
    for window in &limits.windows {
        text.push_str(&format!(
            "  {:width$}  {} % used, resets {}\n",
            window.window, window.used_percent, window.resets_at
        ));
    }
    text
}

// a line whose value is absent says `none`
fn project(reply: &Reply) -> String {
    let Reply::Project {
        project,
        repositories,
        forbidden,
        toolchains,
        host_tools,
        harness,
        checking_harness,
        default_flow,
    } = reply
    else {
        return String::new();
    };
    let list = |words: &[String]| match words.is_empty() {
        true => "none".to_string(),
        false => words.join(", "),
    };
    let one = |word: &Option<String>| word.clone().unwrap_or_else(|| "none".into());
    let mut text = format!("project {project}\nrepositories:\n");
    for (at, repository) in repositories.iter().enumerate() {
        text.push_str(&format!(
            "  {}. {} {}, base {}, instructions {}\n",
            at + 1,
            repository.name,
            repository.address,
            repository.base,
            if repository.instructions {
                "set"
            } else {
                "none"
            }
        ));
    }
    text.push_str(&format!(
        "forbidden operations: {}\ntoolchains: {}\nhost tools: {}\nharness: {}\nchecking harness: {}\ndefault flow: {}\n",
        list(forbidden),
        list(toolchains),
        list(host_tools),
        one(harness),
        one(checking_harness),
        one(default_flow),
    ));
    text
}

// a flow with its usual cost where the request named a project and a harness
fn flow_text(flow: &FlowView, harness: Option<&str>) -> String {
    let default = if flow.default { ", default" } else { "" };
    let mut text = format!("{} ({}{default})\n", flow.flow, flow.level);
    let Some(harness) = harness else {
        return text;
    };
    let Some(cost) = &flow.cost else {
        text.push_str("  no data\n");
        return text;
    };
    let range = |spread: &Spread, unit: &str| {
        format!(
            "median {}{unit}, range {}{unit} to {}{unit}",
            spread.median, spread.min, spread.max
        )
    };
    let unknown = |count: u64, what: &str| {
        if count == 0 {
            String::new()
        } else {
            format!(", {count} {what} unknown")
        }
    };
    text.push_str(&format!("  {} works on {harness}\n", flow.works));
    let tokens = match (cost.tokens.median, cost.tokens.min, cost.tokens.max) {
        (Some(median), Some(min), Some(max)) => format!("median {median}, range {min} to {max}"),
        _ => "unknown".into(),
    };
    let lines = [
        format!(
            "tokens: {tokens}{}",
            unknown(cost.tokens.unknown_works, "works")
        ),
        format!("session time: {}", range(&cost.session_seconds, " s")),
        format!("work time: {}", range(&cost.work_seconds, " s")),
        format!("rounds sent back: {}", range(&cost.rounds_back, "")),
        format!(
            "consents not passed: {}",
            range(&cost.consents_not_passed, "")
        ),
        format!("red checks: {}", range(&cost.red_checks, "")),
        format!(
            "pull requests merged without a fix: {}",
            range(&cost.merged_without_fix, "")
        ),
        format!(
            "context at start: {}{}",
            match (
                cost.context_at_start.median,
                cost.context_at_start.min,
                cost.context_at_start.max
            ) {
                (Some(median), Some(min), Some(max)) =>
                    format!("median {median}, range {min} to {max}"),
                _ => "unknown".into(),
            },
            unknown(cost.context_at_start.unknown_sessions, "sessions")
        ),
    ];
    for line in lines {
        text.push_str(&format!("  {line}\n"));
    }
    text
}

// the record of a session at the end of its line of the history
fn session_text(session: &Option<SessionView>) -> String {
    let Some(session) = session else {
        return String::new();
    };
    let model = session
        .model
        .as_ref()
        .map_or_else(String::new, |model| format!(" {model}"));
    let tokens = session.tokens.map_or_else(
        || "tokens unknown".into(),
        |tokens| format!("{tokens} tokens"),
    );
    let context = session
        .context_at_start
        .map_or_else(String::new, |context| format!(", context {context}"));
    format!(
        "; session {}{model}, {}, {} s, {tokens}{context}",
        session.class,
        session.reason.replace('-', " "),
        session.seconds
    )
}

// without the questions and the proposal, which stand in the view of the work
pub fn status_line(view: &StatusView) -> String {
    status(view).lines().next().unwrap_or_default().to_string()
}

fn status(status: &StatusView) -> String {
    match status {
        StatusView::Running { step } => format!("running {step}"),
        StatusView::WaitingForExecutor { step, reason } => {
            format!("waiting for an executor at {step}: {reason}")
        }
        StatusView::WaitingForBudget { step, resets_at } => format!(
            "waiting for the request budget of the hosting at {step}, resets {}",
            utc(*resets_at)
        ),
        StatusView::WaitingForPlace { step, harness } => {
            format!("waiting for a free place on {harness} at {step}")
        }
        StatusView::WaitingForLimit {
            step,
            harness,
            resets_at,
        } => {
            let mut text = format!("waiting for the limit of {harness} to pass at {step}");
            if let Some(resets_at) = resets_at {
                text.push_str(&format!(", resets {resets_at}"));
            }
            text
        }
        StatusView::WaitingForHarness {
            step,
            harness,
            reason,
        } => format!("waiting for {harness} to be resumed at {step}: {reason}"),
        StatusView::WaitingForChildren { step } => format!("waiting for child works at {step}"),
        StatusView::Suspended { step } => {
            format!("suspended at {step}: factory work is suspended")
        }
        StatusView::WaitingAnswer { step, questions } => {
            let mut text = format!("waiting for the owner's answer at {step}");
            for (index, asked) in questions.iter().enumerate() {
                // one question stands unnumbered, several carry their number
                let number = match questions.len() {
                    1 => String::new(),
                    _ => format!(" {}", index + 1),
                };
                text.push_str(&format!("\nquestion{number}: {}", asked.question));
                if let Some(recommendation) = &asked.recommendation {
                    text.push_str(&format!("\nrecommendation{number}: {recommendation}"));
                }
            }
            text
        }
        StatusView::WaitingConsent { step } => format!("waiting for the owner's consent at {step}"),
        StatusView::WaitingProposal { step, proposal } => {
            format!(
                "waiting for the owner's word on a flow proposal at {step}\nproposal: {proposal}"
            )
        }
        StatusView::Stopped { step, reason, .. } => format!("stopped at {step}: {reason}"),
        StatusView::Ended { outcome, .. } if outcome == "cancelled" => "ended by the owner".into(),
        StatusView::Ended { .. } => "ended".into(),
    }
}

fn entry(entry: &EntryView) -> String {
    match entry {
        EntryView::Step {
            step,
            visit,
            verdict,
            report,
            files,
            commits,
            session,
        } => {
            let mut text = format!("{step} visit {visit}: {verdict}");
            if let Some(report) = report {
                text.push_str(&format!(", report {report}"));
            }
            if !files.is_empty() {
                text.push_str(&format!(" ({})", files.join(", ")));
            }
            for recorded in commits {
                text.push_str(&format!(
                    ", recorded {} {}",
                    recorded.repository, recorded.commit
                ));
            }
            text.push_str(&session_text(session));
            text
        }
        EntryView::Consent {
            step,
            passed,
            remark,
        } => {
            let verdict = if *passed { "passed" } else { "not passed" };
            match remark {
                Some(remark) => format!("{step}: {verdict} by the owner, remark {remark}"),
                None => format!("{step}: {verdict} by the owner"),
            }
        }
        EntryView::Answer { file } => format!("owner's answer {file}"),
        EntryView::Unfinished {
            step,
            visit,
            description,
            session,
        } => format!(
            "{step} visit {visit}: {description}{}",
            session_text(session)
        ),
        EntryView::Remark { file } => format!("owner's remark {file}"),
        EntryView::Stop { step, reason, .. } => format!("stopped at {step}: {reason}"),
        EntryView::Command { command, step, .. } if command == "pass" => {
            format!("owner: passed {step}")
        }
        EntryView::Command {
            command,
            step,
            description,
        } if command == "flow" || command == "harness" => {
            format!("owner: changed the {command} at {step} {description}")
        }
        EntryView::Command {
            command,
            step,
            description,
        } if command == "repository" => {
            format!("owner: gave the repository {description} at {step}")
        }
        EntryView::Command { command, step, .. } => format!("owner: {command} at {step}"),
    }
}

fn report(report: &ReportView) -> String {
    let file = report.report.as_deref().unwrap_or("no report");
    format!("{} visit {}: {file}", report.step, report.visit)
}

fn work(reply: &Reply) -> String {
    let Reply::Work {
        work,
        project,
        flow,
        harness,
        earlier,
        repositories,
        status: state,
        rounds_used,
        round_limit,
        commits,
        history,
        consent,
        cleanup_left,
        session,
        usage,
        outcome,
        branch,
        pull_requests,
        warnings,
        parent,
        children,
    } = reply
    else {
        return String::new();
    };
    let mut text = format!("work {work} (project {project}, flow {flow}, harness {harness})\n");
    if let Some(parent) = parent {
        text.push_str(&format!("parent: {parent}\n"));
    }
    let repositories: Vec<String> = repositories
        .iter()
        .map(|repository| {
            format!(
                "{} ({})",
                repository.name,
                if repository.writable {
                    "write"
                } else {
                    "read-only"
                }
            )
        })
        .collect();
    text.push_str(&format!("repositories: {}\n", repositories.join(", ")));
    if let Some(earlier) = earlier {
        text.push_str(&format!("earlier work: {earlier}\n"));
    }
    text.push_str(&format!("status: {}\n", status(state)));
    if let StatusView::Stopped { commands, .. } = state {
        text.push_str(&format!("takes: {}\n", commands.join(", ")));
    }
    for left in cleanup_left {
        text.push_str(&format!("cleanup left: {left}\n"));
    }
    if let Some(session) = session {
        let mut line = format!(
            "session: {} visit {}, {}, {}, {} s",
            session.step,
            session.visit,
            session.class,
            session.reason.replace('-', " "),
            session.seconds
        );
        if let Some(tokens) = session.tokens {
            line.push_str(&format!(", {tokens} tokens so far"));
        }
        text.push_str(&format!("{line}\n"));
    }
    text.push_str(&format!("rounds used: {rounds_used} of {round_limit}\n"));
    let total = match usage.unknown_sessions {
        0 => usage.tokens.to_string(),
        1 => format!("at least {} (1 session unknown)", usage.tokens),
        unknown => format!("at least {} ({unknown} sessions unknown)", usage.tokens),
    };
    text.push_str(&format!(
        "tokens: {total}, repeated sessions {}\n",
        usage.repeated_tokens
    ));
    if let Some(with_children) = usage.tokens_with_children {
        text.push_str(&format!("tokens with child works: {with_children}\n"));
    }
    text.push_str(&format!("session time: {} s\n", usage.session_seconds));
    text.push_str(&format!("work time: {} s\n", usage.work_seconds));
    text.push_str(&format!(
        "outcome: {} rounds sent back, {} consents not passed, {} red checks, {} pull requests merged without a fix\n",
        outcome.rounds_back,
        outcome.consents_not_passed,
        outcome.red_checks,
        outcome.merged_without_fix
    ));
    // the branch of the work and its pull requests, which a consent step shows too
    let branch = branch.iter().map(|branch| format!("branch: {branch}"));
    let pull_requests = pull_requests.iter().map(|pull| {
        format!(
            "pull request: {} {}, checks {}",
            pull.repository, pull.url, pull.checks
        )
    });
    let published: Vec<String> = branch.chain(pull_requests).collect();
    text.extend(published.iter().map(|line| format!("{line}\n")));
    for recorded in commits {
        text.push_str(&format!(
            "recorded commit: {} {}\n",
            recorded.repository, recorded.commit
        ));
    }
    let children = children.as_deref().unwrap_or_default();
    if !children.is_empty() {
        text.push_str("child works:\n");
    }
    for child in children {
        let status = status_line(&child.status);
        text.push_str(&format!("  {} {status}\n", child.work));
    }
    for warning in warnings {
        text.push_str(&format!("warning: {warning}\n"));
    }
    text.push_str("history:\n");
    for item in history {
        text.push_str(&format!("  {}\n", entry(item)));
    }
    if let Some(consent) = consent {
        text.push_str(&consent_text(consent, &published));
    }
    text
}

fn consent_text(consent: &ConsentView, published: &[String]) -> String {
    let mut text = format!(
        "consent {} shows:\n  walked since the previous consent:\n",
        consent.step
    );
    for item in &consent.walked {
        text.push_str(&format!("    {}\n", entry(item)));
    }
    if !consent.checking_step_before {
        text.push_str("  no checking step stands before this consent\n");
    }
    if !consent.last_reports.is_empty() {
        text.push_str("  last report of each checking step and operation:\n");
        for item in &consent.last_reports {
            text.push_str(&format!("    {}\n", report(item)));
        }
    }
    text.push_str(&format!(
        "  rounds used: {} of {}\n",
        consent.rounds_used, consent.round_limit
    ));
    for item in &consent.rounds_used_by {
        text.push_str(&format!("    {}\n", report(item)));
    }
    text.extend(published.iter().map(|line| format!("  {line}\n")));
    text.push_str("  files changed since the previous consent:\n");
    for file in &consent.changed_files {
        text.push_str(&format!("    {file}\n"));
    }
    for file in &consent.deleted_files {
        text.push_str(&format!("    {file} deleted\n"));
    }
    let child_works = consent.child_works.as_deref().unwrap_or_default();
    if !child_works.is_empty() {
        text.push_str("  child works to start:\n");
    }
    for listed in child_works {
        let number = format!("    {}. ", listed.entry);
        // the lines of a request stand below its first one
        let next = format!("\n{}", " ".repeat(number.len()));
        let request = listed.request.trim().replace('\n', &next);
        text.push_str(&format!("{number}{request}\n"));
    }
    text
}

#[cfg(test)]
mod tests {
    use contracts::{EngineView, ExecutorSession};

    use super::*;

    #[test]
    fn a_status_with_no_word_of_the_engine_shows_no_session_of_the_executor() {
        let session = ExecutorSession {
            work: "w1".into(),
            step: "Build".into(),
            seconds: 40,
        };
        let status = Reply::Status {
            engine: Some(EngineView {
                state: "stopped".into(),
                version: None,
            }),
            executor: Some(ExecutorView {
                state: "running".into(),
                version: Some("1.0.0".into()),
                stopped_by_owner: false,
                sessions: Some(vec![session]),
            }),
            suspended: None,
            store_bytes: None,
            last_backup: None,
            findings: None,
        };
        let mut out = Vec::new();
        plain(&mut out, &status, "").unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "engine: stopped\nexecutor: running, version 1.0.0, 1 session\n"
        );
    }
}
