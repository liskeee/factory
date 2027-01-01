use std::collections::{BTreeMap, BTreeSet};

use contracts::{
    ChildView, ClassView, ConsentView, ContextSpread, CostView, EntryView, Failure, FieldProblem,
    FileView, FlowView, HarnessView, HeldHarness, LimitWindowView, LimitsView, ListedWorkView,
    OutcomeView, PendingDecision, ProjectRepositoryView, PullRequestView, Reply, ReportView,
    RepositoryCommit, RunningSessionView, SessionView, Spread, StatusView, TokensSpread, UsageView,
    WorkLine, WorkRepositoryView, utc,
};
use domain::{
    Asked, CHILDREN_FILE, CLASSES, Cleanup, Command, Cost, Entry, Operation, Origin, Project,
    Receipt, Session, StartReason, State, Status, StepKind, StopReason, Verdict, Work,
};
use workflow::Wait;

pub fn project_view(project: &Project) -> Reply {
    let data = &project.data;
    Reply::Project {
        project: data.project.clone(),
        repositories: data
            .repositories
            .iter()
            .map(|repository| ProjectRepositoryView {
                name: repository.name.clone(),
                address: repository.address.clone(),
                base: repository.base.clone(),
                instructions: project.instructions.contains(&repository.name),
            })
            .collect(),
        forbidden: data.forbidden.clone(),
        toolchains: data.toolchains.clone(),
        host_tools: data.host_tools.clone(),
        harness: data.harness.clone(),
        checking_harness: data.checking_harness.clone(),
        default_flow: data.default_flow.clone(),
    }
}

// one line of the list of works
pub fn work_line(work: &Work, status: StatusView) -> WorkLine {
    WorkLine {
        work: work.id.clone(),
        project: work.project.clone(),
        flow: work.flow.name.clone(),
        harness: work.harness.clone(),
        parent: work.parent.clone(),
        status,
    }
}

// `suspended` is whether factory work is suspended and nothing of the step has begun, `waiting` why the work waits for
// an executor, `budget` the reset of the spent request budget of the hosting, and `wait` what the work waits for on the
// harness of its step
pub fn status_view(
    work: &Work,
    suspended: bool,
    waiting: Option<&str>,
    budget: Option<u64>,
    wait: Option<Wait>,
) -> StatusView {
    let name = |step: usize| work.flow.steps[step].name.clone();
    // for any other session Git alone goes to the hosting, and it spends no request
    let asks = |step: usize| {
        matches!(work.flow.steps[step].kind, StepKind::Operation(_)) || workflow::asks_merges(work)
    };
    match &work.status {
        // nothing else that ends helps the work while the suspension lasts
        Status::Ready { step } if suspended => StatusView::Suspended { step: name(*step) },
        Status::Ready { step } => match (waiting, budget.filter(|_| asks(*step)), wait) {
            // whatever ended the try before, the next one waits for the reset
            (_, Some(resets_at), _) => StatusView::WaitingForBudget {
                step: name(*step),
                resets_at,
            },
            (_, None, Some(Wait::Harness { harness, reason })) => StatusView::WaitingForHarness {
                step: name(*step),
                harness: harness.into(),
                reason: reason.into(),
            },
            (_, None, Some(Wait::Limit { harness, resets_at })) => StatusView::WaitingForLimit {
                step: name(*step),
                harness: harness.into(),
                resets_at: resets_at.map(utc),
            },
            (_, None, Some(Wait::Place { harness })) => StatusView::WaitingForPlace {
                step: name(*step),
                harness: harness.into(),
            },
            (Some(reason), None, None) => StatusView::WaitingForExecutor {
                step: name(*step),
                reason: reason.into(),
            },
            (None, None, None) => StatusView::Running { step: name(*step) },
        },
        Status::WaitingAnswer { step, questions } => StatusView::WaitingAnswer {
            step: name(*step),
            questions: questions
                .iter()
                .map(|asked| contracts::Asked {
                    question: asked.question.clone(),
                    recommendation: asked.recommendation.clone(),
                })
                .collect(),
        },
        Status::WaitingConsent { step } => StatusView::WaitingConsent { step: name(*step) },
        Status::WaitingProposal { step, proposal } => StatusView::WaitingProposal {
            step: name(*step),
            proposal: proposal.clone(),
        },
        Status::Stopped { step, reason } => StatusView::Stopped {
            step: name(*step),
            stop: reason.id().into(),
            reason: reason_now(work, reason),
            commands: reason.takes().iter().map(|c| c.id().into()).collect(),
        },
        Status::WaitingChildren { step } => match waiting {
            Some(reason) => StatusView::WaitingForExecutor {
                step: name(*step),
                reason: reason.into(),
            },
            None => StatusView::WaitingForChildren { step: name(*step) },
        },
        Status::Ended { by_owner } => StatusView::Ended {
            outcome: if *by_owner { "cancelled" } else { "walked" }.into(),
            cleaned: work.cleanup.is_some(),
        },
    }
}

