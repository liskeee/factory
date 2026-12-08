use std::io::{self, Write};

use contracts::{
    ConsentView, EntryView, FlowView, ProjectView, Reply, ReportView, Response, SessionView,
    Spread, StatusView, WorkView,
};

pub fn json(response: &Response) {
    println!("{}", serde_json::to_string(response).unwrap_or_default());
}

pub fn reply(reply: &Reply, done: &str, as_json: bool) {
    if as_json {
        json(&Response::Ok(reply.clone()));
        return;
    }
    match reply {
        Reply::Done => println!("{done}"),
        Reply::FlowAdded { flow } => println!("added flow {flow}"),
        Reply::Flow { text, .. } => match text.ends_with('\n') {
            true => print!("{text}"),
            false => println!("{text}"),
        },
        Reply::SkillAdded { skill } => println!("added skill {skill}"),
        Reply::Skills { skills } => {
            for skill in skills {
                let scope = skill.project.as_deref().unwrap_or("all projects");
                println!("{} [{scope}]", skill.skill);
            }
        }
        Reply::StandingAnswerAdded { id } => println!("added standing answer {id}"),
        Reply::StandingAnswers { answers } => {
            for answer in answers {
                let scope = answer.project.as_deref().unwrap_or("all projects");
                println!("{:>3}  [{scope}] {}", answer.id, answer.text);
            }
        }
        Reply::WorkFiled { work } => println!("filed {work}"),
        Reply::Work(view) => print!("{}", work(view)),
        Reply::Files { files } => {
            let width = files.iter().map(|file| file.path.len()).max().unwrap_or(0);
            for file in files {
                println!("{:<width$}  {}", file.path, file.changed_by);
            }
        }
        Reply::Content { content } => {
            let _ = io::stdout().write_all(content);
        }
        Reply::Export { files } => println!("{} files", files.len()),
        Reply::Pending { decisions } => {
            if decisions.is_empty() {
                println!("nothing waits for the owner");
            }
            for decision in decisions {
                println!(
                    "{} {}: {}",
                    decision.project, decision.work, decision.description
                );
                for command in &decision.commands {
                    println!("    {command}");
                }
            }
        }
        Reply::Flows { harness, flows, .. } => {
            for flow in flows {
                print!("{}", flow_text(flow, harness.as_deref()));
            }
        }
        Reply::Project(view) => print!("{}", project(view)),
    }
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
        } if command == "flow" => format!("owner: changed the flow at {step} {description}"),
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
    for recorded in &view.commits {
        text.push_str(&format!(
            "recorded commit: {} {}\n",
            recorded.repository, recorded.commit
        ));
    }
    text.push_str("history:\n");
    for item in &view.history {
        text.push_str(&format!("  {}\n", entry(item)));
    }
    if let Some(consent) = &view.consent {
        text.push_str(&consent_text(consent));
    }
    text
}

fn consent_text(consent: &ConsentView) -> String {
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
    text.push_str("  files changed since the previous consent:\n");
    for file in &consent.changed_files {
        text.push_str(&format!("    {file}\n"));
    }
    text
}
