use std::io::{self, Write};

use contracts::{
    ConsentView, EntryView, ExecutorView, ExportedFile, Failure, FlowView, HarnessView, LimitsView,
    ProjectView, Reply, ReportView, Response, SessionView, Spread, StatusView, WorkView,
};
use serde_json::json;

use crate::client;

// Standard output is written here alone, and flushed, since what stays in its buffer would fail
// unseen at the exit. A reader that is gone ends the output and leaves the command its status;
// any other write that fails is a failure of the command.
fn print(
    content: impl FnOnce(&mut io::StdoutLock<'static>) -> io::Result<()>,
) -> Result<(), Failure> {
    let mut out = io::stdout().lock();
    match content(&mut out).and_then(|()| out.flush()) {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => {
            Err(client::local(format!("standard output: {error}")))
        }
        _ => Ok(()),
    }
}

pub fn write(bytes: &[u8]) -> Result<(), Failure> {
    print(|out| out.write_all(bytes))
}

pub fn json(response: &Response) -> Result<(), Failure> {
    let object = serde_json::to_string(response).unwrap_or_default();
    print(|out| writeln!(out, "{object}"))
}

// the files are in the directory, so the object names each with its length alone
pub fn exported(files: &[ExportedFile]) -> Result<(), Failure> {
    let files: Vec<_> = files
        .iter()
        .map(|file| json!({"path": file.path, "bytes": file.content.len()}))
        .collect();
    let object = json!({"ok": {"reply": "export", "files": files}});
    print(|out| writeln!(out, "{object}"))
}

// the state of the executor, in the reply `status`, whose other fields only the engine knows
pub fn executor(view: &ExecutorView, as_json: bool) -> Result<(), Failure> {
    if !as_json {
        return write(executor_lines(view).as_bytes());
    }
    let object = json!({"ok": {"reply": "status", "engine": null, "executor": view,
        "suspended": null, "store_bytes": null, "last_backup": null, "findings": null}});
    print(|out| writeln!(out, "{object}"))
}

pub fn reply(reply: &Reply, done: &str, as_json: bool) -> Result<(), Failure> {
    if as_json {
        return json(&Response::Ok(reply.clone()));
    }
    print(|out| plain(out, reply, done))
}

fn plain(out: &mut impl Write, reply: &Reply, done: &str) -> io::Result<()> {
    match reply {
        // the command that asked for the stop says what it waits for
        Reply::Done | Reply::Stopping { .. } => writeln!(out, "{done}")?,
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
        Reply::Work(view) => write!(out, "{}", work(view))?,
        Reply::Works { works } => {
            for work in works {
                let status = status(&work.status);
                writeln!(
                    out,
                    "{}  {}  {}  {}  {}",
                    work.work,
                    work.project,
                    work.flow,
                    work.harness,
                    // the questions and the proposal of a status stand in the view of the work
                    status.lines().next().unwrap_or_default()
                )?;
            }
        }
        Reply::Files { files } => {
            let width = files.iter().map(|file| file.path.len()).max().unwrap_or(0);
            for file in files {
                writeln!(out, "{:<width$}  {}", file.path, file.changed_by)?;
            }
        }
        Reply::Content { content } => out.write_all(content)?,
        Reply::Export { files } => writeln!(out, "{} files", files.len())?,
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
        Reply::Project(view) => write!(out, "{}", project(view))?,
        Reply::HarnessAdded { harness } => writeln!(out, "added harness {harness}")?,
        Reply::Harnesses { harnesses } => write!(out, "{}", harness_lines(harnesses))?,
        Reply::Harness(view) => write!(out, "{}", harness(view))?,
        Reply::Executor(view) => write!(out, "{}", executor_lines(view))?,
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

// the line of the program and one for each session it runs
fn executor_lines(view: &ExecutorView) -> String {
    let mut lines = format!("executor: {}", view.state);
    if let Some(version) = &view.version {
        let sessions = match view.sessions.len() {
            1 => "1 session".into(),
            sessions => format!("{sessions} sessions"),
        };
        lines += &format!(", version {version}, {sessions}");
    }
    if view.stopped_by_owner {
        lines += ", stopped by the owner";
    }
    lines.push('\n');
    for session in &view.sessions {
        let (work, step) = (&session.work, &session.step);
        lines += &format!("session {work} {step}, {} s\n", session.seconds);
    }
    lines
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
                        .chain([format!("read {}", utc(limits.read_at))])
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

fn harness(view: &HarnessView) -> String {
    let origin = if view.built_in {
        "built in"
    } else {
        "added by the owner"
    };
    let mut text = format!("harness {} ({origin})\n", view.harness);
    match &view.reason {
        Some(reason) => text.push_str(&format!("state: held: {reason}\n")),
        None => text.push_str(&format!("state: {}\n", view.state)),
    }
    let program = view.program.as_deref();
    text.push_str(&format!(
        "program: {}\n",
        program.unwrap_or("none named on this machine")
    ));
    text.push_str(&format!(
        "sessions: {} of {}\nsession limit: {} (default {})\n",
        view.sessions_running, view.session_limit, view.session_limit, view.session_limit_default
    ));
    if view.classes.is_empty() {
        text.push_str("classes: the default model of the harness\n");
    } else {
        text.push_str("classes:\n");
        let width = view
            .classes
            .iter()
            .map(|class| class.class.len())
            .max()
            .unwrap_or(0);
        for class in &view.classes {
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
    let run_against = match view.versions_run_against.is_empty() {
        true => "none".to_string(),
        false => view.versions_run_against.join(", "),
    };
    text.push_str(&format!(
        "versions: run against {run_against}, installed {}\n",
        view.version_installed.as_deref().unwrap_or("unknown")
    ));
    text.push_str(&limits_block(view.limits.as_ref()));
    for warning in &view.warnings {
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
    let mut text = format!("limits, read {}:\n", utc(limits.read_at));
    for window in &limits.windows {
        text.push_str(&format!(
            "  {:width$}  {} % used, resets {}\n",
            window.window,
            window.used_percent,
            utc(window.resets_at)
        ));
    }
    text
}

// seconds since the Unix epoch as `YYYY-MM-DDTHH:MM:SSZ`, by the civil calendar of Howard Hinnant
fn utc(seconds: u64) -> String {
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    )
}

// a line whose value is absent says `none`
fn project(view: &ProjectView) -> String {
    let list = |words: &[String]| match words.is_empty() {
        true => "none".to_string(),
        false => words.join(", "),
    };
    let one = |word: &Option<String>| word.clone().unwrap_or_else(|| "none".into());
    let mut text = format!("project {}\nrepositories:\n", view.project);
    for (at, repository) in view.repositories.iter().enumerate() {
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
        list(&view.forbidden),
        list(&view.toolchains),
        list(&view.host_tools),
        one(&view.harness),
        one(&view.checking_harness),
        one(&view.default_flow),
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
                text.push_str(&format!(", resets {}", utc(*resets_at)));
            }
            text
        }
        StatusView::WaitingForHarness {
            step,
            harness,
            reason,
        } => format!("waiting for {harness} to be resumed at {step}: {reason}"),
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
        EntryView::Command { command, step, .. } => format!("owner: {command} at {step}"),
    }
}

fn report(report: &ReportView) -> String {
    let file = report.report.as_deref().unwrap_or("no report");
    format!("{} visit {}: {file}", report.step, report.visit)
}

fn work(view: &WorkView) -> String {
    let mut text = format!(
        "work {} (project {}, flow {}, harness {})\n",
        view.work, view.project, view.flow, view.harness
    );
    let repositories: Vec<String> = view
        .repositories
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
    if let Some(earlier) = &view.earlier {
        text.push_str(&format!("earlier work: {earlier}\n"));
    }
    text.push_str(&format!("status: {}\n", status(&view.status)));
    if let StatusView::Stopped { commands, .. } = &view.status {
        text.push_str(&format!("takes: {}\n", commands.join(", ")));
    }
    for left in &view.cleanup_left {
        text.push_str(&format!("cleanup left: {left}\n"));
    }
    if let Some(session) = &view.session {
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
    text.push_str(&format!(
        "rounds used: {} of {}\n",
        view.rounds_used, view.round_limit
    ));
    let usage = &view.usage;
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
    let outcome = &view.outcome;
    text.push_str(&format!(
        "outcome: {} rounds sent back, {} consents not passed, {} red checks, {} pull requests merged without a fix\n",
        outcome.rounds_back,
        outcome.consents_not_passed,
        outcome.red_checks,
        outcome.merged_without_fix
    ));
    let published = published(view);
    text.extend(published.iter().map(|line| format!("{line}\n")));
    for recorded in &view.commits {
        text.push_str(&format!(
            "recorded commit: {} {}\n",
            recorded.repository, recorded.commit
        ));
    }
    for warning in &view.warnings {
        text.push_str(&format!("warning: {warning}\n"));
    }
    text.push_str("history:\n");
    for item in &view.history {
        text.push_str(&format!("  {}\n", entry(item)));
    }
    if let Some(consent) = &view.consent {
        text.push_str(&consent_text(consent, &published));
    }
    text
}

// the branch of the work and its pull requests, which a consent step shows too
fn published(view: &WorkView) -> Vec<String> {
    let branch = view.branch.iter().map(|branch| format!("branch: {branch}"));
    let pull_requests = view.pull_requests.iter().map(|pull| {
        format!(
            "pull request: {} {}, checks {}",
            pull.repository, pull.url, pull.checks
        )
    });
    branch.chain(pull_requests).collect()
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
    text
}

#[cfg(test)]
mod tests {
    use super::utc;

    #[test]
    fn a_time_is_written_in_utc() {
        assert_eq!(utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(utc(1_796_114_412), "2026-12-01T08:40:12Z");
    }
}
