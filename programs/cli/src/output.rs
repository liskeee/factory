use std::io::{self, Write};

use contracts::{ConsentView, EntryView, Reply, ReportView, Response, StatusView, WorkView};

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
    }
}

fn status(status: &StatusView) -> String {
    match status {
        StatusView::Running { step } => format!("running {step}"),
        StatusView::WaitingForExecutor { step, reason } => {
            format!("waiting for an executor at {step}: {reason}")
        }
        StatusView::WaitingAnswer {
            step,
            question,
            recommendation,
        } => {
            let mut text =
                format!("waiting for the owner's answer at {step}\nquestion: {question}");
            if let Some(recommendation) = recommendation {
                text.push_str(&format!("\nrecommendation: {recommendation}"));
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
        } => format!("{step} visit {visit}: {description}"),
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
    text.push_str(&format!(
        "rounds used: {} of {}\n",
        view.rounds_used, view.round_limit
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