fn cleanup_left(cleanup: &Cleanup, asked_again: Option<&str>) -> Vec<String> {
    let files = cleanup.files_stayed.iter().map(|recorded| {
        let reason = asked_again.unwrap_or(recorded);
        format!("the files of the work stayed on the executor, which is asked again: {reason}")
    });
    files.chain(cleanup.left.iter().cloned()).collect()
}

// The time of the restore of this store, where a command of this time was made before it, or where none tells when it was
// made: the replaced store may have carried it out.
// shortcut: where the clock was ahead at the restore and was put right since, every new command counts as one from before
// it until that time has passed, or the backup is restored again; keep the clock of the restore apart once an owner meets
// it. Where the clock was set back between a command and the restore, that command counts as one made since, and is
// carried out once more where its reply was lost and the owner sends it again; carry the identities of the replaced store
// over the restore once an owner meets that
pub fn restored_after(state: &State, sent_at: Option<&str>) -> Option<String> {
    let (at, _) = state.restored.as_ref()?;
    let restored = utc(*at);
    // both are text of one form
    let since = sent_at.is_some_and(|sent_at| *sent_at >= *restored);
    (!since).then_some(restored)
}

pub fn receipt_view(at: u64, receipt: &Receipt) -> Reply {
    let failure = receipt.failure.clone();
    Reply::Receipt {
        identity: receipt.identity.clone(),
        authority: receipt.authority.clone(),
        command: receipt.command.clone(),
        target: receipt.target.clone(),
        precondition: receipt.precondition.clone(),
        digest: receipt.digest.clone(),
        state: receipt_state(receipt).into(),
        // what was carried out is not to be carried out again
        retry_safe: failure.as_ref().is_some_and(|failure| failure.retry_safe),
        accepted_at: utc(at),
        failure: failure.map(|failure| Failure {
            code: failure.code,
            description: failure.description,
            retry_safe: failure.retry_safe,
            problems: failure
                .problems
                .into_iter()
                .map(|problem| FieldProblem {
                    code: problem.code,
                    field: problem.field,
                    description: problem.description,
                })
                .collect(),
        }),
    }
}

// The engine answers no other request while it carries a command out, except beside a backup.
pub fn receipt_state(receipt: &Receipt) -> &'static str {
    match &receipt.failure {
        Some(failure) if failure.code == domain::OUTCOME_UNKNOWN => "uncertain",
        Some(_) => "failed",
        None if receipt.executing => "executing",
        None => "completed",
    }
}

