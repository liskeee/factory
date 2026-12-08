use std::collections::{BTreeMap, BTreeSet};

use contracts::{
    ConsentView, EntryView, FileView, PendingDecision, ReportView, RepositoryChoice,
    RepositoryCommit, StatusView, WorkView,
};
use domain::{Command, Entry, Origin, Status, StepKind, StopReason, Verdict, Work};

pub fn work_view(work: &Work, waiting: &BTreeMap<String, String>) -> WorkView {
    let name = |step: usize| work.flow.steps[step].name.clone();
    let status = match &work.status {
        Status::Ready { step } => match waiting.get(&work.id) {
            Some(reason) => StatusView::WaitingForExecutor {
                step: name(*step),
                reason: reason.clone(),
            },
            None => StatusView::Running { step: name(*step) },
        },
        Status::WaitingAnswer {
            step,
            question,
            recommendation,
        } => StatusView::WaitingAnswer {
            step: name(*step),
            question: question.clone(),
            recommendation: recommendation.clone(),
        },
        Status::WaitingConsent { step } => StatusView::WaitingConsent { step: name(*step) },
        Status::WaitingProposal { step, proposal } => StatusView::WaitingProposal {
            step: name(*step),
            proposal: proposal.clone(),
        },
        Status::Stopped { step, reason } => StatusView::Stopped {
            step: name(*step),
            stop: reason.id().into(),
            reason: stop_reason(work, reason),
            commands: reason.takes().iter().map(|c| c.id().into()).collect(),
        },
        Status::Ended { by_owner } => StatusView::Ended {
            outcome: if *by_owner { "cancelled" } else { "walked" }.into(),
            cleaned: work.cleanup.is_some(),
        },
    };
    let consent = match work.status {
        Status::WaitingConsent { step } => Some(consent_view(work, step)),
        _ => None,
    };
    WorkView {
        work: work.id.clone(),
        project: work.project.clone(),
        flow: work.flow.name.clone(),
        harness: work.harness.clone(),
        earlier: work.earlier.clone(),
        repositories: work
            .repositories
            .iter()
            .map(|repository| RepositoryChoice {
                name: repository.name.clone(),
                writable: repository.writable,
            })
            .collect(),
        status,
        rounds_used: work.rounds_used,
        round_limit: work.flow.rounds,
        commits: work
            .commits
            .iter()
            .map(|(repository, commit)| RepositoryCommit {
                repository: repository.clone(),
                commit: commit.clone(),
            })
            .collect(),
        history: work
            .history
            .iter()
            .map(|entry| entry_view(work, entry))
            .collect(),
        consent,
        cleanup_left: work.cleanup.clone().unwrap_or_default(),
    }
}

fn stop_reason(work: &Work, reason: &StopReason) -> String {
    match reason {
        StopReason::ConflictReturned { repository, base } => {
            format!("the conflict with {base} in {repository} returned")
        }
        StopReason::ChecksWithoutResult { cause } => format!("the checks gave no result: {cause}"),
        StopReason::PullRequestClosed { repository } => {
            format!("the pull request of {repository} was closed without a merge")
        }
        StopReason::HostingRefused { cause } => format!("the hosting refused: {cause}"),
        StopReason::RoundLimit => "the round limit is reached".into(),
        StopReason::NoWayBack => {
            "a step did not pass and the flow names no step to go back to".into()
        }
        StopReason::Unfinished => work
            .history
            .iter()
            .rev()
            .find_map(|entry| match entry {
                Entry::Unfinished {
                    fresh_starts,
                    reason,
                    ..
                } => Some(unfinished(*fresh_starts, reason)),
                _ => None,
            })
            .unwrap_or_else(|| "the step did not finish".into()),
    }
}

fn unfinished(fresh_starts: u32, reason: &str) -> String {
    format!("the step did not finish after {fresh_starts} fresh starts: {reason}")
}

fn verdict_name(verdict: &Verdict) -> &'static str {
    match verdict {
        Verdict::Passed => "passed",
        Verdict::NotPassed { .. } => "not passed",
        Verdict::Question { .. } => "question",
        Verdict::FlowProposal { .. } => "flow proposal",
    }
}

fn report_of(verdict: &Verdict) -> Option<String> {
    match verdict {
        Verdict::NotPassed { report } => report.clone(),
        Verdict::FlowProposal { report } => Some(report.clone()),
        _ => None,
    }
}

fn entry_view(work: &Work, entry: &Entry) -> EntryView {
    match entry {
        Entry::Step(run) => EntryView::Step {
            step: run.step.clone(),
            visit: run.visit,
            verdict: verdict_name(&run.verdict).into(),
            report: report_of(&run.verdict),
            files: run.files.clone(),
            commits: run
                .commits
                .iter()
                .map(|recorded| RepositoryCommit {
                    repository: recorded.repository.clone(),
                    commit: recorded.commit.clone(),
                })
                .collect(),
        },
        Entry::Consent {
            step,
            passed,
            remark,
        } => EntryView::Consent {
            step: step.clone(),
            passed: *passed,
            remark: remark.clone(),
        },
        Entry::Answer { file } => EntryView::Answer { file: file.clone() },
        Entry::Unfinished {
            step,
            visit,
            reason,
            ..
        } => EntryView::Unfinished {
            step: step.clone(),
            visit: *visit,
            description: format!("a session did not finish: {reason}"),
        },
        Entry::Remark { file } => EntryView::Remark { file: file.clone() },
        Entry::Stop { step, reason } => EntryView::Stop {
            step: step.clone(),
            stop: reason.id().into(),
            // the reason of an unfinished step stands in the entry before this one
            reason: match reason {
                StopReason::Unfinished => "the step did not finish".into(),
                other => stop_reason(work, other),
            },
        },
        Entry::Command {
            command,
            step,
            description,
        } => EntryView::Command {
            command: command.id().into(),
            step: step.clone(),
            description: description.clone(),
        },
    }
}

