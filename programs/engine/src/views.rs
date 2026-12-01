use std::collections::{BTreeMap, BTreeSet};

use contracts::{
    ConsentView, EntryView, FileView, PendingDecision, ReportView, RepositoryChoice,
    RepositoryCommit, StatusView, WorkView,
};
use domain::{Entry, Origin, Status, StepKind, StopReason, Verdict, Work};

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
        Status::Stopped { step, reason } => StatusView::Stopped {
            step: name(*step),
            reason: stop_reason(work, *reason),
        },
        Status::Ended => StatusView::Ended,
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
    }
}

fn stop_reason(work: &Work, reason: StopReason) -> String {
    match reason {
        StopReason::RoundLimit => "the round limit is reached".into(),
        StopReason::NoWayBack => {
            "a step did not pass and the flow names no step to go back to".into()
        }
        StopReason::Unfinished => match work.history.last() {
            Some(Entry::Unfinished {
                fresh_starts,
                reason,
                ..
            }) => unfinished(*fresh_starts, reason),
            _ => "the step did not finish".into(),
        },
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
    }
}

fn report_of(verdict: &Verdict) -> Option<String> {
    match verdict {
        Verdict::NotPassed { report } => report.clone(),
        _ => None,
    }
}

fn entry_view(work: &Work, entry: &Entry) -> EntryView {
    match entry {
        Entry::Step(run) => EntryView::Step {
            step: work.flow.steps[run.step].name.clone(),
            round: run.round,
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
            step: work.flow.steps[*step].name.clone(),
            passed: *passed,
            remark: remark.clone(),
        },
        Entry::Answer { file } => EntryView::Answer { file: file.clone() },
        Entry::Unfinished {
            step,
            round,
            fresh_starts,
            reason,
        } => EntryView::Unfinished {
            step: work.flow.steps[*step].name.clone(),
            round: *round,
            description: unfinished(*fresh_starts, reason),
        },
    }
}

fn consent_view(work: &Work, consent: usize) -> ConsentView {
    let steps = &work.flow.steps;
    let walked = work.since_last_consent();
    let mut last_reports: BTreeMap<usize, ReportView> = BTreeMap::new();
    let mut changed_files = BTreeSet::new();
    for entry in walked {
        match entry {
            Entry::Step(run) => {
                changed_files.extend(run.files.iter().cloned());
                if steps[run.step].is_checking()
                    || matches!(steps[run.step].kind, StepKind::Operation(_))
                {
                    let report = ReportView {
                        step: steps[run.step].name.clone(),
                        round: run.round,
                        report: report_of(&run.verdict),
                    };
                    last_reports.insert(run.step, report);
                }
            }
            Entry::Answer { file } => {
                changed_files.insert(file.clone());
            }
            Entry::Consent { .. } | Entry::Unfinished { .. } => {}
        }
    }
    let rounds_used_by = work
        .history
        .iter()
        .filter_map(|entry| match entry {
            Entry::Step(run)
                if steps[run.step].back.is_some()
                    && matches!(run.verdict, Verdict::NotPassed { .. }) =>
            {
                Some(ReportView {
                    step: steps[run.step].name.clone(),
                    round: run.round,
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
                Origin::Step { step, round } => {
                    format!("{} round {round}", work.flow.steps[step].name)
                }
                Origin::Answer => "owner's answer".into(),
                Origin::Consent => "owner's remark".into(),
            },
        })
        .collect()
}

pub fn pending(work: &Work) -> Option<PendingDecision> {
    let name = |step: usize| &work.flow.steps[step].name;
    let (description, command) = match &work.status {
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
                format!("factory answer {} <answer>", work.id),
            )
        }
        Status::WaitingConsent { step } => (
            format!("consent at {}", name(*step)),
            format!("factory consent {} pass|fail [--remark <remark>]", work.id),
        ),
        Status::Stopped { step, reason } => (
            format!("stopped at {}: {}", name(*step), stop_reason(work, *reason)),
            match reason {
                StopReason::RoundLimit => format!("factory work retry {}", work.id),
                _ => format!("factory work show {}", work.id),
            },
        ),
        _ => return None,
    };
    Some(PendingDecision {
        project: work.project.clone(),
        work: work.id.clone(),
        description,
        command,
    })
}