// `status` gives that of the work and of each child work, `asked_again` is why the last try left the files of the ended
// work on the executor, `tokens` the running total of the running session, `now` the engine's time in seconds
pub fn work_view(
    state: &State,
    work: &Work,
    branch: String,
    status: impl Fn(&Work) -> StatusView,
    asked_again: Option<&str>,
    tokens: Option<u64>,
    now: u64,
) -> Reply {
    let consent = match work.status {
        Status::WaitingConsent { step } => Some(consent_view(work, step)),
        _ => None,
    };
    Reply::Work {
        work: work.id.clone(),
        project: work.project.clone(),
        flow: work.flow.name.clone(),
        harness: work.harness.clone(),
        earlier: work.earlier.clone(),
        parent: work.parent.clone(),
        repositories: work
            .repositories
            .iter()
            .map(|repository| WorkRepositoryView {
                name: repository.name.clone(),
                // one closed by its merge is only read from then on
                writable: repository.writable && !work.closed.contains_key(&repository.name),
            })
            .collect(),
        status: status(work),
        rounds_used: work.rounds_used,
        round_limit: work.flow.rounds,
        commits: work
            .repositories
            .iter()
            .filter_map(|repository| {
                Some(RepositoryCommit {
                    repository: repository.name.clone(),
                    commit: work.commits.get(&repository.name)?.clone(),
                })
            })
            .collect(),
        history: work
            .history
            .iter()
            .map(|entry| entry_view(work, entry))
            .collect(),
        consent,
        children: Some(
            state
                .children(&work.id)
                .map(|child| ChildView {
                    work: child.id.clone(),
                    status: status(child),
                })
                .collect(),
        ),
        cleanup_left: work
            .cleanup
            .as_ref()
            .map(|cleanup| cleanup_left(cleanup, asked_again))
            .unwrap_or_default(),
        session: running_session(work, tokens, now),
        usage: {
            let usage = work.usage(now);
            UsageView {
                tokens: usage.tokens,
                unknown_sessions: usage.unknown_sessions as u64,
                repeated_tokens: usage.repeated_tokens,
                session_seconds: usage.session_seconds,
                work_seconds: usage.work_seconds,
                tokens_with_children: state.tokens_with_children(work),
            }
        },
        outcome: {
            let outcome = work.outcome();
            OutcomeView {
                rounds_back: outcome.rounds_back,
                consents_not_passed: outcome.consents_not_passed,
                red_checks: outcome.red_checks,
                merged_without_fix: outcome.merged_without_fix,
            }
        },
        branch: work
            .repositories
            .iter()
            .any(|repository| repository.writable)
            .then_some(branch),
        pull_requests: work
            .repositories
            .iter()
            .filter_map(|repository| work.pull_requests.get(&repository.name))
            .map(|pull| PullRequestView {
                repository: pull.repository.clone(),
                url: pull.url.clone(),
                checks: match pull.green {
                    Some(true) => "green",
                    Some(false) => "red",
                    None => "unknown",
                }
                .into(),
            })
            .collect(),
        warnings: workflow::harness_descriptions(state)
            .iter()
            .filter_map(|harness| {
                let installed = work
                    .sessions()
                    .filter(|session| session.harness == harness.name)
                    .filter_map(|session| session.usage.harness_version.as_deref())
                    .last()?;
                another_version(harness, installed)
            })
            .collect(),
    }
}

// `taken` names the harness of each place that is taken
pub fn harness_view(
    state: &State,
    harness: &sessions::Description,
    taken: &[String],
) -> HarnessView {
    let mut sessions: Vec<&Session> = state
        .works
        .iter()
        .flat_map(|work| work.sessions())
        .filter(|session| session.harness == harness.name)
        .collect();
    sessions.sort_by_key(|session| session.ended);
    let installed = sessions
        .iter()
        .rev()
        .find_map(|session| session.usage.harness_version.clone());
    let limits = sessions
        .iter()
        .rfind(|session| !session.usage.limits.is_empty())
        .map(|session| LimitsView {
            read_at: utc(session.ended),
            windows: session
                .usage
                .limits
                .iter()
                .map(|limit| LimitWindowView {
                    window: limit.window.clone(),
                    used_percent: limit.used_percent,
                    resets_at: utc(limit.resets_at),
                })
                .collect(),
        });
    let hold = state.held.get(&harness.name);
    HarnessView {
        harness: harness.name.clone(),
        built_in: harness.built_in,
        state: if hold.is_some() { "held" } else { "ready" }.into(),
        reason: hold.cloned(),
        program: None,
        session_limit: harness.session_limit,
        session_limit_default: harness.session_limit_default,
        sessions_running: taken.iter().filter(|place| **place == harness.name).count() as u32,
        classes: CLASSES
            .iter()
            .filter_map(|class| {
                let entry = harness.models.as_ref()?.get(*class)?;
                let of = (harness.name.clone(), class.to_string());
                Some(ClassView {
                    class: class.to_string(),
                    model: entry.model.clone(),
                    effort: entry.effort.clone(),
                    overridden: state.class_entries.contains_key(&of),
                })
            })
            .collect(),
        versions_run_against: harness.versions.clone(),
        warnings: installed
            .as_deref()
            .and_then(|installed| another_version(harness, installed))
            .into_iter()
            .collect(),
        version_installed: installed,
        limits,
    }
}

// the same view as the reply about that one harness
pub fn harness_reply(view: HarnessView) -> Reply {
    let HarnessView {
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
    } = view;
    Reply::Harness {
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
    }
}

fn another_version(harness: &sessions::Description, installed: &str) -> Option<String> {
    let warning = harness.another_version(installed)?;
    Some(format!("{} {warning}", harness.name))
}

fn running_session(work: &Work, tokens: Option<u64>, now: u64) -> Option<RunningSessionView> {
    let running = work.session?;
    let at = work.status.step()?;
    let step = work.flow.steps.get(at)?;
    let StepKind::Session { class, .. } = &step.kind else {
        return None;
    };
    Some(RunningSessionView {
        step: step.name.clone(),
        visit: work.visits.get(&step.name).copied().unwrap_or(0),
        harness: work.harness_at(at)?.to_string(),
        class: class.clone(),
        reason: reason_id(running.reason),
        seconds: now.saturating_sub(running.at),
        tokens,
    })
}