fn consent_view(work: &Work, consent: usize) -> ConsentView {
    let steps = &work.flow.steps;
    // a step of an earlier flow of the work that the flow does not hold reads as none
    let position = |name: &str| steps.iter().position(|step| step.name == name);
    let walked = work.since_last_consent();
    let mut last_reports: BTreeMap<usize, ReportView> = BTreeMap::new();
    let mut changed_files = BTreeSet::new();
    for entry in walked {
        match entry {
            Entry::Step(run) => {
                changed_files.extend(run.files.iter().cloned());
                if let Some(index) = position(&run.step)
                    && (steps[index].is_checking()
                        || matches!(steps[index].kind, StepKind::Operation(_)))
                {
                    let report = ReportView {
                        step: run.step.clone(),
                        visit: run.visit,
                        report: report_of(&run.verdict),
                    };
                    last_reports.insert(index, report);
                }
            }
            Entry::Answer { file } | Entry::Remark { file } => {
                changed_files.insert(file.clone());
            }
            Entry::Consent { .. }
            | Entry::Unfinished { .. }
            | Entry::Stop { .. }
            | Entry::Command { .. } => {}
        }
    }
    let history = &work.history;
    let rounds_used_by = history
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| match entry {
            // a way back the round limit held uses a round only once the owner retries it
            Entry::Step(run)
                if position(&run.step).is_some_and(|index| steps[index].back.is_some())
                    && run.conflicts.is_empty()
                    && matches!(run.verdict, Verdict::NotPassed { .. })
                    && (!matches!(history.get(index + 1), Some(Entry::Stop { .. }))
                        || matches!(
                            history.get(index + 2),
                            Some(Entry::Command {
                                command: Command::Retry,
                                ..
                            })
                        )) =>
            {
                Some(ReportView {
                    step: run.step.clone(),
                    visit: run.visit,
                    report: report_of(&run.verdict),
                })
            }
            _ => None,
        })
        .collect();
    ConsentView {
        step: steps[consent].name.clone(),
        walked: walked.iter().map(|entry| entry_view(work, entry)).collect(),
        last_reports: last_reports.into_values().collect(),
        checking_step_before: steps[..consent].iter().any(|step| step.is_checking()),
        rounds_used: work.rounds_used,
        round_limit: work.flow.rounds,
        rounds_used_by,
        changed_files: changed_files.into_iter().collect(),
    }
}

pub fn file_views(work: &Work) -> Vec<FileView> {
    work.files()
        .into_iter()
        .map(|(path, origin)| FileView {
            path,
            changed_by: match origin {
                Origin::Filing => "filing".into(),
                Origin::Step { step, visit } => format!("{step} visit {visit}"),
                Origin::Answer => "owner's answer".into(),
                Origin::Remark => "owner's remark".into(),
            },
        })
        .collect()
}

pub fn pending(work: &Work) -> Option<PendingDecision> {
    let name = |step: usize| &work.flow.steps[step].name;
    let (description, commands) = match &work.status {
        Status::WaitingAnswer {
            step,
            question,
            recommendation,
        } => {
            let recommended = recommendation
                .as_deref()
                .map(|text| format!(" (recommended: {text})"))
                .unwrap_or_default();
            (
                format!("{} asks: {question}{recommended}", name(*step)),
                vec![format!("factory answer {} <answer>", work.id)],
            )
        }
        Status::WaitingConsent { step } => (
            format!("consent at {}", name(*step)),
            vec![format!(
                "factory consent {} pass|fail [--remark <remark>]",
                work.id
            )],
        ),
        Status::WaitingProposal { step, proposal } => (
            format!("{} proposes a change of the flow: {proposal}", name(*step)),
            vec![
                format!("factory work flow {} <flow> [--at <step>]", work.id),
                format!("factory answer {} <answer>", work.id),
                format!("factory work end {}", work.id),
            ],
        ),
        Status::Stopped { step, reason } => (
            format!("stopped at {}: {}", name(*step), stop_reason(work, reason)),
            reason
                .takes()
                .iter()
                .map(|command| match (command, reason) {
                    (Command::Retry, StopReason::RoundLimit) => {
                        format!("factory work retry {} [--rounds <N>]", work.id)
                    }
                    (Command::Back, _) => {
                        format!(
                            "factory work back {} --to <step> --remark <remark>",
                            work.id
                        )
                    }
                    _ => format!("factory work {} {}", command.id(), work.id),
                })
                .collect(),
        ),
        _ => return None,
    };
    Some(PendingDecision {
        project: work.project.clone(),
        work: work.id.clone(),
        description,
        commands,
    })
}