fn reason_id(reason: StartReason) -> String {
    serde_json::to_value(reason)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn session_view(session: &Option<Session>) -> Option<SessionView> {
    session.as_ref().map(|session| SessionView {
        harness: session.harness.clone(),
        harness_version: session.usage.harness_version.clone(),
        class: session.class.clone(),
        model: session.usage.model.clone(),
        reason: reason_id(session.reason),
        seconds: session.seconds,
        tokens: session.usage.tokens,
        context_at_start: session.usage.context_at_start,
    })
}

// The flows of the owner's library, or with a project those its works can name; the cost needs a project and a harness.
pub fn flow_views(state: &State, project: Option<&str>, harness: Option<&str>) -> Vec<FlowView> {
    let mut levels: BTreeMap<&str, &str> = state
        .owner_flows
        .keys()
        .map(|flow| (flow.as_str(), "owner"))
        .collect();
    if let Some(project) = project {
        for (owner, flow) in state.project_flows.keys() {
            if owner == project {
                levels.insert(flow, "project");
            }
        }
    }
    // the flow a filing with no `--flow` takes
    let default = project
        .and_then(|project| state.projects.get(project))
        .and_then(|project| project.data.default_flow.as_deref())
        .or(state.default_flow.as_deref());
    levels
        .into_iter()
        .map(|(flow, level)| {
            let (works, cost) = match (project, harness) {
                (Some(project), Some(harness)) => state.usual_cost(project, harness, flow),
                _ => (0, None),
            };
            FlowView {
                flow: flow.to_string(),
                level: level.to_string(),
                default: default == Some(flow),
                works: works as u64,
                cost: cost.map(cost_view),
            }
        })
        .collect()
}

fn cost_view(cost: Cost) -> CostView {
    let spread = |spread: domain::Spread| Spread {
        median: spread.median,
        min: spread.min,
        max: spread.max,
    };
    CostView {
        tokens: TokensSpread {
            median: cost.tokens.map(|tokens| tokens.median),
            min: cost.tokens.map(|tokens| tokens.min),
            max: cost.tokens.map(|tokens| tokens.max),
            unknown_works: cost.unknown_works as u64,
        },
        session_seconds: spread(cost.session_seconds),
        work_seconds: spread(cost.work_seconds),
        rounds_back: spread(cost.rounds_back),
        consents_not_passed: spread(cost.consents_not_passed),
        red_checks: spread(cost.red_checks),
        merged_without_fix: spread(cost.merged_without_fix),
        context_at_start: ContextSpread {
            median: cost.context_at_start.map(|context| context.median),
            min: cost.context_at_start.map(|context| context.min),
            max: cost.context_at_start.map(|context| context.max),
            unknown_sessions: cost.unknown_sessions as u64,
        },
    }
}

// why the work is stopped now
fn reason_now(work: &Work, reason: &StopReason) -> String {
    match work.listing_step() {
        Some(_) => WAITED.into(),
        None => stop_reason(work, reason),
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
        StopReason::HostingRefused { cause, .. } => format!("the hosting refused: {cause}"),
        StopReason::MergeIncomplete { repository, cause } => {
            format!("the merge stopped after {repository}: {cause}")
        }
        StopReason::ForeignCommits { repository, branch } => {
            format!("the branch {branch} in {repository} holds commits that are not of this work")
        }
        StopReason::NoCommitIdentity => "the machine has no commit identity: set user.name and user.email in the global Git configuration".into(),
        StopReason::ToolchainInstallFailed { toolchain, cause } => {
            format!("the install of {toolchain} failed: {cause}")
        }
        StopReason::HostToolMissing { tool } => format!("the machine has no {tool} in /usr/bin"),
        StopReason::RoundLimit => "the round limit is reached".into(),
        StopReason::NoWayBack => {
            "a step did not pass and the flow names no step to go back to".into()
        }
        StopReason::Unfinished => last_unfinished(work)
            .map(|(fresh_starts, reason)| unfinished(fresh_starts, reason))
            .unwrap_or_else(|| "the step did not finish".into()),
        // the entry of the session names the tool and shows the input that came
        StopReason::UnreadableQuestion => with_cause(work, UNREADABLE),
        // the entry of the session names the signal and quotes the end of the log, where the harness has one
        StopReason::UnknownEnd => with_cause(work, UNKNOWN_END),
        StopReason::ChildLacksStart { child } => {
            format!("the commit of child work {child} does not contain the commit it started from")
        }
        StopReason::Restored => "the step was in progress in the restored backup".into(),
    }
}

const UNREADABLE: &str = "the harness asked a question the adapter cannot read";
const UNKNOWN_END: &str = "the session ended with no known reason";
const WAITED: &str = "the work waited for its child works in the restored backup";

fn with_cause(work: &Work, sentence: &str) -> String {
    match last_unfinished(work) {
        Some((_, cause)) => format!("{sentence}: {cause}"),
        None => sentence.into(),
    }
}

fn last_unfinished(work: &Work) -> Option<(u32, &str)> {
    work.history.iter().rev().find_map(|entry| match entry {
        Entry::Unfinished {
            fresh_starts,
            reason,
            ..
        } => Some((*fresh_starts, reason.as_str())),
        _ => None,
    })
}

fn unfinished(fresh_starts: u32, reason: &str) -> String {
    format!("the step did not finish after {fresh_starts} fresh starts: {reason}")
}

fn verdict_name(verdict: &Verdict) -> &'static str {
    match verdict {
        Verdict::Passed { .. } => "passed",
        Verdict::NotPassed { .. } => "not passed",
        Verdict::Question { .. } => "question",
        Verdict::FlowProposal { .. } => "flow proposal",
        Verdict::ChildWorks { .. } => "child works",
    }
}

fn report_of(verdict: &Verdict) -> Option<String> {
    match verdict {
        Verdict::Passed { report } => report.clone(),
        Verdict::NotPassed { report } | Verdict::FlowProposal { report } => Some(report.clone()),
        Verdict::Question { .. } | Verdict::ChildWorks { .. } => None,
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
            session: session_view(&run.session),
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
            session,
            ..
        } => EntryView::Unfinished {
            step: step.clone(),
            visit: *visit,
            description: format!("a session did not finish: {reason}"),
            session: session_view(session),
        },
        Entry::Remark { file, .. } => EntryView::Remark { file: file.clone() },
        Entry::Stop {
            step,
            reason,
            waited,
            ..
        } => EntryView::Stop {
            step: step.clone(),
            stop: reason.id().into(),
            // the reason of an unfinished step stands in the entry before this one
            reason: match reason {
                StopReason::Unfinished => "the step did not finish".into(),
                StopReason::UnreadableQuestion => UNREADABLE.into(),
                StopReason::UnknownEnd => UNKNOWN_END.into(),
                StopReason::Restored if *waited => WAITED.into(),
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
    // of the whole history: the last round of a step may lie before the previous consent
    let last_reports = steps
        .iter()
        .filter(|step| step.is_checking() || matches!(step.kind, StepKind::Operation(_)))
        .filter_map(|step| work.last_run_of(&step.name, None))
        .map(|run| ReportView {
            step: run.step.clone(),
            visit: run.visit,
            report: report_of(&run.verdict),
        })
        .collect();
    let walked = work.since_last_consent();
    let mut touched = BTreeSet::new();
    // the list of child works came at the end of a wait, which may lie behind the consent on the visit that led to it
    let before = work.history.len() - walked.len();
    if work.history.iter().any(|entry| {
        matches!(entry, Entry::Step(run) if run.children_file.is_some_and(|(_, at)| at >= before))
    }) {
        touched.insert(CHILDREN_FILE.to_string());
    }
    for entry in walked {
        match entry {
            Entry::Step(run) => touched.extend(run.files.iter().chain(&run.removed).cloned()),
            Entry::Answer { file } | Entry::Remark { file, .. } => {
                touched.insert(file.clone());
                touched.extend(work.attachments.get(file).into_iter().flatten().cloned());
            }
            Entry::Consent { .. }
            | Entry::Unfinished { .. }
            | Entry::Stop { .. }
            | Entry::Command { .. } => {}
        }
    }
    let files = work.files();
    let (changed_files, deleted_files) = touched
        .into_iter()
        .partition(|file| files.contains_key(file));
    let history = work.moves();
    let rounds_used_by = history
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| match entry {
            // a way back the round limit held uses a round only once the owner retries it
            Entry::Step(run)
                if position(&run.step).is_some_and(|index| steps[index].back.is_some())
                    && run.uses_round()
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
        last_reports,
        checking_step_before: steps[..consent].iter().any(|step| step.is_checking()),
        rounds_used: work.rounds_used,
        round_limit: work.flow.rounds,
        rounds_used_by,
        changed_files,
        deleted_files,
        child_works: Some(
            work.listed
                .iter()
                .zip(1..)
                .map(|(listed, entry)| ListedWorkView {
                    entry,
                    request: contracts::escaped_lines(&listed.request),
                })
                .collect(),
        ),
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
        Status::WaitingAnswer { step, questions } => {
            let recommended = |asked: &Asked| {
                let recommendation = asked
                    .recommendation
                    .as_deref()
                    .map(|text| format!(" (recommended: {text})"))
                    .unwrap_or_default();
                format!("{}{recommendation}", asked.question)
            };
            let asked = match questions.as_slice() {
                [only] => recommended(only),
                several => several
                    .iter()
                    .enumerate()
                    .map(|(index, asked)| format!("{}. {}", index + 1, recommended(asked)))
                    .collect::<Vec<_>>()
                    .join("; "),
            };
            (
                format!("{} asks: {asked}", name(*step)),
                vec![format!("factory answer {} <answer>", work.id)],
            )
        }
        Status::WaitingConsent { step } => (
            format!("consent at {}", name(*step)),
            vec![format!(
                "factory consent {} pass|fail [--remark <remark>]{}",
                work.id,
                if work.listed.is_empty() {
                    ""
                } else {
                    " [--strike <entry>]..."
                }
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
            format!("stopped at {}: {}", name(*step), reason_now(work, reason)),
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
        // No command answers it, since somebody merges them on the hosting. What a poll finds merged is recorded with
        // the end of the step alone, so until then one of several may stand here that is merged already.
        Status::Ready { step }
            if work.flow.steps[*step].kind == StepKind::Operation(Operation::WaitForMerge) =>
        {
            let recorded = |name: &str| work.pull_requests.get(name);
            let mut open: Vec<_> = work
                .repositories
                .iter()
                .filter_map(|repository| recorded(&repository.name))
                .filter(|pull| !pull.merged)
                .map(|pull| pull.url.clone())
                .collect();
            if open.is_empty() {
                // the owner opened it by hand and passed the step that opens it
                let written = work.written().into_iter();
                open = written
                    .filter(|commit| recorded(&commit.repository).is_none())
                    .map(|commit| format!("the pull request of {}", commit.repository))
                    .collect();
            }
            if open.is_empty() {
                return None;
            }
            let (step, open) = (name(*step), open.join(", "));
            (
                format!("waiting at {step} for the merge of {open}"),
                Vec::new(),
            )
        }
        _ => return None,
    };
    Some(PendingDecision {
        project: work.project.clone(),
        work: work.id.clone(),
        description,
        commands,
    })
}

// each held harness in the order of the names
pub fn held_harnesses(state: &State) -> Vec<HeldHarness> {
    let held = state.held.iter();
    held.map(|(harness, reason)| HeldHarness {
        harness: harness.clone(),
        description: format!("held: {reason}"),
        commands: vec![format!("factory harness resume {harness}")],
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use std::iter::successors;

    use domain::{
        Event, ListedWork, ProjectData, RecordedCommit, RecordedPullRequest, WorkRepository,
    };
    use serde_json::Value;

    use super::*;

    // The command line program takes no other word, and a view with one would be a lost connection there. Each word
    // leads to the next in a match, which does not compile while one that `domain` has is missing.
    #[test]
    fn the_document_holds_every_word_that_domain_gives_and_no_other() {
        let document = include_str!("../../../crates/contracts/schemas/client/23.1.json");
        let document: Value = serde_json::from_str(document).unwrap();
        let held = |list: &str, given: Vec<String>| {
            let words = document["definitions"][list]["enum"].as_array().unwrap();
            let words: BTreeSet<_> = words.iter().map(|word| word.as_str().unwrap()).collect();
            let given: BTreeSet<_> = given.iter().map(String::as_str).collect();
            assert_eq!(given, words, "{list}");
        };

        let cause = || "a cause".to_string();
        let stops = successors(Some(StopReason::RoundLimit), |stop| {
            Some(match stop {
                StopReason::RoundLimit => StopReason::NoWayBack,
                StopReason::NoWayBack => StopReason::Unfinished,
                StopReason::Unfinished => StopReason::ConflictReturned {
                    repository: "api".into(),
                    base: "main".into(),
                },
                StopReason::ConflictReturned { .. } => {
                    StopReason::ChecksWithoutResult { cause: cause() }
                }
                StopReason::ChecksWithoutResult { .. } => StopReason::PullRequestClosed {
                    repository: "api".into(),
                },
                StopReason::PullRequestClosed { .. } => StopReason::HostingRefused {
                    cause: cause(),
                    open: Vec::new(),
                },
                StopReason::HostingRefused { .. } => StopReason::MergeIncomplete {
                    repository: "api".into(),
                    cause: cause(),
                },
                StopReason::MergeIncomplete { .. } => StopReason::ForeignCommits {
                    repository: "api".into(),
                    branch: "factory/main/w1".into(),
                },
                StopReason::ForeignCommits { .. } => StopReason::NoCommitIdentity,
                StopReason::NoCommitIdentity => StopReason::ToolchainInstallFailed {
                    toolchain: "node@22".into(),
                    cause: cause(),
                },
                StopReason::ToolchainInstallFailed { .. } => StopReason::HostToolMissing {
                    tool: "ffmpeg".into(),
                },
                StopReason::HostToolMissing { .. } => StopReason::UnreadableQuestion,
                StopReason::UnreadableQuestion => StopReason::UnknownEnd,
                StopReason::UnknownEnd => StopReason::ChildLacksStart { child: "w2".into() },
                StopReason::ChildLacksStart { .. } => StopReason::Restored,
                StopReason::Restored => return None,
            })
        });
        held("StopName", stops.map(|stop| stop.id().into()).collect());

        let commands = successors(Some(Command::Retry), |command| {
            Some(match command {
                Command::Retry => Command::Back,
                Command::Back => Command::Pass,
                Command::Pass => Command::End,
                Command::End => Command::Flow,
                Command::Flow => Command::Repository,
                Command::Repository => Command::Harness,
                Command::Harness => return None,
            })
        });
        held(
            "CommandName",
            commands.map(|command| command.id().into()).collect(),
        );

        let reasons = successors(Some(StartReason::FirstRun), |reason| {
            Some(match reason {
                StartReason::FirstRun => StartReason::Round,
                StartReason::Round => StartReason::FreshStart,
                StartReason::FreshStart => StartReason::AfterLimit,
                StartReason::AfterLimit => StartReason::AfterAnswer,
                StartReason::AfterAnswer => StartReason::OwnerCommand,
                StartReason::OwnerCommand => return None,
            })
        });
        held("StartReason", reasons.map(reason_id).collect());

        let report = || "steps/plan.md".to_string();
        let verdicts = successors(Some(Verdict::Passed { report: None }), |verdict| {
            Some(match verdict {
                Verdict::Passed { .. } => Verdict::NotPassed { report: report() },
                Verdict::NotPassed { .. } => Verdict::Question {
                    questions: Vec::new(),
                },
                Verdict::Question { .. } => Verdict::FlowProposal { report: report() },
                Verdict::FlowProposal { .. } => Verdict::ChildWorks {
                    children: Vec::new(),
                },
                Verdict::ChildWorks { .. } => return None,
            })
        });
        held(
            "VerdictName",
            verdicts
                .map(|verdict| verdict_name(&verdict).into())
                .collect(),
        );

        held("ClassName", CLASSES.map(String::from).to_vec());
    }

    #[test]
    fn a_consent_shows_the_requests_of_a_list_escaped_with_their_line_breaks_kept() {
        let project = Event::ProjectSet(ProjectData {
            project: "shop".into(),
            ..ProjectData::default()
        });
        let filed = Event::WorkFiled {
            work: "w1".into(),
            project: "shop".into(),
            flow: "flow audit\nrounds 1\nsession Audit class=strong children=fix\nconsent Approve back=Audit\n"
                .into(),
            harness: "stand-in".into(),
            checking_harness: None,
            earlier: None,
            repositories: Vec::new(),
            toolchains: Vec::new(),
            child_flows: Vec::new(),
            parent: None,
        };
        let entry = |request: &str| ListedWork {
            request: request.into(),
            repositories: Vec::new(),
        };
        let children = vec![
            entry("Fix it:\n\u{1b}[2J\tthe route.\r\n"),
            entry("Read it."),
        ];
        let listed = Event::StepEnded {
            work: "w1".into(),
            step: 0,
            verdict: Verdict::ChildWorks { children },
            files: Vec::new(),
            removed: Vec::new(),
            commits: Vec::new(),
            conflicts: Vec::new(),
            pull_requests: Vec::new(),
            reviews: Vec::new(),
            usage: None,
        };
        let events = [project, filed, listed];
        let state = State::fold(events.iter().zip(0..).map(|(event, at)| (at, 0, event)));
        let consent = consent_view(&state.works[0], 1);
        let shown: Vec<_> = consent.child_works.into_iter().flatten().collect();
        let shown: Vec<_> = shown
            .iter()
            .map(|listed| (listed.entry, listed.request.as_str()))
            .collect();
        let first = "Fix it:\n\\u{1b}[2J\\u{9}the route.\\u{d}\n";
        assert_eq!(shown, [(1, first), (2, "Read it.")]);
    }

    #[test]
    fn a_work_at_wait_for_merge_waits_for_the_owner_with_each_pull_request_not_merged_yet() {
        const FLOW: &str = "flow merging\nrounds 1\nsession Build class=standard\noperation open-pull-request back=Build\noperation wait-for-checks back=Build\noperation wait-for-merge\n";
        let repositories = ["web", "api", "docs"].map(|name| WorkRepository {
            name: name.into(),
            writable: true,
            address: format!("github:shop/{name}"),
            base: "main".into(),
        });
        let filed = Event::WorkFiled {
            work: "w1".into(),
            project: "shop".into(),
            flow: FLOW.into(),
            harness: "stand-in".into(),
            checking_harness: None,
            earlier: None,
            repositories: repositories.into(),
            toolchains: Vec::new(),
            child_flows: Vec::new(),
            parent: None,
        };
        let ended = |step, commits, pull_requests| Event::StepEnded {
            work: "w1".into(),
            step,
            verdict: Verdict::Passed { report: None },
            files: Vec::new(),
            removed: Vec::new(),
            commits,
            conflicts: Vec::new(),
            pull_requests,
            reviews: Vec::new(),
            usage: None,
        };
        let told = |written: &[&str], opened: &[(&str, bool)]| -> Vec<Option<String>> {
            let commits = written.iter().map(|name| RecordedCommit {
                repository: name.to_string(),
                commit: "1".repeat(40),
            });
            let pulls = opened.iter().map(|(name, merged)| RecordedPullRequest {
                repository: name.to_string(),
                number: 7,
                url: format!("https://hosting/{name}/7"),
                merged: *merged,
                green: None,
            });
            let project = Event::ProjectSet(ProjectData {
                project: "shop".into(),
                ..ProjectData::default()
            });
            let walk = [
                project,
                filed.clone(),
                ended(0, commits.collect(), Vec::new()),
                ended(1, Vec::new(), pulls.collect()),
                ended(2, Vec::new(), Vec::new()),
            ];
            // behind the filing and behind the end of each step
            (2..=walk.len())
                .map(|events| {
                    let events = walk[..events].iter().zip(0..);
                    let state = State::fold(events.map(|(event, at)| (at, 0, event)));
                    assert_eq!(state.fault, None);
                    let entry = pending(&state.works[0])?;
                    assert_eq!(entry.commands, [""; 0], "the merge is made on the hosting");
                    Some(entry.description)
                })
                .collect()
        };
        let waiting = |pulls: &str| {
            let told = format!("waiting at wait-for-merge for the merge of {pulls}");
            vec![None, None, None, Some(told)]
        };

        let opened = [("api", false), ("docs", true), ("web", false)];
        assert_eq!(
            told(&["api", "docs", "web"], &opened),
            waiting("https://hosting/web/7, https://hosting/api/7"),
            "in the order of the work, without the merged one"
        );
        assert_eq!(
            told(&["api"], &[]),
            waiting("the pull request of api"),
            "one that the owner opened by hand and no step recorded"
        );
        // the base may hold the commit of web already, and then it never gets a pull request
        assert_eq!(
            told(&["api", "web"], &[("api", false)]),
            waiting("https://hosting/api/7")
        );
        // the next poll passes the step
        assert_eq!(told(&[], &[]), vec![None; 4]);
        assert_eq!(told(&["api"], &[("api", true)]), vec![None; 4]);
    }

    #[test]
    fn a_receipt_shows_the_time_of_its_command_and_not_that_of_the_lookup() {
        let receipt = Receipt {
            identity: "0".repeat(32),
            authority: "owner".into(),
            command: "file-work".into(),
            target: Some("w1".into()),
            precondition: String::new(),
            digest: "0".repeat(64),
            executing: false,
            failure: None,
        };
        let Reply::Receipt { accepted_at, .. } = receipt_view(0, &receipt) else {
            panic!("no receipt");
        };
        assert_eq!(accepted_at, "1970-01-01T00:00:00Z");
    }
}
