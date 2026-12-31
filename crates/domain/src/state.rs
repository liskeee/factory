use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::event::{
    Asked, ClassEntry, Conflict, Event, ListedWork, ProjectData, ProjectRepository, Receipt,
    RecordedCommit, RecordedPullRequest, RecordedReview, Usage, Verdict, WorkRepository,
};
use crate::flow::{Flow, LIBRARY, Operation, Step, StepKind};

pub const REQUEST_FILE: &str = "factory/request.md";
pub const CHILDREN_FILE: &str = "factory/children.md";
pub const STEPS_PART: &str = "steps/";
pub const FACTORY_PART: &str = "factory/";
// sessions a visit may start again after one ended with a known reason
pub const FRESH_STARTS: u32 = 2;
// the seconds a harness counts as limited where it does not say when its limit passes
const LIMIT_PAUSE: u64 = 900;
// the seconds of the longest window a harness reports, which is seven days
// shortcut: the reset of a longer limit, such as one of a month, counts as unknown, so the harness is tried again after
// each LIMIT_PAUSE; raise this once a harness is seen to name such a reset
const LONGEST_WINDOW: u64 = 7 * 86_400;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub data: ProjectData,
    pub instructions: Vec<String>,
    pub forbidden: Vec<Operation>,
}

impl Project {
    pub fn name(&self) -> &str {
        &self.data.project
    }

    pub fn repository(&self, name: &str) -> Option<&ProjectRepository> {
        self.data
            .repositories
            .iter()
            .find(|repository| repository.name == name)
    }

    // the place of a repository in the order of the project
    pub fn place(&self, repository: &str) -> Option<usize> {
        let mut repositories = self.data.repositories.iter();
        repositories.position(|kept| kept.name == repository)
    }

    pub fn forbidden_in(&self, flow: &Flow) -> Vec<Operation> {
        flow.steps
            .iter()
            .filter_map(|step| match step.kind {
                StepKind::Operation(operation) => Some(operation),
                _ => None,
            })
            .filter(|operation| self.forbidden.contains(operation))
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StandingAnswer {
    pub id: u32,
    pub project: Option<String>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepRun {
    pub step: String,
    pub visit: u32,
    pub verdict: Verdict,
    pub files: Vec<String>,
    pub removed: Vec<String>,
    pub commits: Vec<RecordedCommit>,
    pub conflicts: Vec<Conflict>,
    // whether a conflict that returned stopped the work beside red checks, so that these used no round
    pub spared: bool,
    pub reviews: Vec<RecordedReview>,
    pub record: u64,
    // Of a visit that listed child works, once the wait for them has ended: the record that brought CHILDREN_FILE, and
    // how many entries the history had by then.
    pub children_file: Option<(u64, usize)>,
    pub session: Option<Session>,
    // Of an operation of store format 1, for a work that writes to several repositories: whether it left a pull request
    // untold, as it did with each one that it found merged.
    pub untold: bool,
}

impl StepRun {
    // Whether the way back of one that did not pass uses a round. The cause of a conflict lies outside the work, and the
    // remarks of a reviewer count as those of the owner, but red checks beside them use one.
    pub fn uses_round(&self) -> bool {
        let log = |file: &String| file.starts_with("factory/checks/");
        let alone = self.conflicts.is_empty() && self.reviews.is_empty();
        !self.spared && (alone || self.files.iter().any(log))
    }
}

// The record of one session: what its report carried and what the engine knew when it ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub harness: String,
    pub class: String,
    pub reason: StartReason,
    // from the start of the session to its end, as the engine recorded them
    pub seconds: u64,
    // when the engine recorded its end, in seconds since the Unix epoch
    pub ended: u64,
    pub usage: Usage,
}

// A session whose start is recorded and its end is not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Running {
    pub reason: StartReason,
    pub at: u64,
    // the number of the record of its start
    pub record: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Retry,
    Back,
    Pass,
    End,
    Flow,
    Repository,
    Harness,
}

impl Command {
    pub fn id(self) -> &'static str {
        match self {
            Command::Retry => "retry",
            Command::Back => "back",
            Command::Pass => "pass",
            Command::End => "end",
            Command::Flow => "flow",
            Command::Repository => "repository",
            Command::Harness => "harness",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
// An entry names its step, since the owner may change the flow of a work.
pub enum Entry {
    Step(StepRun),
    Unfinished {
        step: String,
        visit: u32,
        fresh_starts: u32,
        reason: String,
        cause: Option<Cause>,
        session: Option<Session>,
    },
    Consent {
        step: String,
        passed: bool,
        remark: Option<String>,
    },
    Answer {
        file: String,
    },
    Remark {
        file: String,
        // sent to the work on its own, so it moved nothing; the other kind came with a `back`
        sent: bool,
    },
    Stop {
        step: String,
        reason: StopReason,
        // the repositories whose pull request the operation had found open or merged before the stop
        found: Vec<String>,
        // whether a restore raised it while the work waited for its child works: the wait goes on with the retry
        waited: bool,
    },
    Command {
        command: Command,
        step: String,
        description: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "stop", rename_all = "kebab-case")]
pub enum StopReason {
    RoundLimit,
    NoWayBack,
    Unfinished,
    ConflictReturned {
        repository: String,
        base: String,
    },
    ChecksWithoutResult {
        cause: String,
    },
    PullRequestClosed {
        repository: String,
    },
    HostingRefused {
        cause: String,
        // the repositories whose pull request the operation had found open before the refusal
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        open: Vec<String>,
    },
    // a merged pull request is not undone, so the work does not go back; `repository` is the last one merged
    MergeIncomplete {
        repository: String,
        cause: String,
    },
    // the first push found commits on the branch that no step of the work recorded, and overwrote nothing
    ForeignCommits {
        repository: String,
        branch: String,
    },
    // the machine of the executor could not prepare the first session of a step
    NoCommitIdentity,
    ToolchainInstallFailed {
        toolchain: String,
        cause: String,
    },
    HostToolMissing {
        tool: String,
    },
    // a call of the question tool the adapter cannot read; the entry of the session names the tool and the input
    UnreadableQuestion,
    // a harness killed by a signal from outside the factory; the entry of the session names it and quotes the log,
    // where the harness has one
    UnknownEnd,
    // the commit of a collected child work does not contain the one that the child work started from
    ChildLacksStart {
        child: String,
    },
    // the backup that the store was restored from holds the step as in progress
    Restored,
}

impl StopReason {
    pub fn id(&self) -> &'static str {
        match self {
            StopReason::RoundLimit => "round-limit",
            StopReason::NoWayBack => "no-way-back",
            StopReason::Unfinished => "unfinished",
            StopReason::ConflictReturned { .. } => "conflict-returned",
            StopReason::ChecksWithoutResult { .. } => "checks-without-result",
            StopReason::PullRequestClosed { .. } => "pull-request-closed",
            StopReason::HostingRefused { .. } => "hosting-refused",
            StopReason::MergeIncomplete { .. } => "merge-incomplete",
            StopReason::ForeignCommits { .. } => "foreign-commits",
            StopReason::NoCommitIdentity => "no-commit-identity",
            StopReason::ToolchainInstallFailed { .. } => "toolchain-install-failed",
            StopReason::HostToolMissing { .. } => "host-tool-missing",
            StopReason::UnreadableQuestion => "unreadable-question",
            StopReason::UnknownEnd => "unknown-end",
            StopReason::ChildLacksStart { .. } => "child-lacks-start",
            StopReason::Restored => "restored",
        }
    }

    // the commands the stop takes, in the order the owner reads them
    pub fn takes(&self) -> &'static [Command] {
        match self {
            StopReason::RoundLimit | StopReason::ChecksWithoutResult { .. } => {
                &[Command::Retry, Command::Back, Command::Pass, Command::End]
            }
            StopReason::NoWayBack
            | StopReason::Unfinished
            | StopReason::ConflictReturned { .. }
            | StopReason::PullRequestClosed { .. }
            | StopReason::UnreadableQuestion
            | StopReason::UnknownEnd => &[Command::Retry, Command::Back, Command::End],
            StopReason::ChildLacksStart { .. } => &[Command::Back, Command::End],
            StopReason::HostingRefused { .. }
            | StopReason::MergeIncomplete { .. }
            | StopReason::ForeignCommits { .. }
            | StopReason::NoCommitIdentity
            | StopReason::ToolchainInstallFailed { .. }
            | StopReason::HostToolMissing { .. }
            | StopReason::Restored => &[Command::Retry, Command::End],
        }
    }
}

// why a harness ended a session with no result
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cause", rename_all = "kebab-case")]
pub enum Cause {
    // its limit is reached; `resets_at` in seconds since the Unix epoch, where the harness said it with that
    Limit { resets_at: Option<u64> },
    // it has no working login
    Login,
}

// why a session of a step starts; a command of the owner is `retry` or `back`, and its entry says which
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StartReason {
    #[serde(rename = "first")]
    FirstRun,
    Round,
    FreshStart,
    AfterLimit,
    AfterAnswer,
    OwnerCommand,
}

// The limit of a harness, known from a session it cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limit {
    // the reset the harness named, in seconds since the Unix epoch
    pub resets_at: Option<u64>,
    // the second from which steps start on the harness again
    pub over_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Ready { step: usize },
    WaitingAnswer { step: usize, questions: Vec<Asked> },
    WaitingConsent { step: usize },
    // `proposal` is the report in which the step proposes a change of the flow
    WaitingProposal { step: usize, proposal: String },
    Stopped { step: usize, reason: StopReason },
    // `step` is the one that listed the child works
    WaitingChildren { step: usize },
    Ended { by_owner: bool },
}

impl Status {
    pub fn is_ended(&self) -> bool {
        matches!(self, Status::Ended { .. })
    }

    pub fn waits_for_owner(&self) -> bool {
        matches!(
            self,
            Status::WaitingAnswer { .. }
                | Status::WaitingConsent { .. }
                | Status::WaitingProposal { .. }
                | Status::Stopped { .. }
        )
    }

    pub fn step(&self) -> Option<usize> {
        match self {
            Status::Ready { step }
            | Status::WaitingAnswer { step, .. }
            | Status::WaitingConsent { step }
            | Status::WaitingProposal { step, .. }
            | Status::Stopped { step, .. }
            | Status::WaitingChildren { step } => Some(*step),
            Status::Ended { .. } => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    Filing,
    Step { step: String, visit: u32 },
    Answer,
    Remark,
}

// What the cleanup of an ended work left.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cleanup {
    // what stayed for good, and why
    pub left: Vec<String>,
    // why the files of the work are still on the executor, which removes them once it runs again
    pub files_stayed: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Work {
    pub id: String,
    pub project: String,
    pub flow: Flow,
    pub harness: String,
    // the checking harness of the project when the work was filed, until the owner changes the harness of the work
    pub checking_harness: Option<String>,
    pub earlier: Option<String>,
    pub repositories: Vec<WorkRepository>,
    // the toolchains of the project when the work was filed, in the order of PATH
    pub toolchains: Vec<String>,
    // the flows that the steps of the flow name for their child works, as they stood when the flow was given to the work
    pub child_flows: Vec<DefinedFlow>,
    pub parent: Option<String>,
    // Whether it is a collected child work whose commits are still to become those of its parent. It is one no more once
    // they are, once the owner ended it, and once its parent stopped for the start that they lack.
    pub uncollected: bool,
    // the entries of its list of child works that are no works yet, in order
    pub listed: Vec<ListedWork>,
    pub history: Vec<Entry>,
    // the files the owner attached, by the file of the factory they came with
    pub attachments: BTreeMap<String, Vec<String>>,
    // how many times the work arrived at each step, by its name
    pub visits: BTreeMap<String, u32>,
    pub rounds_used: u32,
    // the fresh starts of the current visit, counted from the starts of its sessions
    pub fresh_starts: u32,
    pub session: Option<Running>,
    // the time of each start of a session in seconds since the Unix epoch, in order; the number of its record names no
    // start, since the records after a restore take the numbers of those that are newer than the backup
    pub sessions: Vec<u64>,
    pub commits: BTreeMap<String, String>,
    // every commit that came from its collected child works, in order
    pub collected: Vec<RecordedCommit>,
    // the head of the base branch of each repository when the first session started, and of a collected child work the
    // commit at which its parent stood when it was filed
    pub starts: BTreeMap<String, String>,
    // the commit of the base branch each repository last conflicted with
    pub conflicts: BTreeMap<String, String>,
    // the pull request of each repository, with its checks as the last Wait for checks read them on the recorded commit
    pub pull_requests: BTreeMap<String, RecordedPullRequest>,
    // the repositories in which a stop of the work told of a push that passed
    pub pushed: BTreeSet<String>,
    // The repositories closed for the work, as it writes to several and their pull request was merged: each with the head of
    // its base branch after the merge, once a session was prepared with it.
    pub closed: BTreeMap<String, Option<String>>,
    pub status: Status,
    // what the cleanup of the ended work left, once it ran
    pub cleanup: Option<Cleanup>,
    // the checks of a pull request that came back red
    pub red_checks: u32,
    pub filed_at: u64,
    // the time of the last event of the work before it ended, and the number of its record
    pub last_at: u64,
    pub last_record: u64,
    // the same of the newest event that set the work at its step: a step's end or a command of the owner
    pub ready_at: u64,
    pub ready_record: u64,
}

impl Work {
    pub fn visit(&self, step: usize) -> u32 {
        self.flow
            .steps
            .get(step)
            .and_then(|step| self.visits.get(&step.name))
            .copied()
            .unwrap_or(0)
    }

    // the harness the sessions of the step run on: those of a checking step on the checking harness, where the work has
    // one; an operation and a consent run on none
    pub fn harness_at(&self, step: usize) -> Option<&str> {
        let step = self.flow.steps.get(step)?;
        match (&step.kind, &self.checking_harness) {
            (_, Some(checking)) if step.is_checking() => Some(checking),
            (StepKind::Session { .. }, _) => Some(&self.harness),
            _ => None,
        }
    }

    // what the steps of the work recorded in its repositories, and behind that what came from its collected child works;
    // a session that committed nothing hands the start commit back
    pub fn recorded_commits(&self) -> impl Iterator<Item = &RecordedCommit> {
        let runs = self.history.iter().filter_map(|entry| match entry {
            Entry::Step(run) => Some(&run.commits),
            _ => None,
        });
        runs.flatten().chain(&self.collected)
    }

    // The history without what moved nothing: the remarks sent to the work, the repositories it was
    // given, the changes of its harness, and a stop before a session or during the wait for child
    // works with the retry that answers it.
    // What reads the history by the place of its entries reads this.
    pub fn moves(&self) -> Vec<&Entry> {
        let mut stopped = false;
        self.history
            .iter()
            .filter(|entry| match entry {
                Entry::Remark { sent: true, .. }
                | Entry::Command {
                    command: Command::Repository | Command::Harness,
                    ..
                } => false,
                Entry::Stop {
                    step,
                    reason,
                    waited,
                    ..
                } if *waited || self.before_session(step, reason) => {
                    stopped = true;
                    false
                }
                Entry::Command {
                    command: Command::Retry,
                    ..
                } if stopped => {
                    stopped = false;
                    false
                }
                _ => {
                    stopped = false;
                    true
                }
            })
            .collect()
    }

    // Whether the machine raised the stop while it prepared a session of the step, so that no
    // session ran. A refusal by the hosting also stops an operation, which did run. A stop of an
    // earlier flow may read wrong here: it lies before the change of the flow, and what reads the
    // last moves does not look past that.
    fn before_session(&self, step: &str, reason: &StopReason) -> bool {
        matches!(
            reason,
            StopReason::HostingRefused { .. }
                | StopReason::NoCommitIdentity
                | StopReason::ToolchainInstallFailed { .. }
                | StopReason::HostToolMissing { .. }
        ) && self
            .flow
            .steps
            .iter()
            .any(|known| known.name == step && matches!(known.kind, StepKind::Session { .. }))
    }

    // why the next session of the step the work is ready at starts
    pub fn start_reason(&self, step: usize) -> StartReason {
        match self.moves().as_slice() {
            [
                ..,
                Entry::Unfinished {
                    cause: Some(Cause::Limit { .. }),
                    ..
                },
            ] => StartReason::AfterLimit,
            // the session that met no working login starts over
            [
                ..,
                Entry::Unfinished {
                    cause: Some(Cause::Login),
                    session: Some(session),
                    ..
                },
            ] => session.reason,
            [.., Entry::Unfinished { .. }] => StartReason::FreshStart,
            [.., Entry::Answer { .. }] => StartReason::AfterAnswer,
            [
                ..,
                Entry::Command {
                    command: Command::Retry,
                    ..
                },
            ]
            | [
                ..,
                Entry::Command {
                    command: Command::Back,
                    ..
                },
                Entry::Remark { .. },
            ] => StartReason::OwnerCommand,
            _ if self.visit(step) > 1 => StartReason::Round,
            _ => StartReason::FirstRun,
        }
    }

    fn name(&self, step: usize) -> String {
        self.flow.steps[step].name.clone()
    }

    // What a command on the work rests on, in one line: the state, the step and its visit, as in
    // `waiting-consent Approve 2`, or `ended`. It follows from the store alone, since the receipt keeps it for good.
    pub fn precondition(&self) -> String {
        let (state, step) = match self.status {
            Status::Ready { step } => ("running", step),
            Status::WaitingAnswer { step, .. } => ("waiting-answer", step),
            Status::WaitingConsent { step } => ("waiting-consent", step),
            Status::WaitingProposal { step, .. } => ("waiting-proposal", step),
            Status::Stopped { step, .. } => ("stopped", step),
            Status::WaitingChildren { step } => ("waiting-for-children", step),
            Status::Ended { .. } => return "ended".into(),
        };
        format!("{state} {} {}", self.name(step), self.visit(step))
    }

    pub fn files(&self) -> BTreeMap<String, Origin> {
        let mut files = BTreeMap::from([(REQUEST_FILE.to_string(), Origin::Filing)]);
        for entry in &self.history {
            match entry {
                Entry::Step(run) => {
                    for file in &run.removed {
                        files.remove(file);
                    }
                    let children = run.children_file.map(|_| CHILDREN_FILE.to_string());
                    for file in run.files.iter().cloned().chain(children) {
                        let origin = Origin::Step {
                            step: run.step.clone(),
                            visit: run.visit,
                        };
                        files.insert(file, origin);
                    }
                }
                Entry::Consent {
                    remark: Some(file), ..
                } => {
                    files.insert(file.clone(), Origin::Remark);
                }
                Entry::Remark { file, .. } => {
                    files.insert(file.clone(), Origin::Remark);
                }
                Entry::Answer { file } => {
                    files.insert(file.clone(), Origin::Answer);
                }
                Entry::Consent { remark: None, .. }
                | Entry::Unfinished { .. }
                | Entry::Stop { .. }
                | Entry::Command { .. } => {}
            }
        }
        for (to, attached) in &self.attachments {
            if let Some(origin) = files.get(to).cloned() {
                files.extend(attached.iter().map(|file| (file.clone(), origin.clone())));
            }
        }
        files
    }

    // The wait for child works ends, and the record brings CHILDREN_FILE. No step of the work ran since the one that
    // listed them.
    fn end_wait(&mut self) {
        let brought = (self.last_record, self.history.len());
        let mut entries = self.history.iter_mut().rev();
        let listing = entries.find_map(|entry| match entry {
            Entry::Step(run) => Some(run),
            _ => None,
        });
        if let Some(run) = listing {
            run.children_file = Some(brought);
        }
    }

    pub fn since_last_consent(&self) -> &[Entry] {
        let start = self
            .history
            .iter()
            .rposition(|entry| matches!(entry, Entry::Consent { .. }))
            .map_or(0, |index| index + 1);
        &self.history[start..]
    }

    pub fn last_run_of(&self, step: &str, visit: Option<u32>) -> Option<&StepRun> {
        self.history.iter().rev().find_map(|entry| match entry {
            Entry::Step(run) if run.step == step && visit.is_none_or(|v| v == run.visit) => {
                Some(run)
            }
            _ => None,
        })
    }

    // the step and the visit whose unfinished session left its files on the executor: they last
    // until a session of another visit starts or the work ends
    pub fn unfinished_step(&self) -> Option<(&str, u32)> {
        let at = self.status.step()?;
        // an operation has no session and leaves the files as they were
        let (step, visit) = self
            .history
            .iter()
            .rev()
            .find_map(|entry| match entry {
                Entry::Unfinished { step, visit, .. } => Some(Some((step.as_str(), *visit))),
                Entry::Step(run) if run.session.is_some() => Some(None),
                _ => None,
            })
            .flatten()?;
        let same_visit = self.flow.steps[at].name == step && self.visit(at) == visit;
        (self.session.is_none() || same_visit).then_some((step, visit))
    }

    // ends the running session of the step with what its report carried
    fn end_session(&mut self, step: usize, usage: Option<Usage>, at: u64) -> Option<Session> {
        let running = self.session.take()?;
        let StepKind::Session { class, .. } = &self.flow.steps.get(step)?.kind else {
            return None;
        };
        Some(Session {
            harness: self.harness_at(step)?.to_string(),
            class: class.clone(),
            reason: running.reason,
            seconds: at.saturating_sub(running.at),
            ended: at,
            usage: usage.unwrap_or_default(),
        })
    }

    // the recorded commit of each repository in which the work committed something
    pub fn written(&self) -> Vec<RecordedCommit> {
        let commits = self.commits.iter();
        commits
            .filter(|(repository, commit)| self.starts.get(*repository) != Some(*commit))
            .map(|(repository, commit)| RecordedCommit {
                repository: repository.clone(),
                commit: commit.clone(),
            })
            .collect()
    }

    // whether the child works that the step lists are collected on the branch of the work
    fn collects(&self, step: usize) -> bool {
        let named = self.flow.steps.get(step).and_then(Step::child_works);
        named.is_some_and(|named| named.collected)
    }

    // The step that follows once the child works of this one have ended: the consent directly behind it, where there is
    // one, let them start.
    pub fn behind_children(&self, step: usize) -> usize {
        let next = self.flow.steps.get(step + 1);
        let consent = next.is_some_and(|next| next.kind == StepKind::Consent);
        step + if consent { 2 } else { 1 }
    }

    // the step that listed the child works for which the work waits, also where a restore stopped it during that wait
    pub fn listing_step(&self) -> Option<usize> {
        let mut stops = self.history.iter().rev().filter_map(|entry| match entry {
            Entry::Stop { waited, .. } => Some(*waited),
            _ => None,
        });
        match self.status {
            Status::WaitingChildren { step } => Some(step),
            Status::Stopped { step, .. } => stops.next()?.then_some(step),
            _ => None,
        }
    }

    // The commit at which a child work starts in the repository: a collected one where this work, its parent, stands, and
    // one that only reads what a merge closed for the parent at the head that the parent reads. None: at the base branch
    // as it is at the first session.
    fn child_start(&self, held: &WorkRepository, collected: bool) -> Option<String> {
        let name = &held.name;
        match self.closed.get(name) {
            Some(head) if !held.writable => head.clone(),
            None if collected => self.commits.get(name).or(self.starts.get(name)).cloned(),
            _ => None,
        }
    }

    fn enter(&mut self, step: usize) {
        // the entries of a list become works only where the work goes past it
        self.listed.clear();
        self.fresh_starts = 0;
        self.ready_at = self.last_at;
        self.ready_record = self.last_record;
        if let Some(next) = self.flow.steps.get(step) {
            *self.visits.entry(next.name.clone()).or_default() += 1;
            // the checks are read again, but for a merged pull request
            if next.kind == StepKind::Operation(Operation::WaitForChecks) {
                for pull in self.pull_requests.values_mut().filter(|pull| !pull.merged) {
                    pull.green = None;
                }
            }
        }
        self.status = match self.flow.steps.get(step) {
            None => Status::Ended { by_owner: false },
            Some(next) if next.kind == StepKind::Consent => Status::WaitingConsent { step },
            Some(_) => Status::Ready { step },
        };
    }

    fn end_step(&mut self, step: usize, mut run: StepRun) {
        let verdict = run.verdict.clone();
        let uses_round = run.uses_round();
        if uses_round
            && matches!(verdict, Verdict::NotPassed { .. })
            && self.flow.steps[step].kind == StepKind::Operation(Operation::WaitForChecks)
        {
            self.red_checks += 1;
        }
        // the same commit of the base again: the session did not resolve the conflict
        let returned = run
            .conflicts
            .iter()
            .find(|conflict| self.conflicts.get(&conflict.repository) == Some(&conflict.commit))
            .map(|conflict| StopReason::ConflictReturned {
                repository: conflict.repository.clone(),
                base: conflict.base.clone(),
            });
        run.spared = uses_round && returned.is_some();
        for conflict in &run.conflicts {
            self.conflicts
                .insert(conflict.repository.clone(), conflict.commit.clone());
        }
        self.stand_at(&run.commits);
        self.history.push(Entry::Step(run));
        match verdict {
            Verdict::ChildWorks { children } => {
                // the consent directly behind the step lets them start
                match self.behind_children(step) > step + 1 {
                    true => self.enter(step + 1),
                    false => self.status = Status::WaitingChildren { step },
                }
                self.listed = children;
            }
            Verdict::Passed { .. } => self.enter(step + 1),
            Verdict::Question { questions } => {
                self.status = Status::WaitingAnswer { step, questions }
            }
            Verdict::FlowProposal { report } => {
                self.status = Status::WaitingProposal {
                    step,
                    proposal: report,
                }
            }
            Verdict::NotPassed { .. } => match (returned, self.flow.steps[step].back) {
                (Some(returned), _) => self.stop(step, returned),
                (None, None) => self.stop(step, StopReason::NoWayBack),
                (None, Some(back)) if !uses_round => self.enter(back),
                // a limit of N allows N ways back; the work stops at the next step not passed
                (None, Some(_)) if self.rounds_used >= self.flow.rounds => {
                    self.stop(step, StopReason::RoundLimit)
                }
                (None, Some(back)) => {
                    self.rounds_used += 1;
                    self.enter(back);
                }
            },
        }
    }

    // these are the recorded commits of their repositories from now on, and no check was read on a new one
    fn stand_at(&mut self, commits: &[RecordedCommit]) {
        for recorded in commits {
            let before = self
                .commits
                .insert(recorded.repository.clone(), recorded.commit.clone());
            if before.as_ref() != Some(&recorded.commit)
                && let Some(pull) = self.pull_requests.get_mut(&recorded.repository)
            {
                pull.green = None;
            }
        }
    }

    fn stop(&mut self, step: usize, reason: StopReason) {
        let waits = matches!(self.status, Status::WaitingChildren { .. });
        self.history.push(Entry::Stop {
            step: self.name(step),
            reason: reason.clone(),
            found: Vec::new(),
            waited: waits && reason == StopReason::Restored,
        });
        self.status = Status::Stopped { step, reason };
    }

    // whether the work may still commit in the repository that it holds
    pub fn writes_to(&self, held: &WorkRepository) -> bool {
        held.writable && !self.closed.contains_key(&held.name)
    }

    pub fn writes_to_several(&self) -> bool {
        let written = self.repositories.iter().filter(|held| held.writable);
        written.count() > 1
    }

    // the pull requests as an operation found them, or as the hosting showed them before a session
    fn found(&mut self, pull_requests: Vec<RecordedPullRequest>) {
        let several = self.writes_to_several();
        for mut pull in pull_requests {
            if let Some(known) = self.pull_requests.get(&pull.repository) {
                // a merge is not undone, but a later commit gets a pull request of its own
                pull.merged |= known.merged && known.number == pull.number;
                // only Wait for checks reads checks
                pull.green = pull.green.or(known.green);
            }
            if pull.merged && several {
                self.closed.entry(pull.repository.clone()).or_default();
            }
            self.pull_requests.insert(pull.repository.clone(), pull);
        }
    }

    fn command(&mut self, command: Command, step: usize, description: String) {
        self.history.push(Entry::Command {
            command,
            step: self.name(step),
            description,
        });
    }

    fn stands(&self) -> Result<usize, String> {
        let step = self.status.step();
        step.ok_or_else(|| format!("work `{}` has ended", self.id))
    }

    fn waits(&self) -> Result<usize, String> {
        let step = self.status.step().filter(|_| self.status.waits_for_owner());
        step.ok_or_else(|| format!("work `{}` does not wait for the owner", self.id))
    }

    fn stopped(&self) -> Result<(usize, StopReason), String> {
        match &self.status {
            Status::Stopped { step, reason } => Ok((*step, reason.clone())),
            _ => Err(format!("work `{}` is not stopped", self.id)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefinedFlow {
    pub flow: Flow,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub projects: BTreeMap<String, Project>,
    pub owner_flows: BTreeMap<String, DefinedFlow>,
    pub project_flows: BTreeMap<(String, String), DefinedFlow>,
    pub default_flow: Option<String>,
    // each skill with its level: `None` for the owner's library, or the project
    pub skills: BTreeSet<(Option<String>, String)>,
    pub standing_answers: Vec<StandingAnswer>,
    // the highest number that a standing answer has or had
    last_standing_answer: u32,
    // the configurations the owner added, each by its name, as the text was added
    pub harnesses: BTreeMap<String, String>,
    // the session limits the owner set in place of those of the configurations, each by the name of its harness
    pub session_limits: BTreeMap<String, u32>,
    // the entries of the class tables the owner set in place of those of the configurations, each by its harness and class
    pub class_entries: BTreeMap<(String, String), ClassEntry>,
    // the last limit of each harness that cut a session, by its name; it may be over
    pub limits: BTreeMap<String, Limit>,
    // why each held harness is held, by its name
    pub held: BTreeMap<String, String>,
    // the number of the record in which the owner last resumed each harness, by its name
    pub resumed: BTreeMap<String, u64>,
    // whether the owner suspended factory work
    pub suspended: bool,
    pub works: Vec<Work>,
    // the highest number that a work has or had, also in a store that a restore replaced
    pub last_work: u64,
    // the time and the file of the last restore, and the number of its record
    pub restored: Option<(u64, String)>,
    restore_record: u64,
    // From the last record of the restored backup to its restore, in seconds since the Unix epoch: what the factory did
    // in this time the store does not know. None again once the next backup is made.
    pub gap: Option<(u64, u64)>,
    // the receipt of each command by its identity, with the time of its record
    pub receipts: BTreeMap<String, (u64, Receipt)>,
    // the time of the last backup, as its event writes it
    pub last_backup: Option<String>,
    // the first event that does not apply, by the number of its record; no engine starts on a log with one
    pub fault: Option<(u64, String)>,
    // the number and the time of the record being folded, those of the last one once the fold is done
    pub record: u64,
    at: u64,
}

impl State {
    // each record with its number and its time in seconds since the Unix epoch
    pub fn fold<'a>(records: impl IntoIterator<Item = (u64, u64, &'a Event)>) -> State {
        let mut state = State::default();
        for text in LIBRARY {
            let flow = Flow::parse(text).expect("a library flow parses");
            let text = text.to_string();
            state
                .owner_flows
                .insert(flow.name.clone(), DefinedFlow { flow, text });
        }
        for (record, at, event) in records {
            // it is the first event of its record
            if let Event::Restored { at: restored, .. } = event {
                state.gap = Some((state.at, *restored));
            }
            (state.record, state.at) = (record, at);
            if let Err(reason) = state.apply(event) {
                state.fault.get_or_insert((record, reason));
            }
        }
        state
    }

    pub fn flow(&self, project: &str, name: &str) -> Option<&DefinedFlow> {
        self.project_flows
            .get(&(project.to_string(), name.to_string()))
            .or_else(|| self.owner_flows.get(name))
    }

    // the level a work of the project takes a skill from: the project's before the owner's
    pub fn skill_level<'a>(&self, project: &'a str, skill: &str) -> Option<Option<&'a str>> {
        let own = (Some(project.to_string()), skill.to_string());
        if self.skills.contains(&own) {
            Some(Some(project))
        } else {
            self.skills
                .contains(&(None, skill.to_string()))
                .then_some(None)
        }
    }

    pub fn work(&self, id: &str) -> Option<&Work> {
        self.works.iter().find(|work| work.id == id)
    }

    pub fn next_work_id(&self) -> String {
        format!("w{}", self.last_work + 1)
    }

    pub fn next_standing_answer_id(&self) -> u32 {
        self.last_standing_answer + 1
    }

    pub fn standing_answers_for(&self, project: &str) -> Vec<&StandingAnswer> {
        self.standing_answers
            .iter()
            .filter(|answer| answer.project.as_deref().is_none_or(|p| p == project))
            .collect()
    }

    // the limit the harness is in at `now`, in seconds since the Unix epoch
    pub fn limit(&self, harness: &str, now: u64) -> Option<&Limit> {
        self.limits.get(harness).filter(|limit| now < limit.over_at)
    }

    // Ended works whose cleanup has not run, in the order of filing. That of a collected child work waits for its parent
    // to take the commits, which the files of the child work may hold alone, or to end. A parent is cleaned up behind its
    // child works, so its own cleanup tells that nothing of them is left to do.
    pub fn owed_cleanups(&self) -> impl Iterator<Item = &Work> {
        let owes = |work: &Work| work.status.is_ended() && work.cleanup.is_none();
        let kept = |work: &Work| {
            let parent = work.parent.as_deref().filter(|_| work.uncollected);
            let parent = parent.and_then(|parent| self.work(parent));
            parent.is_some_and(|parent| !parent.status.is_ended())
        };
        let works = self.works.iter();
        works.filter(move |work| owes(work) && !kept(work) && !self.children(&work.id).any(owes))
    }

    // the child works of every list of the work, in the order in which they were listed
    pub fn children(&self, parent: &str) -> impl Iterator<Item = &Work> {
        let works = self.works.iter();
        works.filter(move |work| work.parent.as_deref() == Some(parent))
    }

    // the collected child work of a waiting parent that walked to its end and whose commits the parent is to take before
    // the next one is filed
    pub fn to_collect(&self, parent: &Work) -> Option<&Work> {
        let waits = matches!(parent.status, Status::WaitingChildren { .. });
        self.works.iter().find(|work| {
            waits
                && work.uncollected
                && work.status.is_ended()
                && work.parent.as_ref() == Some(&parent.id)
        })
    }

    // Works that wait for their child works and are owed an act: that they take the commits of a child work, the filing of
    // the next entry of the list, or that the work goes on, as every child work has ended. Collected child works walk one
    // at a time.
    pub fn owed_parents(&self) -> impl Iterator<Item = &Work> {
        let ended = |parent: &Work| {
            let mut children = self.children(&parent.id);
            children.all(|work| work.status.is_ended())
        };
        self.works.iter().filter(move |work| match work.status {
            Status::WaitingChildren { step } => {
                (!work.listed.is_empty() && !work.collects(step)) || ended(work)
            }
            _ => false,
        })
    }

    // ended works whose files the executor has not removed, though the rest of their cleanup ran
    pub fn owed_files(&self) -> impl Iterator<Item = &Work> {
        self.works.iter().filter(|work| {
            let cleanup = work.cleanup.as_ref();
            cleanup.is_some_and(|cleanup| cleanup.files_stayed.is_some())
        })
    }

    // whether the work had ended in the backup that the store was last restored from
    pub fn ended_before_restore(&self, work: &Work) -> bool {
        work.status.is_ended() && work.last_record < self.restore_record
    }

    // The limit of the harness cut a session: the reset `named` with the cut holds where it is still ahead, or else the
    // latest one ahead among its `spent` windows, since the harness is free again once the last of them resets.
    // One further ahead than the longest window counts as unknown: a session may write any number where its adapter
    // reads the reset, and nothing ends a limit before that.
    // Sessions that ran side by side are cut one after another, and not each of them names a reset, so the latest one
    // known holds for the harness.
    fn limited(&mut self, harness: String, named: Option<u64>, spent: Vec<u64>) {
        let at = self.at;
        let ahead = |resets_at: &u64| *resets_at > at && *resets_at <= at + LONGEST_WINDOW;
        let known = self.limits.get(&harness).and_then(|limit| limit.resets_at);
        let spent = spent.into_iter().filter(ahead).max();
        let resets_at = named.filter(ahead).or(spent).max(known.filter(ahead));
        // one second past the reset, since the harness names it to the second
        let over_at = resets_at.unwrap_or(at + LIMIT_PAUSE) + 1;
        self.limits.insert(harness, Limit { resets_at, over_at });
    }

    fn work_mut(&mut self, id: &str) -> Result<&mut Work, String> {
        let (record, at) = (self.record, self.at);
        let mut works = self.works.iter_mut();
        let work = works.find(|work| work.id == id);
        let work = work.ok_or_else(|| format!("no work `{id}`"))?;
        if !work.status.is_ended() {
            (work.last_record, work.last_at) = (record, at);
        }
        Ok(work)
    }

    // nothing of the collected child work is to go to its parent any more
    fn settle(&mut self, child: &str, parent: &str) -> Result<(), String> {
        let mut works = self.works.iter_mut();
        let child_of =
            |work: &&mut Work| work.id == child && work.parent.as_deref() == Some(parent);
        works
            .find(child_of)
            .filter(|work| work.uncollected)
            .ok_or_else(|| format!("work `{parent}` has no child work `{child}` to collect"))?
            .uncollected = false;
        Ok(())
    }

    // the work, where its flow has the step
    fn work_at(&mut self, id: &str, step: usize) -> Result<&mut Work, String> {
        let work = self.work_mut(id)?;
        match step < work.flow.steps.len() {
            true => Ok(work),
            false => Err(format!("the flow of work `{id}` has no step {step}")),
        }
    }

    // An event the engine recorded always applies. One that does not is told, and not passed over: this engine does not
    // know what the one that wrote it meant.
    fn apply(&mut self, event: &Event) -> Result<(), String> {
        match event.clone() {
            Event::Restored {
                at,
                file,
                last_work,
            } => {
                self.restored = Some((at, file));
                self.restore_record = self.record;
                self.last_work = self.last_work.max(last_work);
            }
            Event::CommandReceived(receipt) => {
                let identity = receipt.identity.clone();
                self.receipts.insert(identity, (self.at, receipt));
            }
            Event::CommandEnded { identity, failure } => {
                let receipt = self.receipts.get_mut(&identity).map(|(_, receipt)| receipt);
                let receipt = receipt
                    .filter(|receipt| receipt.executing)
                    .ok_or_else(|| format!("no command `{identity}` is carried out"))?;
                (receipt.executing, receipt.failure) = (false, failure);
            }
            Event::BackupMade { at } => {
                self.last_backup = Some(at);
                self.gap = None;
            }
            Event::ProjectSet(data) => {
                let mut forbidden = Vec::new();
                for id in &data.forbidden {
                    forbidden.push(Operation::from_id(id).ok_or_else(|| {
                        format!(
                            "project `{}` forbids `{id}`, which is not an operation of the factory",
                            data.project
                        )
                    })?);
                }
                let instructions = self
                    .projects
                    .remove(&data.project)
                    .map(|project| project.instructions)
                    .unwrap_or_default();
                self.projects.insert(
                    data.project.clone(),
                    Project {
                        forbidden,
                        instructions,
                        data,
                    },
                );
            }
            Event::FlowAdded { project, text } => {
                let flow = Flow::parse(&text)
                    .map_err(|error| format!("the flow does not parse: {error}"))?;
                let name = flow.name.clone();
                let defined = DefinedFlow { flow, text };
                match project {
                    Some(project) => {
                        self.project_flows.insert((project, name), defined);
                    }
                    None => {
                        self.owner_flows.insert(name, defined);
                    }
                }
            }
            Event::DefaultFlowSet { flow } => self.default_flow = Some(flow),
            // shortcut: the text is not read here, since its parser is in `sessions`, so one that a later parser
            // refuses is missing from the lists without a word; raise the format of the store with such a parser
            Event::HarnessAdded { harness, text } => {
                self.harnesses.insert(harness, text);
            }
            // one resume ends the hold, and the owner has read its first reason
            Event::HarnessHeld { harness, reason } => {
                self.held.entry(harness).or_insert(reason);
            }
            Event::HarnessResumed { harness } => {
                self.held.remove(&harness);
                self.resumed.insert(harness, self.record);
            }
            Event::FactorySuspended => self.suspended = true,
            Event::FactoryResumed => self.suspended = false,
            Event::HarnessLimitSet { harness, limit } => {
                match limit {
                    Some(limit) => self.session_limits.insert(harness, limit),
                    None => self.session_limits.remove(&harness),
                };
            }
            Event::HarnessClassSet {
                harness,
                class,
                entry,
            } => {
                match entry {
                    Some(entry) => self.class_entries.insert((harness, class), entry),
                    None => self.class_entries.remove(&(harness, class)),
                };
            }
            Event::SkillAdded { project, skill } => {
                self.skills.insert((project, skill));
            }
            Event::InstructionsSet {
                project,
                repository,
            } => {
                let known = self.projects.get_mut(&project);
                let known = known.ok_or_else(|| format!("no project `{project}`"))?;
                if !known.instructions.contains(&repository) {
                    known.instructions.push(repository);
                }
            }
            Event::StandingAnswerAdded { id, project, text } => {
                self.last_standing_answer = self.last_standing_answer.max(id);
                self.standing_answers
                    .push(StandingAnswer { id, project, text });
            }
            Event::StandingAnswerRemoved { id } => {
                self.standing_answers.retain(|answer| answer.id != id);
            }
            Event::WorkFiled {
                work,
                project,
                flow,
                harness,
                checking_harness,
                earlier,
                repositories,
                toolchains,
                child_flows,
                parent,
            } => {
                if !self.projects.contains_key(&project) {
                    return Err(format!("no project `{project}`"));
                }
                let flow = flow_of(&work, &flow)?;
                let child_flows = child_flows_of(&work, child_flows)?;
                let (mut uncollected, mut starts) = (false, BTreeMap::new());
                // the event names the child work, so the times of the parent stay
                if let Some(parent) = &parent {
                    let known = self.works.iter_mut().find(|work| work.id == *parent);
                    let none = || format!("work `{parent}` lists no more child works");
                    let known = known
                        .filter(|work| !work.listed.is_empty())
                        .ok_or_else(none)?;
                    let Status::WaitingChildren { step } = known.status else {
                        return Err(none());
                    };
                    known.listed.remove(0);
                    uncollected = known.collects(step);
                    let held = repositories.iter();
                    let start = held.filter_map(|held| {
                        let start = known.child_start(held, uncollected)?;
                        Some((held.name.clone(), start))
                    });
                    starts = start.collect();
                }
                let mut work = Work {
                    id: work,
                    project,
                    harness,
                    checking_harness,
                    earlier,
                    repositories,
                    toolchains,
                    child_flows,
                    parent,
                    uncollected,
                    listed: Vec::new(),
                    history: Vec::new(),
                    attachments: BTreeMap::new(),
                    visits: BTreeMap::new(),
                    flow,
                    rounds_used: 0,
                    fresh_starts: 0,
                    session: None,
                    sessions: Vec::new(),
                    commits: BTreeMap::new(),
                    collected: Vec::new(),
                    starts,
                    conflicts: BTreeMap::new(),
                    pull_requests: BTreeMap::new(),
                    pushed: BTreeSet::new(),
                    closed: BTreeMap::new(),
                    status: Status::Ended { by_owner: false },
                    cleanup: None,
                    red_checks: 0,
                    filed_at: self.at,
                    last_at: self.at,
                    last_record: self.record,
                    ready_at: self.at,
                    ready_record: self.record,
                };
                work.enter(0);
                self.last_work = self.last_work.max(work_number(&work.id).unwrap_or(0));
                self.works.push(work);
            }
            Event::StepEnded {
                work,
                step,
                verdict,
                files,
                removed,
                commits,
                conflicts,
                reviews,
                pull_requests,
                usage,
            } => {
                let (record, at) = (self.record, self.at);
                let work = self.work_at(&work, step)?;
                let told = |known: &String| pull_requests.iter().any(|p| p.repository == *known);
                // an operation of format 1 hands back no reviews
                let untold = reviews.is_empty()
                    && work.writes_to_several()
                    && !work.pull_requests.keys().all(told);
                work.found(pull_requests);
                let session = work.end_session(step, usage, at);
                work.end_step(
                    step,
                    StepRun {
                        step: work.name(step),
                        visit: work.visit(step),
                        verdict,
                        files,
                        removed,
                        commits,
                        conflicts,
                        spared: false,
                        reviews,
                        record,
                        children_file: None,
                        untold: untold && session.is_none(),
                        session,
                    },
                );
            }
            Event::SessionStarted {
                work,
                reason,
                starts,
                merged,
                heads,
                ..
            } => {
                let (record, at) = (self.record, self.at);
                let work = self.work_mut(&work)?;
                for start in starts {
                    work.starts.entry(start.repository).or_insert(start.commit);
                }
                work.found(merged);
                for head in heads {
                    if let Some(known) = work.closed.get_mut(&head.repository) {
                        known.get_or_insert(head.commit);
                    }
                }
                work.session = Some(Running { reason, at, record });
                work.sessions.push(at);
                // a fresh start that met no working login is counted already
                let again = matches!(
                    work.moves().last(),
                    Some(Entry::Unfinished {
                        cause: Some(Cause::Login),
                        ..
                    })
                );
                if reason == StartReason::FreshStart && !again {
                    work.fresh_starts += 1;
                }
            }
            Event::StepUnfinished {
                work,
                step,
                reason,
                known,
                usage,
                stop,
                cause,
                lost,
            } => {
                let at = self.at;
                let spent = usage
                    .iter()
                    .flat_map(|usage| &usage.limits)
                    .filter(|window| window.used_percent >= 100)
                    .map(|window| window.resets_at)
                    .collect();
                let work = self.work_at(&work, step)?;
                let mut session = work.end_session(step, usage, at);
                // shortcut: a session lost with the engine counts no time, though it may have run until the engine went; record it with no duration once the reply `work` can hold one.
                if let Some(session) = session.as_mut().filter(|_| lost) {
                    session.seconds = 0;
                }
                work.history.push(Entry::Unfinished {
                    step: work.name(step),
                    visit: work.visit(step),
                    fresh_starts: work.fresh_starts,
                    reason,
                    cause,
                    session,
                });
                // the owner ended the work before its session ended: that is recorded, and nothing comes of it
                if work.status.is_ended() {
                    return Ok(());
                }
                // with a known reason and a fresh start left the work stays ready at the step; a session its
                // harness cut needs none
                if let Some(stop) = stop {
                    work.stop(step, stop);
                } else if !known {
                    work.stop(step, StopReason::UnknownEnd);
                } else if cause.is_none() && work.fresh_starts >= FRESH_STARTS {
                    work.stop(step, StopReason::Unfinished);
                }
                let harness = work.harness_at(step).map(str::to_string);
                if let (Some(Cause::Limit { resets_at }), Some(harness)) = (cause, harness) {
                    self.limited(harness, resets_at, spent);
                }
            }
            Event::StepStopped {
                work,
                step,
                reason,
                pull_requests,
                pushed,
            } => {
                if let StopReason::ChildLacksStart { child } = &reason {
                    self.settle(child, &work)?;
                    // the owner sends the work back for another list or ends it
                    let parent = self.work_mut(&work)?;
                    parent.listed.clear();
                    parent.end_wait();
                }
                let work = self.work_at(&work, step)?;
                work.session = None;
                work.pushed.extend(pushed);
                work.stop(step, reason);
                if let Some(Entry::Stop { found, .. }) = work.history.last_mut() {
                    *found = pull_requests
                        .iter()
                        .map(|pull| pull.repository.clone())
                        .collect();
                }
                work.found(pull_requests);
            }
            // an answer at a proposal declines it
            Event::QuestionAnswered { work, file } => {
                let work = self.work_mut(&work)?;
                let (Status::WaitingAnswer { step, .. } | Status::WaitingProposal { step, .. }) =
                    work.status
                else {
                    return Err(format!("work `{}` waits for no answer", work.id));
                };
                work.history.push(Entry::Answer { file });
                work.status = Status::Ready { step };
                work.ready_at = work.last_at;
                work.ready_record = work.last_record;
            }
            Event::WorkRetried {
                work,
                rounds,
                limit,
            } => {
                let work = self.work_mut(&work)?;
                let (step, reason) = work.stopped()?;
                match (reason, work.flow.steps[step].back) {
                    (StopReason::RoundLimit, Some(back)) => {
                        let more = rounds.unwrap_or(1);
                        let rounds = if more == 1 { "round" } else { "rounds" };
                        work.command(Command::Retry, step, format!("{more} more {rounds}"));
                        work.flow.rounds = limit.ok_or_else(|| {
                            let work = &work.id;
                            format!("the retry of work `{work}` at its round limit names no limit")
                        })?;
                        // the way back the limit held is taken now and uses one of the new rounds
                        work.rounds_used += 1;
                        work.enter(back);
                    }
                    (reason, _) => {
                        let waited = work.listing_step().is_some();
                        work.command(Command::Retry, step, String::new());
                        if waited {
                            // the list is made and may be walked in part, so no session makes a second one
                            work.status = Status::WaitingChildren { step };
                        } else if work.before_session(&work.name(step), &reason) {
                            // no session ran, so the visit goes on with its fresh starts
                            work.ready_at = work.last_at;
                            work.ready_record = work.last_record;
                            work.status = Status::Ready { step };
                        } else {
                            work.enter(step);
                        }
                    }
                }
            }
            Event::WorkSentBack { work, to, remark } => {
                let work = self.work_at(&work, to)?;
                let (step, _) = work.stopped()?;
                work.command(Command::Back, step, format!("to {}", work.name(to)));
                work.history.push(Entry::Remark {
                    file: remark,
                    sent: false,
                });
                work.enter(to);
            }
            Event::StepPassedByOwner { work } => {
                let work = self.work_mut(&work)?;
                let (step, _) = work.stopped()?;
                work.command(Command::Pass, step, String::new());
                work.enter(step + 1);
            }
            Event::RemarkSent { work, file } => {
                let work = self.work_mut(&work)?;
                work.history.push(Entry::Remark { file, sent: true });
            }
            Event::FilesAttached { work, to, files } => {
                self.work_mut(&work)?.attachments.insert(to, files);
            }
            Event::WorkEnded { work } => {
                let work = self.work_mut(&work)?;
                let step = work.stands()?;
                if work.listing_step().is_some() {
                    work.end_wait();
                }
                work.command(Command::End, step, String::new());
                // a session that runs stays open for the record of its end
                work.status = Status::Ended { by_owner: true };
                work.listed.clear();
                // the next collected child work starts from the state before this one
                work.uncollected = false;
            }
            Event::WorkCleanedUp {
                work,
                left,
                files_stayed,
            } => {
                let work = self.work_mut(&work)?;
                if !work.status.is_ended() {
                    return Err(format!("work `{}` has not ended", work.id));
                }
                work.cleanup = Some(Cleanup { left, files_stayed });
            }
            Event::FlowChanged {
                work,
                flow,
                at,
                child_flows,
            } => {
                let work = self.work_mut(&work)?;
                let step = work.waits()?;
                let flow = flow_of(&work.id, &flow)?;
                let child_flows = child_flows_of(&work.id, child_flows)?;
                let Some(target) = flow.steps.get(at) else {
                    return Err(format!("flow `{}` has no step {at}", flow.name));
                };
                let description = format!("to {} at {}", flow.name, target.name);
                if work.listing_step().is_some() {
                    work.end_wait();
                }
                work.command(Command::Flow, step, description);
                // the rounds used stay, the limit comes from the new flow
                work.flow = flow;
                work.child_flows = child_flows;
                work.enter(at);
            }
            Event::RepositoryGiven {
                work,
                repository,
                place,
            } => {
                let given = self.work(&work);
                let start = given.and_then(|child| {
                    let parent = self.work(child.parent.as_deref()?)?;
                    parent.child_start(&repository, child.uncollected)
                });
                let work = self.work_mut(&work)?;
                let step = work.waits()?;
                let mode = match repository.writable {
                    true => "write",
                    false => "read-only",
                };
                let description = format!("{} ({mode})", repository.name);
                work.command(Command::Repository, step, description);
                if let Some(start) = start {
                    let starts = &mut work.starts;
                    starts.entry(repository.name.clone()).or_insert(start);
                }
                let repositories = &mut work.repositories;
                repositories.retain(|held| held.name != repository.name);
                repositories.insert(place.min(repositories.len()), repository);
            }
            Event::ChildCollected {
                work,
                child,
                commits,
            } => {
                let starts = self.work(&child).map(|child| child.starts.clone());
                let parent = self.work_mut(&work)?;
                if !matches!(parent.status, Status::WaitingChildren { .. }) {
                    return Err(format!("work `{work}` waits for no child works"));
                }
                // no session of the parent had what it was given behind its list, so the child work read that first
                for (repository, start) in starts.into_iter().flatten() {
                    if !parent.commits.contains_key(&repository) {
                        parent.starts.entry(repository).or_insert(start);
                    }
                }
                parent.stand_at(&commits);
                parent.collected.extend(commits);
                self.settle(&child, &work)?;
            }
            Event::ChildrenEnded { work } => {
                let work = self.work_mut(&work)?;
                let Status::WaitingChildren { step } = work.status else {
                    return Err(format!("work `{}` waits for no child works", work.id));
                };
                work.end_wait();
                work.enter(work.behind_children(step));
            }
            // the checking steps too, so that the work leaves a held harness, whichever of its two that is
            Event::HarnessChanged { work, harness } => {
                let work = self.work_mut(&work)?;
                let step = work.stands()?;
                work.command(Command::Harness, step, format!("to {harness}"));
                work.harness = harness;
                work.checking_harness = None;
            }
            Event::ConsentGiven {
                work,
                step,
                passed,
                remark,
                struck,
            } => {
                let work = self.work_at(&work, step)?;
                let mut entry = 0;
                work.listed.retain(|_| {
                    entry += 1;
                    !struck.contains(&entry)
                });
                work.history.push(Entry::Consent {
                    step: work.name(step),
                    passed,
                    remark,
                });
                match work.flow.steps[step].back {
                    Some(back) if !passed => work.enter(back),
                    // the list of the step before this one
                    _ if !work.listed.is_empty() => {
                        work.status = Status::WaitingChildren { step: step - 1 }
                    }
                    _ => work.enter(step + 1),
                }
            }
        }
        Ok(())
    }
}

// the number of a work in its identifier, as 7 in `w7`
pub fn work_number(id: &str) -> Option<u64> {
    id.strip_prefix('w')?.parse().ok()
}

fn flow_of(work: &str, text: &str) -> Result<Flow, String> {
    Flow::parse(text).map_err(|error| format!("the flow of work `{work}` does not parse: {error}"))
}

fn child_flows_of(work: &str, texts: Vec<String>) -> Result<Vec<DefinedFlow>, String> {
    let defined = |text: String| {
        Ok(DefinedFlow {
            flow: flow_of(work, &text)?,
            text,
        })
    };
    texts.into_iter().map(defined).collect()
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use super::*;
    use crate::event::{CommandFailure, LimitWindow};

    const FLOW: &str = "flow build\nrounds 2\nsession Build class=standard\nsession Review class=strong back=Build\nconsent Approve back=Build\n";
    const PASSED: Verdict = Verdict::Passed { report: None };

    fn filed() -> Vec<Event> {
        vec![Event::WorkFiled {
            work: "w1".into(),
            project: "shop".into(),
            flow: FLOW.into(),
            harness: "harness".into(),
            checking_harness: None,
            earlier: None,
            repositories: Vec::new(),
            toolchains: Vec::new(),
            child_flows: Vec::new(),
            parent: None,
        }]
    }

    fn ended(step: usize, verdict: Verdict) -> Event {
        Event::StepEnded {
            work: "w1".into(),
            step,
            verdict,
            files: vec!["steps/report.md".into()],
            removed: Vec::new(),
            commits: (step == 0)
                .then(|| RecordedCommit {
                    repository: "api".into(),
                    commit: "build".into(),
                })
                .into_iter()
                .collect(),
            conflicts: Vec::new(),
            reviews: Vec::new(),
            pull_requests: Vec::new(),
            usage: None,
        }
    }

    // Build passes and Review does not, `times` times
    fn reviews_not_passed(times: usize) -> Vec<Event> {
        let mut events = filed();
        for _ in 0..times {
            events.push(ended(0, PASSED));
            events.push(ended(1, not_passed()));
        }
        events
    }

    // at any stop but the round limit
    fn retried() -> Event {
        Event::WorkRetried {
            work: "w1".into(),
            rounds: None,
            limit: None,
        }
    }

    fn retried_to(limit: u32, rounds: Option<u32>) -> Event {
        Event::WorkRetried {
            work: "w1".into(),
            rounds,
            limit: Some(limit),
        }
    }

    fn stopped(step: usize, reason: StopReason) -> Status {
        Status::Stopped { step, reason }
    }

    fn commands(work: &Work) -> Vec<(Command, &str, &str)> {
        work.history
            .iter()
            .filter_map(|entry| match entry {
                Entry::Command {
                    command,
                    step,
                    description,
                } => Some((*command, step.as_str(), description.as_str())),
                _ => None,
            })
            .collect()
    }

    // the state after these records in a factory that knows the project of their works
    fn folded<'a>(records: impl IntoIterator<Item = (u64, u64, &'a Event)>) -> State {
        static SHOP: LazyLock<Event> = LazyLock::new(|| {
            Event::ProjectSet(ProjectData {
                project: "shop".into(),
                ..ProjectData::default()
            })
        });
        State::fold([(0, 0, &*SHOP)].into_iter().chain(records))
    }

    fn fold(events: &[Event]) -> Work {
        let mut state = folded(
            events
                .iter()
                .enumerate()
                .map(|(i, e)| (i as u64, 10 * i as u64, e)),
        );
        assert_eq!(state.fault, None);
        state.works.remove(0)
    }

    fn not_passed() -> Verdict {
        Verdict::NotPassed {
            report: "steps/report.md".into(),
        }
    }

    #[test]
    fn a_checking_step_that_does_not_pass_sends_the_work_back() {
        let work = fold(&reviews_not_passed(1));
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!(work.rounds_used, 1);
        assert_eq!(work.visit(0), 2, "every way back makes a new visit");
        assert_eq!(work.visit(1), 1);
        assert_eq!(work.commits["api"], "build");
    }

    #[test]
    fn the_report_a_passed_step_names_is_kept_with_its_run() {
        let naming = Verdict::Passed {
            report: Some("steps/report.md".into()),
        };
        let mut events = filed();
        events.extend([ended(0, PASSED), ended(1, naming.clone())]);
        let work = fold(&events);
        assert_eq!(work.status, Status::WaitingConsent { step: 2 });
        assert_eq!(work.last_run_of("Review", None).unwrap().verdict, naming);
    }

    #[test]
    fn a_limit_of_two_rounds_allows_two_ways_back_and_stops_at_the_third() {
        let work = fold(&reviews_not_passed(2));
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!(work.rounds_used, 2);

        let work = fold(&reviews_not_passed(3));
        assert_eq!(work.status, stopped(1, StopReason::RoundLimit));
        assert_eq!(work.rounds_used, 2);
        assert_eq!(
            work.history.last(),
            Some(&Entry::Stop {
                step: "Review".into(),
                reason: StopReason::RoundLimit,
                found: Vec::new(),
                waited: false,
            })
        );
    }

    #[test]
    fn a_retry_at_the_round_limit_gives_rounds_and_takes_the_way_back() {
        let mut events = reviews_not_passed(3);
        events.push(retried_to(3, None));
        let work = fold(&events);
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!((work.rounds_used, work.flow.rounds), (3, 3));
        assert_eq!(
            commands(&work),
            [(Command::Retry, "Review", "1 more round")]
        );

        events.push(ended(0, PASSED));
        events.push(ended(1, not_passed()));
        assert_eq!(fold(&events).status, stopped(1, StopReason::RoundLimit));

        events.push(retried_to(6, Some(3)));
        let work = fold(&events);
        assert_eq!((work.rounds_used, work.flow.rounds), (4, 6));
    }

    #[test]
    fn a_retry_at_another_stop_runs_the_stopped_step_in_a_new_visit() {
        let mut events = filed();
        events.push(ended(0, not_passed()));
        events.push(retried());
        let work = fold(&events);
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!(work.visit(0), 2);
        assert_eq!((work.rounds_used, work.flow.rounds), (0, 2));
    }

    #[test]
    fn the_owner_sends_a_stopped_work_back_with_a_remark_and_no_round() {
        let mut events = reviews_not_passed(3);
        events.push(Event::WorkSentBack {
            work: "w1".into(),
            to: 0,
            remark: "factory/remarks/1.md".into(),
        });
        let work = fold(&events);
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!(work.rounds_used, 2);
        assert_eq!(commands(&work), [(Command::Back, "Review", "to Build")]);
        assert_eq!(work.files()["factory/remarks/1.md"], Origin::Remark);
    }

    #[test]
    fn each_command_has_the_receipt_with_the_time_of_its_record_and_moves_nothing_of_its_work() {
        let received = |identity: &str, failure: Option<CommandFailure>| Receipt {
            identity: identity.into(),
            authority: "owner".into(),
            command: "remark".into(),
            target: Some("w1".into()),
            precondition: "running Build 1".into(),
            digest: "00".into(),
            executing: false,
            failure,
        };
        let completed = received("a", None);
        let failed = received(
            "b",
            Some(CommandFailure {
                code: "empty-text".into(),
                description: "a remark needs a text".into(),
                retry_safe: false,
                problems: Vec::new(),
            }),
        );
        let filed = &filed()[0];
        let [one, two] = [&completed, &failed].map(|kept| Event::CommandReceived(kept.clone()));
        let state = folded([(1, 10, filed), (2, 20, &one), (3, 30, &two)]);
        assert_eq!(state.fault, None);
        let kept = [("a", 20, completed), ("b", 30, failed)];
        let kept = kept.map(|(identity, at, receipt)| (identity.to_string(), (at, receipt)));
        assert_eq!(state.receipts, BTreeMap::from(kept));
        assert_eq!(state.works, folded([(1, 10, filed)]).works);
    }

    #[test]
    fn a_command_that_takes_its_time_ends_in_a_later_record_and_the_last_backup_keeps_its_time() {
        let received = |identity: &str| Receipt {
            identity: identity.into(),
            authority: "owner".into(),
            command: "backup".into(),
            target: None,
            precondition: String::new(),
            digest: "00".into(),
            executing: true,
            failure: None,
        };
        let ended = |identity: &str, failure| Event::CommandEnded {
            identity: identity.into(),
            failure,
        };
        let failure = CommandFailure {
            code: "backup-failed".into(),
            description: "no space".into(),
            retry_safe: true,
            problems: Vec::new(),
        };
        let [first, second] = ["a", "b"].map(|identity| Event::CommandReceived(received(identity)));
        let events = [
            (1, 10, first),
            (2, 20, second),
            (3, 30, ended("a", None)),
            (
                3,
                30,
                Event::BackupMade {
                    at: "2026-12-01T10:15:00Z".into(),
                },
            ),
            (4, 40, ended("b", Some(failure.clone()))),
        ];
        let after = |count: usize| {
            folded(
                events[..count]
                    .iter()
                    .map(|(record, at, event)| (*record, *at, event)),
            )
        };
        let begun = after(2);
        assert_eq!(begun.receipts["a"], (10, received("a")));
        assert_eq!((begun.record, begun.last_backup), (2, None));

        let state = after(5);
        assert_eq!(state.fault, None);
        let completed = Receipt {
            executing: false,
            ..received("a")
        };
        // each keeps the time at which it was received
        assert_eq!(state.receipts["a"], (10, completed));
        let failed = Receipt {
            executing: false,
            failure: Some(failure),
            ..received("b")
        };
        assert_eq!(state.receipts["b"], (20, failed));
        assert_eq!(state.last_backup.as_deref(), Some("2026-12-01T10:15:00Z"));

        // one that is over, or that never came, ends no more
        for identity in ["a", "c"] {
            let again = ended(identity, None);
            let events = events
                .iter()
                .map(|(record, at, event)| (*record, *at, event));
            let (record, fault) = folded(events.chain([(5, 50, &again)])).fault.unwrap();
            assert_eq!(record, 5);
            assert_eq!(fault, format!("no command `{identity}` is carried out"));
        }
    }

    #[test]
    fn a_work_stands_at_its_state_with_the_step_and_its_visit() {
        let question = Verdict::Question {
            questions: vec![Asked {
                question: "Which color?".into(),
                recommendation: None,
            }],
        };
        let proposal = Verdict::FlowProposal {
            report: "steps/report.md".into(),
        };
        let after = |events: &[Event]| fold(&[&filed(), events].concat()).precondition();
        let approve = [ended(0, PASSED), ended(1, not_passed()), ended(0, PASSED)];
        assert_eq!(after(&[]), "running Build 1");
        assert_eq!(after(&approve[..2]), "running Build 2");
        assert_eq!(after(&[ended(0, question)]), "waiting-answer Build 1");
        assert_eq!(after(&[ended(0, proposal)]), "waiting-proposal Build 1");
        let approve = [&approve[..], &[ended(1, PASSED)]].concat();
        assert_eq!(after(&approve), "waiting-consent Approve 1");
        assert_eq!(
            fold(&reviews_not_passed(3)).precondition(),
            "stopped Review 3"
        );
        assert_eq!(after(&[Event::WorkEnded { work: "w1".into() }]), "ended");
    }

    #[test]
    fn a_removed_standing_answer_never_gives_its_number_again() {
        let added = |id| Event::StandingAnswerAdded {
            id,
            project: None,
            text: "Blue.".into(),
        };
        let events = [added(1), added(2), Event::StandingAnswerRemoved { id: 2 }];
        let next = |events: &[Event]| {
            State::fold(events.iter().map(|event| (1, 0, event))).next_standing_answer_id()
        };
        assert_eq!([next(&[]), next(&events[..2]), next(&events)], [1, 3, 3]);
        let all = [&events[..], &[Event::StandingAnswerRemoved { id: 1 }]].concat();
        assert_eq!(next(&all), 3);
    }

    #[test]
    fn a_remark_sent_to_a_work_is_in_its_history_and_moves_nothing() {
        let remark = |number: u32| Event::RemarkSent {
            work: "w1".into(),
            file: format!("factory/remarks/{number}.md"),
        };
        let mut unfinished = filed();
        unfinished.push(Event::StepUnfinished {
            work: "w1".into(),
            step: 0,
            reason: "the session was lost".into(),
            known: true,
            usage: None,
            stop: None,
            cause: None,
            lost: false,
        });
        let mut retried = reviews_not_passed(3);
        retried.push(retried_to(3, None));
        let mut back = reviews_not_passed(3);
        back.push(Event::WorkSentBack {
            work: "w1".into(),
            to: 0,
            remark: "factory/remarks/1.md".into(),
        });
        for (mut events, reason) in [
            (filed(), StartReason::FirstRun),
            (unfinished, StartReason::FreshStart),
            (retried, StartReason::OwnerCommand),
            (back, StartReason::OwnerCommand),
        ] {
            let before = fold(&events);
            events.push(remark(7));
            events.push(Event::FilesAttached {
                work: "w1".into(),
                to: "factory/remarks/7.md".into(),
                files: vec!["factory/attachments/remarks/7/logo.svg".into()],
            });
            let work = fold(&events);
            assert_eq!(work.start_reason(0), reason);
            assert_eq!(
                (&work.status, &work.visits, work.ready_at),
                (&before.status, &before.visits, before.ready_at)
            );
            assert_eq!(work.history.len(), before.history.len() + 1);
            let files = work.files();
            assert_eq!(files["factory/remarks/7.md"], Origin::Remark);
            assert_eq!(
                files["factory/attachments/remarks/7/logo.svg"],
                Origin::Remark
            );
        }
    }

    #[test]
    fn the_owner_passes_the_step_that_stopped_at_the_round_limit() {
        let mut events = reviews_not_passed(3);
        events.push(Event::StepPassedByOwner { work: "w1".into() });
        let work = fold(&events);
        assert_eq!(work.status, Status::WaitingConsent { step: 2 });
        assert_eq!(commands(&work), [(Command::Pass, "Review", "")]);
        assert!(
            matches!(
                work.last_run_of("Review", None).unwrap().verdict,
                Verdict::NotPassed { .. }
            ),
            "the step keeps the verdict it ended with"
        );
    }

    #[test]
    fn the_owner_ends_a_work_in_any_state() {
        for mut events in [filed(), reviews_not_passed(3)] {
            events.push(Event::WorkEnded { work: "w1".into() });
            let work = fold(&events);
            assert_eq!(work.status, Status::Ended { by_owner: true });
            assert_eq!(commands(&work).last().unwrap().0, Command::End);
        }
    }

    #[test]
    fn an_ended_work_owes_its_cleanup_until_the_cleanup_is_recorded_with_what_it_left() {
        let mut events = filed();
        events.push(Event::WorkEnded { work: "w1".into() });
        let state = folded(events.iter().enumerate().map(|(i, e)| (i as u64, 0, e)));
        let owed: Vec<&str> = state.owed_cleanups().map(|work| work.id.as_str()).collect();
        assert_eq!(owed, ["w1"]);
        let left = vec!["the branch factory/w1 of api stayed: refused".to_string()];
        // the executor was not there, and removes the files of the work later
        for files_stayed in [Some("no executor".to_string()), None] {
            events.push(Event::WorkCleanedUp {
                work: "w1".into(),
                left: left.clone(),
                files_stayed: files_stayed.clone(),
            });
            let state = folded(events.iter().enumerate().map(|(i, e)| (i as u64, 0, e)));
            assert_eq!(state.owed_cleanups().count(), 0);
            let owed = state.owed_files().map(|work| work.id.as_str());
            let expected = files_stayed.as_ref().map(|_| "w1");
            assert_eq!(owed.collect::<Vec<_>>(), Vec::from_iter(expected));
            let left = left.clone();
            let cleanup = Cleanup { left, files_stayed };
            assert_eq!(state.work("w1").unwrap().cleanup, Some(cleanup));
        }
    }

    #[test]
    fn each_stop_takes_only_the_commands_that_make_sense_for_it() {
        use Command::{Back, End, Pass, Retry};
        assert_eq!(StopReason::RoundLimit.takes(), [Retry, Back, Pass, End]);
        assert_eq!(StopReason::NoWayBack.takes(), [Retry, Back, End]);
        assert_eq!(StopReason::Unfinished.takes(), [Retry, Back, End]);
    }

    const HOSTED: &str = "flow build\nrounds 1\nsession Build class=standard\noperation open-pull-request back=Build\noperation wait-for-checks back=Build\n";

    // Build and Open pull request pass, and Wait for checks finds a conflict with `commit` of main
    fn conflict_with(commit: &str) -> Vec<Event> {
        vec![
            ended(0, PASSED),
            ended(1, PASSED),
            Event::StepEnded {
                work: "w1".into(),
                step: 2,
                verdict: not_passed(),
                files: vec!["factory/conflicts/api.md".into()],
                removed: vec!["factory/checks/api.md".into()],
                commits: Vec::new(),
                conflicts: vec![Conflict {
                    repository: "api".into(),
                    base: "main".into(),
                    commit: commit.into(),
                }],
                reviews: Vec::new(),
                pull_requests: Vec::new(),
                usage: None,
            },
        ]
    }

    fn hosted(rounds: &[&str]) -> Vec<Event> {
        let mut events = filed();
        if let Event::WorkFiled { flow, .. } = &mut events[0] {
            *flow = HOSTED.into();
        }
        events.extend(rounds.iter().flat_map(|commit| conflict_with(commit)));
        events
    }

    #[test]
    fn a_pull_request_keeps_the_checks_the_last_wait_read_until_another_commit_is_recorded() {
        let built = |commit: &str| {
            let mut built = ended(0, PASSED);
            if let Event::StepEnded { commits, .. } = &mut built {
                commits[0].commit = commit.into();
            }
            built
        };
        // an operation that ends with the pull request of api as it read it
        let read = |step, verdict, number, green| {
            let mut read = ended(step, verdict);
            if let Event::StepEnded { pull_requests, .. } = &mut read {
                pull_requests.push(RecordedPullRequest {
                    repository: "api".into(),
                    number,
                    url: format!("https://hosting/pull/{number}"),
                    merged: false,
                    green,
                });
            }
            read
        };
        let consent = |step, passed| Event::ConsentGiven {
            work: "w1".into(),
            step,
            passed,
            remark: None,
            struck: Vec::new(),
        };
        let mut events = filed();
        if let Event::WorkFiled { flow, .. } = &mut events[0] {
            *flow = "flow build\nrounds 1\nsession Build class=standard\noperation open-pull-request back=Build\nconsent Look back=Build\noperation wait-for-checks back=Build\nconsent Approve back=Build\n".into();
        }
        for (event, known) in [
            (built("one"), vec![]),
            (read(1, PASSED, 7, None), vec![(7, None)]),
            (consent(2, true), vec![(7, None)]),
            (
                read(3, not_passed(), 7, Some(false)),
                vec![(7, Some(false))],
            ),
            // Build leaves the commit as it was, and Open pull request reads no checks
            (built("one"), vec![(7, Some(false))]),
            (read(1, PASSED, 7, None), vec![(7, Some(false))]),
            // the wait that begins reads them again
            (consent(2, true), vec![(7, None)]),
            (read(3, PASSED, 7, Some(true)), vec![(7, Some(true))]),
            (consent(4, false), vec![(7, Some(true))]),
            (built("two"), vec![(7, None)]),
            // #7 was merged meanwhile, so the new commit got a pull request of its own
            (read(1, PASSED, 8, None), vec![(8, None)]),
        ] {
            events.push(event);
            let pulls = fold(&events).pull_requests;
            let pulls: Vec<_> = pulls.values().map(|p| (p.number, p.green)).collect();
            assert_eq!(pulls, known, "after {:?}", events.last());
        }
    }

    #[test]
    fn a_merged_pull_request_keeps_its_checks_as_the_next_wait_reads_those_of_the_others() {
        // an operation that ends with both pull requests as it read them, that of api merged or not
        let read = |step, verdict, merged, green: [Option<bool>; 2]| {
            let mut read = ended(step, verdict);
            if let Event::StepEnded { pull_requests, .. } = &mut read {
                let pull =
                    |(repository, merged, green): (&str, bool, Option<bool>)| RecordedPullRequest {
                        repository: repository.into(),
                        number: 7,
                        url: format!("https://hosting/{repository}/pull/7"),
                        merged,
                        green,
                    };
                let both = [("api", merged, green[0]), ("web", false, green[1])];
                *pull_requests = both.map(pull).into();
            }
            read
        };
        for several in [true, false] {
            let mut events = hosted(&[]);
            if let Event::WorkFiled { repositories, .. } = &mut events[0] {
                *repositories = vec![repository("api", true), repository("web", several)];
            }
            for (event, known) in [
                (ended(0, PASSED), vec![]),
                (read(1, PASSED, false, [None; 2]), vec![None, None]),
                (
                    read(2, not_passed(), false, [Some(true), Some(false)]),
                    vec![Some(true), Some(false)],
                ),
                (ended(0, PASSED), vec![Some(true), Some(false)]),
                // the wait that begins reads no checks of the merged one
                (read(1, PASSED, true, [None; 2]), vec![Some(true), None]),
                (
                    read(2, PASSED, true, [None, Some(true)]),
                    vec![Some(true), Some(true)],
                ),
            ] {
                events.push(event);
                let pulls = fold(&events).pull_requests;
                let pulls: Vec<_> = pulls.values().map(|pull| pull.green).collect();
                assert_eq!(pulls, known, "after {:?}", events.last());
            }
        }
    }

    #[test]
    fn a_stop_keeps_the_pull_requests_it_carries_and_a_merged_one_stays_merged() {
        let pull = |repository: &str, number, merged, green| RecordedPullRequest {
            repository: repository.into(),
            number,
            url: format!("https://hosting/pull/{number}"),
            merged,
            green,
        };
        let stopped = |pull_requests| Event::StepStopped {
            work: "w1".into(),
            step: 1,
            reason: StopReason::HostingRefused {
                cause: "no right to push".into(),
                open: Vec::new(),
            },
            pull_requests,
            pushed: Vec::new(),
        };
        let api = |merged, green| pull("api", 7, merged, green);
        let mut events = hosted(&[]);
        events.push(ended(0, PASSED));
        for (found, known) in [
            (vec![], vec![]),
            (vec![api(false, None)], vec![api(false, None)]),
            // a stop of the format before carries none and takes none away
            (vec![], vec![api(false, None)]),
            (vec![api(false, Some(true))], vec![api(false, Some(true))]),
            (
                vec![api(true, None), pull("web", 9, false, None)],
                vec![api(true, Some(true)), pull("web", 9, false, None)],
            ),
            (
                vec![api(false, None)],
                vec![api(true, Some(true)), pull("web", 9, false, None)],
            ),
        ] {
            let names: Vec<_> = found.iter().map(|pull| pull.repository.clone()).collect();
            events.push(stopped(found));
            let work = fold(&events);
            assert_eq!(work.pull_requests.into_values().collect::<Vec<_>>(), known);
            let Some(Entry::Stop { found, .. }) = work.history.last() else {
                panic!("the work stopped");
            };
            assert_eq!(*found, names);
            events.push(retried());
        }

        // a later commit got a pull request of its own
        events.push(stopped(vec![pull("api", 8, false, None)]));
        assert!(!fold(&events).pull_requests["api"].merged);
    }

    #[test]
    fn the_pushes_that_a_stop_tells_of_stay_with_the_work() {
        let stopped = |pushed: &[&str]| Event::StepStopped {
            work: "w1".into(),
            step: 1,
            reason: StopReason::HostingRefused {
                cause: "no right to open a pull request".into(),
                open: Vec::new(),
            },
            pull_requests: Vec::new(),
            pushed: pushed.iter().map(|name| name.to_string()).collect(),
        };
        let mut events = hosted(&[]);
        events.push(ended(0, PASSED));
        // a stop of the format before tells of none and takes none away
        for (event, known) in [
            (stopped(&[]), vec![]),
            (retried(), vec![]),
            (stopped(&["api"]), vec!["api"]),
            (retried(), vec!["api"]),
            (stopped(&[]), vec!["api"]),
            (retried(), vec!["api"]),
            (stopped(&["web"]), vec!["api", "web"]),
            (retried(), vec!["api", "web"]),
            (ended(1, PASSED), vec!["api", "web"]),
        ] {
            events.push(event);
            let work = fold(&events);
            assert_eq!(
                work.pushed.iter().collect::<Vec<_>>(),
                known,
                "after {:?}",
                events.last()
            );
        }
    }

    #[test]
    fn a_conflict_with_the_base_sends_the_work_back_and_uses_no_round() {
        let mut red = hosted(&[]);
        red.extend([ended(0, PASSED), ended(1, PASSED)]);
        red.push(Event::StepEnded {
            work: "w1".into(),
            step: 2,
            verdict: not_passed(),
            files: vec!["factory/checks/api.md".into()],
            removed: Vec::new(),
            commits: Vec::new(),
            conflicts: Vec::new(),
            reviews: Vec::new(),
            pull_requests: Vec::new(),
            usage: None,
        });
        assert!(fold(&red).files().contains_key("factory/checks/api.md"));
        red.extend(conflict_with("base-1"));
        let files = fold(&red).files();
        assert!(files.contains_key("factory/conflicts/api.md"));
        assert!(
            !files.contains_key("factory/checks/api.md"),
            "a report the visit did not write again leaves the folder"
        );

        let work = fold(&hosted(&["base-1"]));
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!(work.rounds_used, 0);

        let mut events = hosted(&["base-1"]);
        events.extend([ended(0, PASSED), ended(1, PASSED)]);
        events.push(ended(2, not_passed()));
        events.extend(conflict_with("base-2"));
        let work = fold(&events);
        assert_eq!(
            work.status,
            Status::Ready { step: 0 },
            "a base that moved again is a new conflict, also at the round limit"
        );
        assert_eq!((work.rounds_used, work.flow.rounds), (1, 1));
    }

    #[test]
    fn a_request_for_changes_uses_a_round_only_beside_red_checks() {
        let review = |review| RecordedReview {
            repository: "api".into(),
            review,
        };
        let mut events = hosted(&[]);
        if let Event::WorkFiled { flow, .. } = &mut events[0] {
            *flow = HOSTED.replace("rounds 1", "rounds 2");
        }
        // the last one stands at the round limit
        for (reports, reviews, used) in [
            (vec!["reviews/api.md"], vec![review(5)], 0),
            // as a store of format 1 has it
            (vec!["checks/api.md"], vec![], 1),
            (vec!["reviews/api.md"], vec![review(6)], 1),
            (vec!["checks/web.md", "reviews/api.md"], vec![review(7)], 2),
            (vec!["reviews/api.md"], vec![review(8)], 2),
        ] {
            let mut back = ended(2, not_passed());
            if let Event::StepEnded {
                files, reviews: of, ..
            } = &mut back
            {
                *files = reports.iter().map(|r| format!("factory/{r}")).collect();
                *of = reviews;
            }
            events.extend([ended(0, PASSED), ended(1, PASSED), back]);
            let work = fold(&events);
            assert_eq!(work.status, Status::Ready { step: 0 }, "{reports:?}");
            assert_eq!(
                (work.rounds_used, work.red_checks),
                (used, used),
                "{reports:?}"
            );
        }
    }

    #[test]
    fn a_conflict_that_returns_against_the_same_commit_of_the_base_stops_the_work() {
        let mut events = hosted(&["base-1", "base-1"]);
        let work = fold(&events);
        let returned = StopReason::ConflictReturned {
            repository: "api".into(),
            base: "main".into(),
        };
        assert_eq!(work.status, stopped(2, returned.clone()));
        assert_eq!(work.rounds_used, 0);
        assert_eq!(
            returned.takes(),
            [Command::Retry, Command::Back, Command::End]
        );

        events.push(retried());
        let work = fold(&events);
        assert_eq!(work.status, Status::Ready { step: 2 });
        assert_eq!(work.visit(2), 3, "the retry runs Wait for checks again");
    }

    #[test]
    fn a_conflict_beside_red_checks_uses_a_round_and_stops_the_work_when_it_returns() {
        let beside_red = |commit| {
            let mut events = conflict_with(commit);
            if let Some(Event::StepEnded { files, .. }) = events.last_mut() {
                files.insert(0, "factory/checks/web.md".into());
            }
            events
        };
        let mut events = hosted(&[]);
        events.extend(beside_red("base-1"));
        let work = fold(&events);
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!((work.rounds_used, work.red_checks), (1, 1));
        let run = |work: &Work| work.last_run_of("wait-for-checks", None).unwrap().clone();
        assert!(run(&work).uses_round());

        // the session fixed the checks and left the conflict, or it did neither
        for (again, red_checks) in [(conflict_with("base-1"), 1), (beside_red("base-1"), 2)] {
            let work = fold(&[&events[..], &again].concat());
            let returned = StopReason::ConflictReturned {
                repository: "api".into(),
                base: "main".into(),
            };
            assert_eq!(work.status, stopped(2, returned));
            assert_eq!((work.rounds_used, work.red_checks), (1, red_checks));
            assert!(
                !run(&work).uses_round(),
                "the stop takes the place of the round"
            );
        }

        // a base that moved again is a new conflict, so the red checks beside it meet the round limit
        events.extend(beside_red("base-2"));
        let work = fold(&events);
        assert_eq!(work.status, stopped(2, StopReason::RoundLimit));
        assert!(run(&work).uses_round(), "once the owner retries it");
    }

    #[test]
    fn a_cause_outside_the_change_stops_the_work_and_uses_no_round() {
        use Command::{Back, End, Pass, Retry};
        let closed = StopReason::PullRequestClosed {
            repository: "api".into(),
        };
        let refused = StopReason::HostingRefused {
            cause: "no right to push".into(),
            open: Vec::new(),
        };
        let no_result = StopReason::ChecksWithoutResult {
            cause: "the checks did not end within 3600 s".into(),
        };
        let incomplete = StopReason::MergeIncomplete {
            repository: "api".into(),
            cause: "no right to merge".into(),
        };
        let foreign = StopReason::ForeignCommits {
            repository: "api".into(),
            branch: "factory/main/w1".into(),
        };
        assert_eq!(incomplete.takes(), [Retry, End]);
        assert_eq!(incomplete.id(), "merge-incomplete");
        assert_eq!(foreign.takes(), [Retry, End]);
        assert_eq!(foreign.id(), "foreign-commits");
        assert_eq!(closed.takes(), [Retry, Back, End]);
        assert_eq!(refused.takes(), [Retry, End]);
        assert_eq!(no_result.takes(), [Retry, Back, Pass, End]);
        assert_eq!(
            [closed.id(), refused.id(), no_result.id()],
            [
                "pull-request-closed",
                "hosting-refused",
                "checks-without-result"
            ]
        );

        let mut events = hosted(&[]);
        events.extend([ended(0, PASSED), ended(1, PASSED)]);
        events.push(Event::StepStopped {
            work: "w1".into(),
            step: 2,
            reason: no_result.clone(),
            pull_requests: Vec::new(),
            pushed: Vec::new(),
        });
        let work = fold(&events);
        assert_eq!(work.status, stopped(2, no_result.clone()));
        assert_eq!(work.rounds_used, 0);
        assert_eq!(
            work.history.last(),
            Some(&Entry::Stop {
                step: "wait-for-checks".into(),
                reason: no_result,
                found: Vec::new(),
                waited: false,
            })
        );

        events.push(Event::StepPassedByOwner { work: "w1".into() });
        assert_eq!(
            fold(&events).status,
            Status::Ended { by_owner: false },
            "the owner goes on with no result of the checks"
        );
    }

    #[test]
    fn a_session_step_with_no_back_step_that_does_not_pass_stops_the_work() {
        let mut events = filed();
        events.push(ended(0, not_passed()));
        let work = fold(&events);
        assert_eq!(work.status, stopped(0, StopReason::NoWayBack));
        assert_eq!(work.rounds_used, 0);
    }

    fn started(step: usize, reason: StartReason) -> Event {
        Event::SessionStarted {
            work: "w1".into(),
            step,
            reason,
            starts: Vec::new(),
            merged: Vec::new(),
            heads: Vec::new(),
        }
    }

    #[test]
    fn the_start_commits_come_with_the_first_session_and_never_move() {
        let start = |commit: &str| Event::SessionStarted {
            work: "w1".into(),
            step: 0,
            reason: StartReason::FirstRun,
            starts: vec![RecordedCommit {
                repository: "api".into(),
                commit: commit.into(),
            }],
            merged: Vec::new(),
            heads: Vec::new(),
        };
        let mut events = filed();
        if let Event::WorkFiled { toolchains, .. } = &mut events[0] {
            *toolchains = vec!["node@22.23.5".into()];
        }
        events.extend([start("base"), unfinished(0, true), start("moved")]);
        let work = fold(&events);
        assert_eq!(work.starts["api"], "base");
        assert_eq!(work.toolchains, ["node@22.23.5"]);
        assert!(work.commits.is_empty(), "a start commit is no handover");
    }

    #[test]
    fn a_merged_pull_request_closes_its_repository_for_a_work_that_writes_to_several() {
        let commit = |repository: &str, commit: &str| RecordedCommit {
            repository: repository.into(),
            commit: commit.into(),
        };
        let pull = |repository: &str, merged| RecordedPullRequest {
            repository: repository.into(),
            number: 7,
            url: format!("https://hosting/{repository}/pull/7"),
            merged,
            green: None,
        };
        let session = |starts, merged, heads| Event::SessionStarted {
            work: "w1".into(),
            step: 0,
            reason: StartReason::FirstRun,
            starts,
            merged,
            heads,
        };
        let filed_with = |web: bool| {
            let mut events = filed();
            if let Event::WorkFiled { repositories, .. } = &mut events[0] {
                *repositories = vec![repository("api", true), repository("web", web)];
            }
            let starts = vec![commit("api", "base"), commit("web", "base")];
            events.extend([session(starts, vec![], vec![]), ended(0, PASSED)]);
            events
        };
        let stopped = |pull_requests| Event::StepStopped {
            work: "w1".into(),
            step: 1,
            reason: StopReason::NoWayBack,
            pull_requests,
            pushed: Vec::new(),
        };
        let closed = |events: &[Event]| {
            let work = fold(events);
            assert_eq!(work.starts["api"], "base");
            assert_eq!(work.starts["web"], "base");
            assert_eq!(work.commits["api"], "build");
            work.closed.into_iter().collect::<Vec<_>>()
        };
        let [api, web] = ["api", "web"].map(|name| move || name.to_string());

        let mut events = filed_with(true);
        events.push(stopped(vec![pull("api", false), pull("web", false)]));
        assert_eq!(closed(&events), []);
        events.push(stopped(vec![pull("web", true)]));
        assert_eq!(closed(&events), [(web(), None)]);
        // the head is read once, before the first session after the merge
        let both = vec![pull("api", true)];
        let heads = vec![commit("api", "one"), commit("web", "two")];
        events.push(session(vec![], both, heads));
        let known = [(api(), Some("one".into())), (web(), Some("two".into()))];
        assert_eq!(closed(&events), known);
        events.push(session(vec![], vec![], vec![commit("web", "three")]));
        events.push(stopped(vec![pull("web", true)]));
        assert_eq!(closed(&events), known);

        // a work that writes to one goes on there with another pull request, until an operation finds this one merged
        // once the work writes to a second one
        let mut events = filed_with(false);
        events.push(stopped(vec![pull("api", true)]));
        assert_eq!(closed(&events), []);
        events.push(given("web", true, 1));
        assert_eq!(closed(&events), []);
        events.push(stopped(vec![pull("api", true)]));
        assert_eq!(closed(&events), [(api(), None)]);
    }

    #[test]
    fn a_stop_of_the_machine_takes_retry_and_end() {
        use Command::{End, Retry};
        let stops = [
            StopReason::NoCommitIdentity,
            StopReason::ToolchainInstallFailed {
                toolchain: "node@22.23.5".into(),
                cause: "no such version".into(),
            },
            StopReason::HostToolMissing {
                tool: "python3".into(),
            },
        ];
        assert_eq!(
            stops.iter().map(StopReason::id).collect::<Vec<_>>(),
            [
                "no-commit-identity",
                "toolchain-install-failed",
                "host-tool-missing"
            ]
        );
        assert!(stops.iter().all(|stop| stop.takes() == [Retry, End]));
    }

    fn unfinished(step: usize, known: bool) -> Event {
        Event::StepUnfinished {
            work: "w1".into(),
            step,
            reason: "no result file".into(),
            known,
            usage: None,
            stop: None,
            cause: None,
            lost: false,
        }
    }

    #[test]
    fn a_visit_starts_fresh_twice_from_its_recorded_starts_and_then_stops() {
        let mut events = filed();
        events.push(started(0, StartReason::FirstRun));
        assert!(fold(&events).session.is_some());
        for fresh in 0..FRESH_STARTS {
            events.push(unfinished(0, true));
            let work = fold(&events);
            assert_eq!(work.status, Status::Ready { step: 0 });
            assert!(work.session.is_none());
            assert_eq!(work.fresh_starts, fresh);
            assert_eq!(work.start_reason(0), StartReason::FreshStart);
            events.push(started(0, StartReason::FreshStart));
        }
        events.push(unfinished(0, true));
        let work = fold(&events);
        assert_eq!(work.status, stopped(0, StopReason::Unfinished));
        assert_eq!(work.rounds_used, 0);
        assert_eq!(work.visit(0), 1, "fresh starts belong to the visit");
        assert_eq!(work.sessions, [10, 30, 50], "each start by its time");

        events.push(retried());
        let work = fold(&events);
        assert_eq!(work.fresh_starts, 0, "a new visit has its own fresh starts");
        assert_eq!(work.start_reason(0), StartReason::OwnerCommand);
    }

    #[test]
    fn a_session_lost_with_the_engine_counts_none_of_the_time_until_the_engine_is_back() {
        let seconds = |lost: bool| {
            let mut events = filed();
            events.push(started(0, StartReason::FirstRun));
            let mut end = unfinished(0, true);
            if let Event::StepUnfinished {
                lost: by_restart, ..
            } = &mut end
            {
                *by_restart = lost;
            }
            events.push(end);
            let work = fold(&events);
            assert_eq!(work.status, Status::Ready { step: 0 });
            work.sessions().map(|session| session.seconds).sum::<u64>()
        };
        assert_eq!(seconds(false), 10, "an end the engine heard of is the end");
        assert_eq!(seconds(true), 0);
    }

    #[test]
    fn a_question_the_adapter_cannot_read_stops_the_work_with_its_own_stop() {
        let mut events = filed();
        events.push(started(0, StartReason::FirstRun));
        let mut event = unfinished(0, false);
        if let Event::StepUnfinished { stop, .. } = &mut event {
            *stop = Some(StopReason::UnreadableQuestion);
        }
        events.push(event);
        let work = fold(&events);
        assert_eq!(work.status, stopped(0, StopReason::UnreadableQuestion));
        assert_eq!(work.fresh_starts, 0);
        assert_eq!(
            StopReason::UnreadableQuestion.takes(),
            [Command::Retry, Command::Back, Command::End]
        );
    }

    fn filed_as(work: &str) -> Event {
        let mut event = filed().remove(0);
        if let Event::WorkFiled { work: id, .. } = &mut event {
            *id = work.into();
        }
        event
    }

    fn restored(last_work: u64) -> Event {
        Event::Restored {
            at: 5,
            file: "/backups/factory.tar".into(),
            last_work,
        }
    }

    #[test]
    fn a_step_that_a_restored_backup_holds_in_progress_is_a_stop_that_takes_retry_and_end() {
        let stop = StopReason::Restored;
        assert_eq!(stop.id(), "restored");
        assert_eq!(stop.takes(), [Command::Retry, Command::End]);

        let mut session = filed();
        session.extend([started(0, StartReason::FirstRun), restored(0)]);
        let mut event = unfinished(0, true);
        if let Event::StepUnfinished { stop, .. } = &mut event {
            *stop = Some(StopReason::Restored);
        }
        session.push(event);
        // an operation has no session
        let mut operation = filed_with(HOSTED, None);
        operation.extend([
            ended(0, PASSED),
            restored(0),
            Event::StepStopped {
                work: "w1".into(),
                step: 1,
                reason: StopReason::Restored,
                pull_requests: Vec::new(),
                pushed: Vec::new(),
            },
        ]);
        for (step, mut events) in [(0, session), (1, operation)] {
            let work = fold(&events);
            assert_eq!(work.status, stopped(step, StopReason::Restored));
            assert!(work.session.is_none());
            events.push(retried());
            let work = fold(&events);
            assert_eq!(work.status, Status::Ready { step });
            assert_eq!(work.visit(step), 2, "the step runs again as a new visit");
            assert_eq!(work.start_reason(step), StartReason::OwnerCommand);
        }
    }

    #[test]
    fn a_work_had_ended_in_the_backup_where_its_end_stands_before_the_last_restore() {
        let ended = |work: &str| Event::WorkEnded { work: work.into() };
        let mut events = vec![filed_as("w1"), filed_as("w2"), ended("w1")];
        for (event, before) in [
            (restored(0), [true, false]),
            (ended("w2"), [true, false]),
            (restored(0), [true, true]),
        ] {
            events.push(event);
            let state = folded(events.iter().enumerate().map(|(i, e)| (i as u64, 0, e)));
            let found = ["w1", "w2"].map(|id| state.ended_before_restore(state.work(id).unwrap()));
            assert_eq!(found, before, "after {:?}", events.last());
        }
    }

    #[test]
    fn a_restore_leaves_a_time_that_the_store_does_not_know_until_the_next_backup() {
        let backed_up = Event::BackupMade {
            at: "2026-12-01T10:15:00Z".into(),
        };
        let mut events = vec![(3, filed_as("w1"))];
        for (at, event, gap) in [
            (4, backed_up.clone(), None),
            // the backup ends with the record of 4, and `restored` says 5
            (9, restored(0), Some((4, 5))),
            (10, filed_as("w2"), Some((4, 5))),
            (11, backed_up, None),
            (12, restored(0), Some((11, 5))),
        ] {
            events.push((at, event));
            let records = events.iter().zip(1..);
            let state = folded(records.map(|((at, event), record)| (record, *at, event)));
            assert_eq!(state.gap, gap, "after {:?}", events.last());
        }
    }

    #[test]
    fn a_new_work_gets_the_number_above_the_highest_there_is_or_was_before_a_restore() {
        let mut events: Vec<Event> = Vec::new();
        for (event, next) in [
            (filed_as("w1"), "w2"),
            (filed_as("w2"), "w3"),
            (restored(7), "w8"),
            (filed_as("w8"), "w9"),
            // a later restore that knows no higher one
            (restored(3), "w9"),
        ] {
            events.push(event);
            let state = folded(events.iter().map(|event| (0, 0, event)));
            assert_eq!(state.next_work_id(), next, "after {:?}", events.last());
        }
    }

    // a work of the flow that recorded this checking harness at its filing
    fn filed_with(text: &str, checking: Option<&str>) -> Vec<Event> {
        let mut events = filed();
        if let Event::WorkFiled {
            flow,
            checking_harness,
            ..
        } = &mut events[0]
        {
            *flow = text.into();
            *checking_harness = checking.map(str::to_string);
        }
        events
    }

    #[test]
    fn a_checking_step_runs_on_the_checking_harness_of_the_work_and_every_other_session_on_its_own()
    {
        let flow = "flow build\nrounds 2\nsession Build class=standard\nsession Review class=strong back=Build\noperation open-pull-request back=Build\nconsent Approve back=Build\nsession Publish class=fast\n";
        for (checking, reviews) in [(Some("checking"), "checking"), (None, "harness")] {
            let work = fold(&filed_with(flow, checking));
            let steps = 0..work.flow.steps.len();
            let harnesses: Vec<_> = steps.map(|step| work.harness_at(step)).collect();
            assert_eq!(
                harnesses,
                [Some("harness"), Some(reviews), None, None, Some("harness")]
            );
        }
    }

    #[test]
    fn a_session_is_recorded_under_the_harness_its_step_runs_on_whatever_it_starts_for() {
        use StartReason::{AfterAnswer, FirstRun, FreshStart, Round};
        let asked = Verdict::Question {
            questions: Vec::new(),
        };
        let mut events = filed_with(FLOW, Some("checking"));
        events.extend([
            started(0, FirstRun),
            ended(0, PASSED),
            started(1, FirstRun),
            unfinished(1, true),
            started(1, FreshStart),
            ended(1, asked),
            Event::QuestionAnswered {
                work: "w1".into(),
                file: "factory/answers/1.md".into(),
            },
            started(1, AfterAnswer),
            ended(1, not_passed()),
            started(0, Round),
            ended(0, PASSED),
            started(1, Round),
            ended(1, PASSED),
        ]);
        let work = fold(&events);
        let sessions = work.sessions();
        let recorded: Vec<_> = sessions.map(|s| (s.harness.as_str(), s.reason)).collect();
        assert_eq!(
            recorded,
            [
                ("harness", FirstRun),
                ("checking", FirstRun),
                ("checking", FreshStart),
                ("checking", AfterAnswer),
                ("harness", Round),
                ("checking", Round),
            ]
        );
    }

    fn harness_changed(harness: &str) -> Event {
        Event::HarnessChanged {
            work: "w1".into(),
            harness: harness.into(),
        }
    }

    #[test]
    fn a_change_of_the_harness_puts_every_step_on_the_named_one_and_moves_nothing() {
        use StartReason::{AfterAnswer, AfterLimit, FirstRun, FreshStart, OwnerCommand, Round};
        let work = || "w1".to_string();
        let asked = || Verdict::Question {
            questions: Vec::new(),
        };
        let answered = Event::QuestionAnswered {
            work: work(),
            file: "factory/answers/1.md".into(),
        };
        let sent_back = Event::WorkSentBack {
            work: work(),
            to: 0,
            remark: "factory/remarks/1.md".into(),
        };
        // what the work went through before the change, and why its Build starts next, also where the owner is asked first
        for (went, reason) in [
            (vec![], FirstRun),
            (vec![ended(0, asked())], FirstRun),
            (vec![ended(0, PASSED), ended(1, PASSED)], FirstRun),
            (vec![unfinished(0, true)], FreshStart),
            (vec![limited(None)], AfterLimit),
            // a fresh start that met no working login: the next one takes its place and is not counted again
            (
                vec![started(0, FreshStart), caused(Cause::Login)],
                FreshStart,
            ),
            (vec![ended(0, asked()), answered], AfterAnswer),
            (vec![ended(0, PASSED), ended(1, not_passed())], Round),
            (vec![ended(0, not_passed()), retried()], OwnerCommand),
            (vec![ended(0, not_passed()), sent_back], OwnerCommand),
        ] {
            let mut events = filed_with(FLOW, Some("checking"));
            events.extend(went);
            let before = fold(&events);
            events.push(harness_changed("kilo"));
            let last = events.len() as u64 - 1;
            let mut expected = Work {
                harness: "kilo".into(),
                checking_harness: None,
                last_at: 10 * last,
                last_record: last,
                ..before.clone()
            };
            expected.history.push(Entry::Command {
                command: Command::Harness,
                step: before.name(before.status.step().unwrap()),
                description: "to kilo".into(),
            });
            let work = fold(&events);
            assert_eq!(work, expected, "only the harnesses change");
            assert_eq!(work.moves(), before.moves());
            assert_eq!(work.start_reason(0), reason);

            let after_a_start = |mut events: Vec<Event>| {
                events.push(started(0, reason));
                fold(&events).fresh_starts
            };
            let mut unchanged = events.clone();
            unchanged.pop();
            assert_eq!(after_a_start(events), after_a_start(unchanged));
        }
        assert_eq!(Command::Harness.id(), "harness");
    }

    fn repository(name: &str, writable: bool) -> WorkRepository {
        WorkRepository {
            name: name.into(),
            writable,
            address: format!("github:owner/{name}"),
            base: "main".into(),
        }
    }

    fn given(name: &str, writable: bool, place: usize) -> Event {
        Event::RepositoryGiven {
            work: "w1".into(),
            repository: repository(name, writable),
            place,
        }
    }

    #[test]
    fn a_work_that_waits_for_the_owner_is_given_a_repository_and_moves_nowhere() {
        use StartReason::{AfterAnswer, FirstRun, OwnerCommand, Round};
        let held = || vec![repository("api", true), repository("web", false)];
        let filed = || {
            let mut events = filed();
            if let Event::WorkFiled { repositories, .. } = &mut events[0] {
                *repositories = held();
            }
            events.push(Event::SessionStarted {
                work: "w1".into(),
                step: 0,
                reason: FirstRun,
                starts: ["api", "web"]
                    .map(|name| RecordedCommit {
                        repository: name.into(),
                        commit: format!("base of {name}"),
                    })
                    .into(),
                merged: Vec::new(),
                heads: Vec::new(),
            });
            events
        };
        let asked = || Verdict::Question {
            questions: Vec::new(),
        };
        let answered = || Event::QuestionAnswered {
            work: "w1".into(),
            file: "factory/answers/1.md".into(),
        };
        let proposed = Verdict::FlowProposal {
            report: "steps/proposal.md".into(),
        };
        let refused = Event::ConsentGiven {
            work: "w1".into(),
            step: 2,
            passed: false,
            remark: None,
            struck: Vec::new(),
        };
        // what the work waits at, what the owner does then, and why its Build starts next
        for (waits, goes_on, reason) in [
            (vec![ended(0, asked())], answered(), AfterAnswer),
            (vec![ended(0, proposed)], answered(), AfterAnswer),
            (vec![ended(0, PASSED), ended(1, PASSED)], refused, Round),
            (vec![ended(0, not_passed())], retried(), OwnerCommand),
        ] {
            let mut events = filed();
            events.extend(waits);
            let before = fold(&events);
            for (name, writable, place, description, repositories) in [
                (
                    "tools",
                    false,
                    1,
                    "tools (read-only)",
                    vec![
                        repository("api", true),
                        repository("tools", false),
                        repository("web", false),
                    ],
                ),
                (
                    "web",
                    true,
                    1,
                    "web (write)",
                    vec![repository("api", true), repository("web", true)],
                ),
            ] {
                let mut events = events.clone();
                events.push(given(name, writable, place));
                let last = events.len() as u64 - 1;
                let mut expected = Work {
                    repositories,
                    last_at: 10 * last,
                    last_record: last,
                    ..before.clone()
                };
                expected.history.push(Entry::Command {
                    command: Command::Repository,
                    step: before.name(before.status.step().unwrap()),
                    description: description.into(),
                });
                let work = fold(&events);
                assert_eq!(work, expected, "a start commit stays too");
                assert_eq!(work.moves(), before.moves());

                events.push(goes_on.clone());
                let work = fold(&events);
                assert_eq!(work.start_reason(0), reason);
                events.remove(last as usize);
                let unchanged = fold(&events);
                assert_eq!(work.moves(), unchanged.moves());
                assert_eq!(
                    (work.status, work.visits),
                    (unchanged.status, unchanged.visits)
                );
            }
        }
        assert_eq!(Command::Repository.id(), "repository");

        // a work that walks, and one that has ended
        for more in [None, Some(Event::WorkEnded { work: "w1".into() })] {
            let mut events = filed();
            events.extend(more);
            events.push(given("tools", true, 2));
            let state = folded(events.iter().map(|event| (1, 0, event)));
            assert!(state.fault.is_some());
            assert_eq!(state.works[0].repositories, held());
        }
    }

    #[test]
    fn after_a_change_of_the_harness_every_session_is_recorded_under_the_named_one() {
        use StartReason::{FirstRun, FreshStart, Round};
        let mut events = filed_with(FLOW, Some("checking"));
        events.extend([
            started(0, FirstRun),
            ended(0, PASSED),
            started(1, FirstRun),
            unfinished(1, true),
            harness_changed("kilo"),
            started(1, FreshStart),
            ended(1, not_passed()),
            started(0, Round),
            ended(0, PASSED),
        ]);
        let work = fold(&events);
        let recorded: Vec<&str> = work.sessions().map(|s| s.harness.as_str()).collect();
        assert_eq!(recorded, ["harness", "checking", "kilo", "kilo"]);
    }

    #[test]
    fn an_added_harness_is_kept_by_its_name_and_a_second_replaces_it() {
        let added = |text: &str| Event::HarnessAdded {
            harness: "kilo".into(),
            text: text.into(),
        };
        let state = State::fold(
            [added("first"), added("second")]
                .iter()
                .enumerate()
                .map(|(record, event)| (record as u64, 0, event)),
        );
        assert_eq!(state.harnesses["kilo"], "second");
    }

    #[test]
    fn the_last_session_limit_the_owner_set_for_a_harness_holds_until_it_is_withdrawn() {
        let set = |harness: &str, limit| Event::HarnessLimitSet {
            harness: harness.into(),
            limit,
        };
        let limits = |events: &[Event]| {
            let records = events.iter().enumerate();
            State::fold(records.map(|(record, event)| (record as u64, 0, event))).session_limits
        };
        let mut events = vec![
            set("kilo", Some(1)),
            set("codex", Some(5)),
            set("kilo", Some(2)),
            Event::HarnessAdded {
                harness: "kilo".into(),
                text: "again".into(),
            },
        ];
        let (codex, kilo) = (("codex".to_string(), 5), ("kilo".to_string(), 2));
        assert_eq!(limits(&events), BTreeMap::from([codex.clone(), kilo]));
        events.push(set("kilo", None));
        assert_eq!(limits(&events), BTreeMap::from([codex]));
    }

    #[test]
    fn the_last_entry_the_owner_set_for_a_class_of_a_harness_holds_until_it_is_withdrawn() {
        let entry = |model: &str, effort: Option<&str>| ClassEntry {
            model: model.into(),
            effort: effort.map(str::to_string),
        };
        let set = |harness: &str, class: &str, entry| Event::HarnessClassSet {
            harness: harness.into(),
            class: class.into(),
            entry,
        };
        let entries = |events: &[Event]| {
            let records = events.iter().enumerate();
            State::fold(records.map(|(record, event)| (record as u64, 0, event))).class_entries
        };
        let of = |harness: &str, class: &str| (harness.to_string(), class.to_string());
        let mut events = vec![
            set("kilo", "fast", Some(entry("k/first", Some("high")))),
            set("codex", "fast", Some(entry("c/fast", Some("low")))),
            set("kilo", "strong", Some(entry("k/strong", None))),
            set("kilo", "fast", Some(entry("k/second", None))),
            Event::HarnessAdded {
                harness: "kilo".into(),
                text: "again".into(),
            },
        ];
        let mut held = BTreeMap::from([
            (of("codex", "fast"), entry("c/fast", Some("low"))),
            (of("kilo", "strong"), entry("k/strong", None)),
            // the effort of the entry before it goes with that entry
            (of("kilo", "fast"), entry("k/second", None)),
        ]);
        assert_eq!(entries(&events), held);
        events.push(set("kilo", "fast", None));
        held.remove(&of("kilo", "fast"));
        assert_eq!(entries(&events), held);
    }

    #[test]
    fn a_work_is_ready_at_its_step_from_the_event_that_set_it_there() {
        let mut events = filed();
        events.push(ended(0, PASSED));
        events.push(started(1, StartReason::FirstRun));
        events.push(unfinished(1, true));
        let work = fold(&events);
        assert_eq!(
            (work.status.clone(), work.ready_at),
            (Status::Ready { step: 1 }, 10)
        );
        events.push(Event::StepStopped {
            work: "w1".into(),
            step: 1,
            reason: StopReason::ChecksWithoutResult {
                cause: "none listed".into(),
            },
            pull_requests: Vec::new(),
            pushed: Vec::new(),
        });
        events.push(retried());
        let work = fold(&events);
        assert_eq!(
            (work.status, work.ready_at),
            (Status::Ready { step: 1 }, 50)
        );
    }

    #[test]
    fn a_work_keeps_the_record_that_set_it_at_its_step() {
        let work = || "w1".to_string();
        let file = || "factory/said.md".to_string();
        let question = Verdict::Question {
            questions: Vec::new(),
        };
        // the events of a work in turn, and whether each sets it at its step
        let walk = [
            (filed().remove(0), true),
            (
                Event::RemarkSent {
                    work: work(),
                    file: file(),
                },
                false,
            ),
            (started(0, StartReason::FirstRun), false),
            (unfinished(0, true), false),
            (started(0, StartReason::FreshStart), false),
            (ended(0, question), false),
            (
                Event::QuestionAnswered {
                    work: work(),
                    file: file(),
                },
                true,
            ),
            (ended(0, PASSED), true),
            (ended(1, not_passed()), true),
            (
                Event::StepStopped {
                    work: work(),
                    step: 0,
                    reason: StopReason::NoCommitIdentity,
                    pull_requests: Vec::new(),
                    pushed: Vec::new(),
                },
                false,
            ),
            (retried(), true),
            (ended(0, not_passed()), false),
            (
                Event::WorkSentBack {
                    work: work(),
                    to: 0,
                    remark: file(),
                },
                true,
            ),
            (ended(0, PASSED), true),
            (ended(1, PASSED), true),
            (
                Event::ConsentGiven {
                    work: work(),
                    step: 2,
                    passed: false,
                    remark: None,
                    struck: Vec::new(),
                },
                true,
            ),
        ];
        let flow = "build".to_string();
        let mut events = vec![Event::DefaultFlowSet { flow }];
        let mut set = 0;
        for (event, sets) in walk {
            if sets {
                set = events.len() as u64;
            }
            events.push(event);
            let work = fold(&events);
            assert_eq!(
                (work.ready_record, work.ready_at),
                (set, 10 * set),
                "after {:?}",
                events.last()
            );
        }
    }

    #[test]
    fn a_session_ended_with_no_known_reason_stops_the_work_at_once() {
        let unknown = StopReason::UnknownEnd;
        assert_eq!(unknown.id(), "unknown-end");
        assert_eq!(
            unknown.takes(),
            [Command::Retry, Command::Back, Command::End]
        );

        let mut events = filed();
        events.push(started(0, StartReason::FirstRun));
        events.push(unfinished(0, false));
        let work = fold(&events);
        assert_eq!(work.status, stopped(0, unknown.clone()));
        assert_eq!(work.fresh_starts, 0, "no fresh start was tried");

        events.push(retried());
        let work = fold(&events);
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!(work.visit(0), 2, "the retry begins a new visit");
        assert_eq!(work.start_reason(0), StartReason::OwnerCommand);

        let mut spent = filed();
        spent.push(started(0, StartReason::FirstRun));
        for _ in 0..FRESH_STARTS {
            spent.extend([unfinished(0, true), started(0, StartReason::FreshStart)]);
        }
        spent.push(unfinished(0, false));
        assert_eq!(
            fold(&spent).status,
            stopped(0, unknown),
            "the reason of the last end counts, not the fresh starts before it"
        );
    }

    // the end of a session of Build that its harness ended for this cause
    fn caused(by: Cause) -> Event {
        let mut event = unfinished(0, true);
        if let Event::StepUnfinished { cause, .. } = &mut event {
            *cause = Some(by);
        }
        event
    }

    // that of one the limit of its harness cut, with the reset the harness named with it
    fn limited(resets_at: Option<u64>) -> Event {
        caused(Cause::Limit { resets_at })
    }

    #[test]
    fn a_session_cut_by_a_limit_starts_again_with_no_fresh_start_and_no_round() {
        let mut events = filed();
        events.push(started(0, StartReason::FirstRun));
        // one more than a visit has fresh starts
        for _ in 0..=FRESH_STARTS {
            events.push(limited(None));
            let work = fold(&events);
            assert_eq!(work.status, Status::Ready { step: 0 });
            assert_eq!(work.start_reason(0), StartReason::AfterLimit);
            events.push(started(0, StartReason::AfterLimit));
            let work = fold(&events);
            assert_eq!((work.fresh_starts, work.rounds_used), (0, 0));
            assert_eq!(work.visit(0), 1);
            assert_eq!(
                work.unfinished_step(),
                Some(("Build", 1)),
                "the session goes on in the files of the one that was cut"
            );
        }

        // the session after a limit takes the place of the fresh start the limit cut
        for fresh in 1..=FRESH_STARTS {
            events.push(unfinished(0, true));
            assert_eq!(fold(&events).start_reason(0), StartReason::FreshStart);
            events.extend([started(0, StartReason::FreshStart), limited(None)]);
            let work = fold(&events);
            assert_eq!(work.status, Status::Ready { step: 0 });
            assert_eq!(work.start_reason(0), StartReason::AfterLimit);
            events.push(started(0, StartReason::AfterLimit));
            assert_eq!(fold(&events).fresh_starts, fresh);
        }
        events.push(unfinished(0, true));
        assert_eq!(
            fold(&events).status,
            stopped(0, StopReason::Unfinished),
            "a visit has its two fresh starts and no third"
        );
    }

    // the same event of w2
    fn of_w2(mut event: Event) -> Event {
        if let Event::WorkFiled { work, .. }
        | Event::SessionStarted { work, .. }
        | Event::StepEnded { work, .. }
        | Event::StepUnfinished { work, .. } = &mut event
        {
            *work = "w2".into();
        }
        event
    }

    // The state once sessions of w1 were cut, each at its time with the reset read with the sign, and the share used and
    // the reset of each window of its report. Beside w1 stands w2, which only waits.
    type Cut<'a> = (u64, Option<u64>, &'a [(u32, u64)]);
    fn cut(cuts: &[Cut]) -> State {
        let mut records = vec![(0, filed().remove(0)), (0, of_w2(filed().remove(0)))];
        for (at, resets_at, windows) in cuts {
            let window = |(used_percent, resets_at): &(u32, u64)| LimitWindow {
                window: "five_hour".into(),
                used_percent: *used_percent,
                resets_at: *resets_at,
            };
            let mut event = limited(*resets_at);
            if let Event::StepUnfinished { usage, .. } = &mut event {
                *usage = Some(Usage {
                    limits: windows.iter().map(window).collect(),
                    ..Usage::default()
                });
            }
            records.push((*at, event));
        }
        folded(
            records
                .iter()
                .enumerate()
                .map(|(record, (at, event))| (record as u64, *at, event)),
        )
    }

    #[test]
    fn a_harness_that_cut_a_session_is_limited_until_its_reset() {
        for (resets_at, windows, known) in [
            // the time read with the sign holds before those of the windows
            (Some(5000), &[(100, 7000)][..], Some(5000)),
            // of the windows that are spent the one that resets last holds the harness
            (None, &[(100, 5000), (103, 7000), (99, 9000)], Some(7000)),
            // a reset of 0 and one that has passed are unknown
            (Some(0), &[(100, 0), (100, 1000)], None),
            (Some(999), &[(100, 5000)], Some(5000)),
            // so is one more than seven days ahead, which no window has: a session may write any number there
            (Some(605_800), &[(100, 5000)], Some(605_800)),
            (Some(605_801), &[(100, 5000)], Some(5000)),
            (Some(u64::MAX), &[(100, u64::MAX)], None),
            // and such a window does not hide the reset of another
            (None, &[(100, 5000), (100, u64::MAX)], Some(5000)),
            (None, &[], None),
        ] {
            let state = cut(&[(1000, resets_at, windows)]);
            // the harness names its reset to the second; with none it is tried again after 900 s
            let last = known.unwrap_or(1900);
            for now in [1000, last] {
                let limit = state.limit("harness", now);
                assert_eq!(
                    limit.map(|limit| limit.resets_at),
                    Some(known),
                    "at {now} with {resets_at:?} and {windows:?}"
                );
                assert_eq!(state.limit("codex", now), None);
            }
            assert_eq!(state.limit("harness", last + 1), None);
            let waiting = state.work("w2").unwrap();
            assert_eq!(waiting.start_reason(0), StartReason::FirstRun);
        }
    }

    #[test]
    fn of_sessions_cut_one_after_another_the_latest_reset_known_holds() {
        for (cuts, known, last) in [
            // three sessions run at once, and not each of them says when the limit passes
            (
                [(1000, Some(5000), &[][..]), (1001, None, &[])],
                Some(5000),
                5000,
            ),
            (
                [(1000, None, &[]), (1001, Some(1500), &[])],
                Some(1500),
                1500,
            ),
            // two limits are reached, and the harness is free once both have passed
            (
                [(1000, Some(5000), &[]), (1001, Some(3000), &[])],
                Some(5000),
                5000,
            ),
            ([(1000, None, &[]), (1200, None, &[])], None, 2100),
            // the first limit was over
            ([(1000, Some(1500), &[]), (1501, None, &[])], None, 2401),
        ] {
            let state = cut(&cuts);
            let limit = state.limit("harness", last);
            assert_eq!(limit.map(|limit| limit.resets_at), Some(known), "{cuts:?}");
            assert_eq!(state.limit("harness", last + 1), None, "{cuts:?}");
        }
    }

    #[test]
    fn a_session_that_ends_for_another_reason_leaves_the_limit_and_the_hold_of_its_harness() {
        for end in [ended(0, PASSED), unfinished(0, true)] {
            let events = [
                filed().remove(0),
                of_w2(filed().remove(0)),
                of_w2(started(0, StartReason::FirstRun)),
                // the session of w1 is cut, and that of w2 runs on
                limited(Some(5000)),
                held("harness", "log in"),
                of_w2(end),
            ];
            let records = events.iter().enumerate();
            let state = folded(records.map(|(record, event)| (record as u64, 1000, event)));
            assert_eq!(state.work("w2").unwrap().sessions().count(), 1);
            assert!(state.limit("harness", 5000).is_some());
            assert!(state.held.contains_key("harness"));
        }
    }

    #[test]
    fn a_session_that_ends_after_the_owner_ended_its_work_is_recorded_and_moves_nothing() {
        let fold = |events: &[Event]| {
            let records = events.iter().enumerate();
            folded(records.map(|(record, event)| (record as u64, 10 * record as u64, event)))
        };
        // the visit has no fresh start left, so the end of its session would stop a work that goes on
        let mut events = filed();
        events.push(started(0, StartReason::FirstRun));
        for _ in 0..FRESH_STARTS {
            events.extend([unfinished(0, true), started(0, StartReason::FreshStart)]);
        }
        events.push(Event::WorkEnded { work: "w1".into() });
        let before = fold(&events);
        let used = Usage {
            tokens: Some(900),
            limits: vec![LimitWindow {
                window: "five_hour".into(),
                used_percent: 100,
                resets_at: 5000,
            }],
            ..Usage::default()
        };
        let mut unreadable = unfinished(0, false);
        if let Event::StepUnfinished { stop, .. } = &mut unreadable {
            *stop = Some(StopReason::UnreadableQuestion);
        }
        for mut end in [
            unfinished(0, true),
            unfinished(0, false),
            unreadable,
            limited(Some(5000)),
            caused(Cause::Login),
        ] {
            if let Event::StepUnfinished { usage, .. } = &mut end {
                *usage = Some(used.clone());
            }
            let after = fold(&[events.clone(), vec![end]].concat());
            let work = after.work("w1").unwrap();
            let session = Session {
                harness: "harness".into(),
                class: "standard".into(),
                reason: StartReason::FreshStart,
                seconds: 20,
                ended: 70,
                usage: used.clone(),
            };
            assert_eq!(work.sessions().last(), Some(&session));
            let mut expected = before.work("w1").unwrap().clone();
            expected.history.extend(work.history.last().cloned());
            expected.session = None;
            assert_eq!(*work, expected);
            assert_eq!(after.limits, before.limits);
        }
    }

    #[test]
    fn a_cut_session_of_a_checking_step_limits_the_checking_harness_alone() {
        let mut cut = limited(Some(5000));
        if let Event::StepUnfinished { step, .. } = &mut cut {
            *step = 1;
        }
        let mut events = filed_with(FLOW, Some("checking"));
        events.extend([ended(0, PASSED), started(1, StartReason::FirstRun), cut]);
        let records = events.iter().enumerate();
        let state = folded(records.map(|(record, event)| (record as u64, 1000, event)));
        assert!(state.limit("checking", 5000).is_some());
        assert_eq!(state.limit("harness", 5000), None);
    }

    fn held(harness: &str, reason: &str) -> Event {
        Event::HarnessHeld {
            harness: harness.into(),
            reason: reason.into(),
        }
    }

    #[test]
    fn a_harness_is_held_with_the_reason_of_its_first_hold_until_the_owner_resumes_it() {
        let after = |events: &[Event]| {
            let records = events.iter().enumerate();
            let state = folded(records.map(|(record, event)| (record as u64, 0, event)));
            state.held.into_iter().collect::<Vec<_>>()
        };
        let hold = |harness: &str, reason: &str| (harness.to_string(), reason.to_string());
        let resumed = Event::HarnessResumed {
            harness: "harness".into(),
        };
        let mut events = filed();
        events.extend([
            held("harness", "log in"),
            held("kilo", "no login at a path"),
        ]);
        let kilo = hold("kilo", "no login at a path");
        assert_eq!(after(&events), [hold("harness", "log in"), kilo.clone()]);
        // neither a second hold nor its configuration added again nor the end of a work on it ends the hold
        events.extend([
            held("harness", "log in again"),
            Event::HarnessAdded {
                harness: "harness".into(),
                text: String::new(),
            },
            Event::WorkEnded { work: "w1".into() },
        ]);
        assert_eq!(after(&events), [hold("harness", "log in"), kilo.clone()]);
        events.push(resumed);
        assert_eq!(after(&events), std::slice::from_ref(&kilo));
        events.push(held("harness", "log in again"));
        assert_eq!(after(&events), [hold("harness", "log in again"), kilo]);
    }

    #[test]
    fn factory_work_is_suspended_until_the_owner_resumes_it_and_no_work_moves() {
        let after = |events: &[Event]| {
            let state = folded(events.iter().map(|event| (0, 0, event)));
            assert_eq!(state.fault, None);
            (state.suspended, state.works)
        };
        let mut events = filed();
        let (suspended, works) = after(&events);
        assert!(!suspended);
        // the resume of a harness is another one
        let harness = "harness".to_string();
        for (event, suspended) in [
            (Event::FactorySuspended, true),
            (Event::HarnessResumed { harness }, true),
            (Event::FactoryResumed, false),
            (Event::FactorySuspended, true),
        ] {
            events.push(event);
            assert_eq!(after(&events), (suspended, works.clone()), "{events:?}");
        }
    }

    #[test]
    fn a_session_that_met_no_working_login_starts_again_for_its_reason_and_uses_nothing() {
        use StartReason::{AfterAnswer, AfterLimit, FirstRun, FreshStart, OwnerCommand, Round};
        let mut events = filed();
        events.push(started(0, FirstRun));
        // one more than a visit has fresh starts
        for _ in 0..=FRESH_STARTS {
            events.push(caused(Cause::Login));
            let work = fold(&events);
            assert_eq!(work.status, Status::Ready { step: 0 });
            assert_eq!(work.start_reason(0), FirstRun);
            assert_eq!(work.unfinished_step(), Some(("Build", 1)));
            events.push(started(0, FirstRun));
            let work = fold(&events);
            assert_eq!((work.fresh_starts, work.rounds_used), (0, 0));
            assert_eq!(work.visit(0), 1);
        }

        // a fresh start that met none counts once, however often it starts, and a remark of the owner changes nothing
        for fresh in 1..=FRESH_STARTS {
            events.extend([unfinished(0, true), started(0, FreshStart)]);
            for _ in 0..2 {
                events.push(caused(Cause::Login));
                events.push(Event::RemarkSent {
                    work: "w1".into(),
                    file: "factory/remarks/1.md".into(),
                });
                let work = fold(&events);
                assert_eq!(work.status, Status::Ready { step: 0 });
                assert_eq!(work.start_reason(0), FreshStart);
                events.push(started(0, FreshStart));
                assert_eq!(fold(&events).fresh_starts, fresh);
            }
        }
        events.push(unfinished(0, true));
        assert_eq!(
            fold(&events).status,
            stopped(0, StopReason::Unfinished),
            "a visit has its two fresh starts and no third"
        );

        for reason in [Round, AfterLimit, AfterAnswer, OwnerCommand] {
            let mut events = filed();
            events.extend([started(0, reason), caused(Cause::Login)]);
            assert_eq!(fold(&events).start_reason(0), reason);
        }
    }

    #[test]
    fn a_hold_found_before_a_session_started_leaves_each_work_as_it_was() {
        let mut events = filed();
        let before = fold(&events);
        events.push(held("harness", "log in"));
        assert_eq!(fold(&events), before);
    }

    #[test]
    fn a_session_after_an_answer_keeps_the_fresh_starts_of_its_visit() {
        let mut events = filed();
        events.push(started(0, StartReason::FirstRun));
        events.push(unfinished(0, true));
        events.push(started(0, StartReason::FreshStart));
        events.push(ended(
            0,
            Verdict::Question {
                questions: vec![Asked {
                    question: "Which?".into(),
                    recommendation: None,
                }],
            },
        ));
        events.push(Event::QuestionAnswered {
            work: "w1".into(),
            file: "factory/answers/1.md".into(),
        });
        let work = fold(&events);
        assert_eq!(work.start_reason(0), StartReason::AfterAnswer);
        assert_eq!(work.fresh_starts, 1);
    }

    #[test]
    fn a_stop_before_a_session_and_the_retry_that_answers_it_move_nothing() {
        let mut answered = filed();
        answered.extend([
            started(0, StartReason::FirstRun),
            ended(
                0,
                Verdict::Question {
                    questions: vec![Asked {
                        question: "Which?".into(),
                        recommendation: None,
                    }],
                },
            ),
            Event::QuestionAnswered {
                work: "w1".into(),
                file: "factory/answers/1.md".into(),
            },
        ]);
        let mut interrupted = filed();
        interrupted.extend([
            started(0, StartReason::FirstRun),
            unfinished(0, true),
            started(0, StartReason::FreshStart),
            unfinished(0, true),
        ]);
        let stops = [
            StopReason::NoCommitIdentity,
            StopReason::ToolchainInstallFailed {
                toolchain: "node@22.23.5".into(),
                cause: "no such version".into(),
            },
            StopReason::HostToolMissing {
                tool: "python3".into(),
            },
            StopReason::HostingRefused {
                cause: "the mirror of api was refused".into(),
                open: Vec::new(),
            },
        ];
        for (events, reason) in [
            (filed(), StartReason::FirstRun),
            (reviews_not_passed(1), StartReason::Round),
            (answered, StartReason::AfterAnswer),
            (interrupted, StartReason::FreshStart),
        ] {
            let before = fold(&events);
            assert_eq!(before.start_reason(0), reason);
            for stop in &stops {
                let mut events = events.clone();
                events.push(Event::StepStopped {
                    work: "w1".into(),
                    step: 0,
                    reason: stop.clone(),
                    pull_requests: Vec::new(),
                    pushed: Vec::new(),
                });
                assert_eq!(fold(&events).status, stopped(0, stop.clone()));
                // neither a remark nor a repository nor a change of the harness at the stop parts it from its retry
                events.push(Event::RemarkSent {
                    work: "w1".into(),
                    file: "factory/remarks/9.md".into(),
                });
                events.push(given("web", true, 0));
                events.push(harness_changed("kilo"));
                events.push(retried());
                let work = fold(&events);
                assert_eq!(
                    (work.status.clone(), work.ready_at),
                    (Status::Ready { step: 0 }, 10 * (events.len() as u64 - 1)),
                    "the retry sets the work at its step again"
                );
                assert_eq!(
                    (
                        work.moves(),
                        &work.visits,
                        work.fresh_starts,
                        work.start_reason(0)
                    ),
                    (before.moves(), &before.visits, before.fresh_starts, reason),
                    "after {reason:?} and {stop:?}"
                );
                assert_eq!(
                    work.history[before.history.len()],
                    Entry::Stop {
                        step: "Build".into(),
                        reason: stop.clone(),
                        found: Vec::new(),
                        waited: false,
                    },
                    "the owner still reads the stop"
                );
                assert_eq!(commands(&work).last(), Some(&(Command::Retry, "Build", "")));
            }
        }

        // the owner answers such a stop with a change of the flow: a later retry answers another stop
        let mut events = filed();
        events.extend([
            Event::StepStopped {
                work: "w1".into(),
                step: 0,
                reason: StopReason::NoCommitIdentity,
                pull_requests: Vec::new(),
                pushed: Vec::new(),
            },
            flow_changed(FIX, 0),
            ended(0, not_passed()),
            retried(),
        ]);
        assert_eq!(fold(&events).start_reason(0), StartReason::OwnerCommand);
    }

    #[test]
    fn a_retry_at_a_refusal_by_the_hosting_at_an_operation_runs_it_in_a_new_visit() {
        let mut events = hosted(&[]);
        events.push(ended(0, PASSED));
        events.push(Event::StepStopped {
            work: "w1".into(),
            step: 1,
            reason: StopReason::HostingRefused {
                cause: "no right to push".into(),
                open: Vec::new(),
            },
            pull_requests: Vec::new(),
            pushed: Vec::new(),
        });
        events.push(retried());
        let work = fold(&events);
        assert_eq!(work.status, Status::Ready { step: 1 });
        assert_eq!(work.visit(1), 2, "the operation ran and runs again");
        assert_eq!(work.moves().len(), work.history.len());
    }

    #[test]
    fn a_session_starts_for_a_first_run_a_round_or_a_command_of_the_owner() {
        let mut events = filed();
        assert_eq!(fold(&events).start_reason(0), StartReason::FirstRun);
        events.push(ended(0, PASSED));
        assert_eq!(fold(&events).start_reason(1), StartReason::FirstRun);
        events.push(ended(1, not_passed()));
        assert_eq!(fold(&events).start_reason(0), StartReason::Round);
        events.push(ended(0, PASSED));
        assert_eq!(fold(&events).start_reason(1), StartReason::Round);
        events.push(Event::StepStopped {
            work: "w1".into(),
            step: 1,
            reason: StopReason::NoWayBack,
            pull_requests: Vec::new(),
            pushed: Vec::new(),
        });
        events.push(Event::WorkSentBack {
            work: "w1".into(),
            to: 0,
            remark: "factory/remarks/1.md".into(),
        });
        assert_eq!(fold(&events).start_reason(0), StartReason::OwnerCommand);
    }

    #[test]
    fn a_question_waits_and_an_answer_runs_the_step_again() {
        let mut events = filed();
        let questions = vec![
            Asked {
                question: "Which?".into(),
                recommendation: Some("A".into()),
            },
            Asked {
                question: "Why?".into(),
                recommendation: None,
            },
        ];
        events.push(ended(
            0,
            Verdict::Question {
                questions: questions.clone(),
            },
        ));
        assert_eq!(
            fold(&events).status,
            Status::WaitingAnswer { step: 0, questions }
        );
        events.push(Event::QuestionAnswered {
            work: "w1".into(),
            file: "factory/answers/1.md".into(),
        });
        let work = fold(&events);
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!(
            work.visit(0),
            1,
            "the session after an answer continues the visit"
        );
        assert_eq!(work.files()["factory/answers/1.md"], Origin::Answer);
    }

    #[test]
    fn a_consent_not_passed_sends_back_without_using_a_round() {
        let mut events = filed();
        events.push(ended(0, PASSED));
        events.push(ended(1, PASSED));
        assert_eq!(fold(&events).status, Status::WaitingConsent { step: 2 });
        events.push(Event::ConsentGiven {
            work: "w1".into(),
            step: 2,
            passed: false,
            remark: Some("factory/remarks/1.md".into()),
            struck: Vec::new(),
        });
        let work = fold(&events);
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!(work.rounds_used, 0);
        assert!(work.since_last_consent().is_empty());
    }

    const FIX: &str =
        "flow fix\nrounds 5\nsession Build class=standard\nsession Check class=strong back=Build\n";

    fn flow_changed(flow: &str, at: usize) -> Event {
        Event::FlowChanged {
            work: "w1".into(),
            flow: flow.into(),
            at,
            child_flows: Vec::new(),
        }
    }

    #[test]
    fn a_flow_proposal_waits_for_the_owner_and_a_decline_runs_the_step_again_in_its_visit() {
        let mut events = filed();
        let proposal = Verdict::FlowProposal {
            report: "steps/proposal.md".into(),
        };
        events.push(ended(0, proposal));
        assert_eq!(
            fold(&events).status,
            Status::WaitingProposal {
                step: 0,
                proposal: "steps/proposal.md".into()
            }
        );
        events.push(Event::QuestionAnswered {
            work: "w1".into(),
            file: "factory/answers/1.md".into(),
        });
        let work = fold(&events);
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!((work.visit(0), work.rounds_used), (1, 0));
    }

    // the work w1 on a flow of these steps, whose child works run the fix flow
    fn listing(steps: &str) -> Vec<Event> {
        let mut events = filed();
        if let Event::WorkFiled {
            flow, child_flows, ..
        } = &mut events[0]
        {
            *flow = format!("flow listing\nrounds 2\n{steps}");
            *child_flows = vec![FIX.into()];
        }
        events
    }

    fn list(requests: &[&str]) -> Verdict {
        let entry = |request: &&str| ListedWork {
            request: request.to_string(),
            repositories: Vec::new(),
        };
        Verdict::ChildWorks {
            children: requests.iter().map(entry).collect(),
        }
    }

    // the next entry of the list of w1 as this work
    fn child(work: &str) -> Event {
        let mut event = filed_as(work);
        if let Event::WorkFiled { flow, parent, .. } = &mut event {
            (*flow, *parent) = (FIX.into(), Some("w1".into()));
        }
        event
    }

    fn consent(step: usize, passed: bool) -> Event {
        Event::ConsentGiven {
            work: "w1".into(),
            step,
            passed,
            remark: None,
            struck: Vec::new(),
        }
    }

    fn ended_by_owner(work: &str) -> Event {
        Event::WorkEnded { work: work.into() }
    }

    fn children_ended() -> Event {
        Event::ChildrenEnded { work: "w1".into() }
    }

    fn requests(work: &Work) -> Vec<&str> {
        let listed = work.listed.iter();
        listed.map(|entry| entry.request.as_str()).collect()
    }

    // the works that wait for their child works and are owed a record
    fn owed(events: &[Event]) -> Vec<String> {
        let records = events.iter().zip(0..);
        let state = folded(records.map(|(event, record)| (record, 0, event)));
        state.owed_parents().map(|work| work.id.clone()).collect()
    }

    #[test]
    fn a_work_waits_past_the_step_that_listed_its_child_works_until_the_last_of_them_has_ended() {
        const PLAN: &str = "session Plan class=fast\n";
        const LISTS: &str = "session Audit class=strong children=fix\n";
        const APPROVE: &str = "consent Approve back=Audit\n";
        const REPORT: &str = "session Report class=fast\n";
        let walked = Status::Ended { by_owner: false };
        for (steps, consents, next) in [
            ([LISTS, REPORT, ""], false, Status::Ready { step: 1 }),
            // the consent directly behind the list stands before the wait, and one further on behind it
            ([LISTS, APPROVE, REPORT], true, Status::Ready { step: 2 }),
            ([LISTS, REPORT, APPROVE], false, Status::Ready { step: 1 }),
            // a work whose last step lists child works ends with them
            ([LISTS, "", ""], false, walked.clone()),
            ([LISTS, APPROVE, ""], true, walked.clone()),
            ([PLAN, LISTS, REPORT], false, Status::Ready { step: 2 }),
            ([PLAN, LISTS, APPROVE], true, walked),
        ] {
            let at = steps.iter().position(|step| *step == LISTS).unwrap();
            let steps = steps.concat();
            let mut events = listing(&steps);
            events.extend((0..at).map(|step| ended(step, PASSED)));
            events.push(ended(at, list(&["Fix the list.", "Fix the page."])));
            if consents {
                let work = fold(&events);
                let asks = Status::WaitingConsent { step: at + 1 };
                assert_eq!(work.status, asks, "{steps}");
                assert!(owed(&events).is_empty(), "no child work before the consent");
                events.push(consent(at + 1, true));
            }
            let waits = Status::WaitingChildren { step: at };
            let work = fold(&events);
            assert_eq!(work.status, waits, "{steps}");
            assert_eq!(work.precondition(), "waiting-for-children Audit 1");
            assert!(!work.status.waits_for_owner());
            let (since, visits) = ((work.last_at, work.last_record), work.visits.clone());
            assert_eq!(requests(&work), ["Fix the list.", "Fix the page."]);
            assert_eq!(owed(&events), ["w1"], "{steps}");

            events.push(child("w2"));
            assert_eq!(requests(&fold(&events)), ["Fix the page."]);
            assert_eq!(owed(&events), ["w1"], "the second entry is no work yet");
            events.push(child("w3"));
            assert_eq!(requests(&fold(&events)), [""; 0]);
            assert!(owed(&events).is_empty(), "two child works walk");
            events.push(ended_by_owner("w3"));
            assert!(owed(&events).is_empty(), "one still walks");
            events.push(ended_by_owner("w2"));
            let work = fold(&events);
            assert_eq!((&work.status, &work.visits), (&waits, &visits), "{steps}");
            assert_eq!((work.last_at, work.last_record), since, "no event names it");
            assert_eq!(owed(&events), ["w1"], "{steps}");

            events.push(children_ended());
            let work = fold(&events);
            assert_eq!(work.status, next, "{steps}");
            let record = events.len() as u64 - 1;
            assert_eq!((work.ready_at, work.ready_record), (10 * record, record));
            assert_eq!((work.last_at, work.last_record), (10 * record, record));
            assert_eq!(work.rounds_used, 0);
            assert!(owed(&events).is_empty(), "it goes on once");
        }
    }

    #[test]
    fn the_entries_that_the_owner_struck_leave_the_list_and_a_work_with_none_left_goes_on() {
        const STEPS: &str = "session Audit class=strong children=fix\nconsent Approve back=Audit\nsession Report class=fast\n";
        let mut events = listing(STEPS);
        events.push(ended(0, list(&["One.", "Two.", "Three.", "Four."])));
        let left = |numbers: &[u32]| {
            let mut consent = consent(1, true);
            if let Event::ConsentGiven { struck, .. } = &mut consent {
                *struck = numbers.to_vec();
            }
            let events = [events.clone(), vec![consent]].concat();
            let work = fold(&events);
            let requests: Vec<_> = requests(&work).into_iter().map(String::from).collect();
            (requests, work.status, owed(&events).len())
        };
        let waits = Status::WaitingChildren { step: 0 };
        for (struck, stay) in [
            (&[][..], &["One.", "Two.", "Three.", "Four."][..]),
            (&[1], &["Two.", "Three.", "Four."]),
            (&[2, 3], &["One.", "Four."]),
            (&[1, 2, 4], &["Three."]),
        ] {
            let stay = stay.iter().map(|request| request.to_string()).collect();
            assert_eq!(left(struck), (stay, waits.clone(), 1), "{struck:?}");
        }
        let gone_on = (Vec::new(), Status::Ready { step: 2 }, 0);
        assert_eq!(left(&[1, 2, 3, 4]), gone_on);
    }

    #[test]
    fn the_end_of_the_wait_brings_the_list_of_child_works_among_the_files_and_no_entry() {
        let mut events = listing(
            "session Audit class=strong children=fix\nsession Report class=fast\nsession Judge class=strong back=Audit\n",
        );
        let not_passed = Verdict::NotPassed {
            report: "steps/judge.md".into(),
        };
        for (visit, work) in [(1, "w2"), (2, "w3")] {
            events.extend([ended(0, list(&["Fix the list."])), child(work)]);
            events.push(ended_by_owner(work));
            let waits = fold(&events);
            events.push(children_ended());
            let work = fold(&events);
            let listed = Origin::Step {
                step: "Audit".into(),
                visit,
            };
            assert_eq!(work.files().get(CHILDREN_FILE), Some(&listed));
            assert_eq!(waits.history.len(), work.history.len());
            let reason = [StartReason::FirstRun, StartReason::Round][visit as usize - 1];
            assert_eq!(work.start_reason(1), reason);
            // it stays through the way back, as the first list left it
            events.extend([ended(1, PASSED), ended(2, not_passed.clone())]);
            assert_eq!(fold(&events).files().get(CHILDREN_FILE), Some(&listed));
        }
        // nothing but the end of a wait brings it
        assert!(!fold(&events[..3]).files().contains_key(CHILDREN_FILE));

        // the owner ends the work while it waits, and its child works with it, or before
        let file = |events: &[Event]| fold(events).files().remove(CHILDREN_FILE);
        let listed = Origin::Step {
            step: "Audit".into(),
            visit: 1,
        };
        let ends = [ended_by_owner("w1"), ended_by_owner("w2")];
        assert_eq!(file(&[&events[..3], &ends].concat()), Some(listed));
        assert_eq!(file(&[&events[..1], &ends[..1]].concat()), None);
    }

    #[test]
    fn a_parent_owes_its_cleanup_behind_those_of_its_child_works() {
        let mut events = listing("session Audit class=strong children=fix\n");
        events.push(ended(0, list(&["One.", "Two."])));
        events.extend([child("w2"), child("w3"), filed_as("w4")]);
        let owed = |events: &[Event]| -> Vec<String> {
            let records = events.iter().zip(0..);
            let state = folded(records.map(|(event, record)| (record, 0, event)));
            state.owed_cleanups().map(|work| work.id.clone()).collect()
        };
        for (work, cleanups) in [
            ("w4", &["w4"][..]),
            ("w2", &["w2", "w4"]),
            ("w1", &["w2", "w4"]),
            ("w3", &["w2", "w3", "w4"]),
        ] {
            events.push(ended_by_owner(work));
            assert_eq!(owed(&events), cleanups, "the owner ended {work}");
        }
        for (work, cleanups) in [
            ("w3", &["w2", "w4"][..]),
            ("w4", &["w2"]),
            // what the executor removes later holds nothing back
            ("w2", &["w1"]),
            ("w1", &[]),
        ] {
            events.push(Event::WorkCleanedUp {
                work: work.into(),
                left: Vec::new(),
                files_stayed: (work == "w2").then(|| "no executor".into()),
            });
            assert_eq!(owed(&events), cleanups, "{work} is cleaned up");
        }
    }

    #[test]
    fn a_list_that_its_work_does_not_go_past_starts_no_child_work() {
        const STEPS: &str = "session Audit class=strong children=fix\nconsent Approve back=Audit\nsession Report class=fast\n";
        let mut listed = listing(STEPS);
        listed.push(ended(0, list(&["Fix the list."])));
        assert_eq!(requests(&fold(&listed)), ["Fix the list."]);
        let dropped = |event: Event| {
            let mut events = listed.clone();
            events.push(event);
            let work = fold(&events);
            assert_eq!(requests(&work), [""; 0], "{:?}", work.status);
            assert!(owed(&events).is_empty(), "{:?}", work.status);
            (events, work.status)
        };
        let (mut events, status) = dropped(consent(1, false));
        assert_eq!(status, Status::Ready { step: 0 });
        // the next visit passes with no list, and the same consent then lets the work go on
        events.extend([ended(0, PASSED), consent(1, true)]);
        assert_eq!(fold(&events).status, Status::Ready { step: 2 });

        // the consent of the new flow stands behind no list
        let flow = format!("flow other\nrounds 1\n{STEPS}");
        let (mut events, status) = dropped(flow_changed(&flow, 1));
        assert_eq!(status, Status::WaitingConsent { step: 1 });
        events.push(consent(1, true));
        assert_eq!(fold(&events).status, Status::Ready { step: 2 });

        let (_, status) = dropped(ended_by_owner("w1"));
        assert_eq!(status, Status::Ended { by_owner: true });
    }

    #[test]
    fn a_work_that_waits_for_its_child_works_takes_a_remark_a_harness_and_its_end() {
        let mut events = listing("session Audit class=strong children=fix\n");
        events.push(ended(0, list(&["Fix the list."])));
        events.push(Event::RemarkSent {
            work: "w1".into(),
            file: "factory/remarks/1.md".into(),
        });
        events.push(harness_changed("kilo"));
        let work = fold(&events);
        assert_eq!(work.status, Status::WaitingChildren { step: 0 });
        assert_eq!(work.harness, "kilo");
        assert_eq!(commands(&work), [(Command::Harness, "Audit", "to kilo")]);
        events.push(ended_by_owner("w1"));
        assert_eq!(fold(&events).status, Status::Ended { by_owner: true });
        assert!(owed(&events).is_empty());
    }

    // the commit of the repository
    fn at(repository: &str, commit: &str) -> RecordedCommit {
        RecordedCommit {
            repository: repository.into(),
            commit: commit.into(),
        }
    }

    // the work w1, which writes to api and web and reads docs, once its step Audit committed `audit` in api and listed
    // three collected child works
    fn collecting(steps: &str) -> Vec<Event> {
        let steps = format!("session Audit class=strong collected=fix\n{steps}");
        let mut events = listing(&steps);
        if let Event::WorkFiled { repositories, .. } = &mut events[0] {
            *repositories = holds(&[("api", true), ("web", true), ("docs", false)]);
        }
        let mut start = started(0, StartReason::FirstRun);
        if let Event::SessionStarted { starts, .. } = &mut start {
            *starts = ["api", "web", "docs"].map(|name| at(name, "base")).into();
        }
        let mut lists = ended(0, list(&["One.", "Two.", "Three."]));
        if let Event::StepEnded { commits, .. } = &mut lists {
            *commits = vec![at("api", "audit")];
        }
        events.extend([start, lists]);
        events
    }

    fn holds(repositories: &[(&str, bool)]) -> Vec<WorkRepository> {
        let held = repositories.iter().map(|(name, writable)| WorkRepository {
            name: name.to_string(),
            writable: *writable,
            address: format!("github:owner/{name}"),
            base: "main".into(),
        });
        held.collect()
    }

    // the next entry of the list of w1 as this work, with these repositories
    fn child_with(work: &str, repositories: &[(&str, bool)]) -> Event {
        let mut event = child(work);
        if let Event::WorkFiled {
            repositories: held, ..
        } = &mut event
        {
            *held = holds(repositories);
        }
        event
    }

    // the child work walks its flow to the end, with these commits
    fn walked(child: &str, handed: &[RecordedCommit]) -> Vec<Event> {
        let mut steps = vec![ended(0, PASSED), ended(1, PASSED)];
        for step in &mut steps {
            if let Event::StepEnded { work, commits, .. } = step {
                *work = child.into();
                *commits = handed.to_vec();
            }
        }
        steps
    }

    fn collected(child: &str, commits: &[RecordedCommit]) -> Event {
        Event::ChildCollected {
            work: "w1".into(),
            child: child.into(),
            commits: commits.to_vec(),
        }
    }

    fn lacks_start(child: &str) -> Event {
        Event::StepStopped {
            work: "w1".into(),
            step: 0,
            reason: StopReason::ChildLacksStart {
                child: child.into(),
            },
            pull_requests: Vec::new(),
            pushed: Vec::new(),
        }
    }

    fn state_after(events: &[Event]) -> State {
        let records = events.iter().zip(0..);
        let state = folded(records.map(|(event, record)| (record, 0, event)));
        assert_eq!(state.fault, None);
        state
    }

    fn commits_of(work: &State, id: &str) -> Vec<(String, String)> {
        work.work(id).unwrap().commits.clone().into_iter().collect()
    }

    // the works that owe their cleanup
    fn to_clean(events: &[Event]) -> Vec<String> {
        let state = state_after(events);
        let owed = state.owed_cleanups();
        owed.map(|work| work.id.clone()).collect()
    }

    // the child work that w1 is to collect
    fn to_collect(events: &[Event]) -> Option<String> {
        let state = state_after(events);
        let child = state.to_collect(state.work("w1").unwrap());
        child.map(|child| child.id.clone())
    }

    #[test]
    fn collected_child_works_walk_one_at_a_time_each_from_what_the_one_before_left_to_the_parent() {
        let every = [("api", true), ("web", true), ("docs", false)];
        let starts = |events: &[Event], work: &str| -> Vec<(String, String)> {
            let state = state_after(events);
            state
                .work(work)
                .unwrap()
                .starts
                .clone()
                .into_iter()
                .collect()
        };
        let named = |commits: &[(&str, &str)]| -> Vec<(String, String)> {
            let owned = |(name, commit): &(&str, &str)| (name.to_string(), commit.to_string());
            commits.iter().map(owned).collect()
        };
        let mut events = collecting("consent Approve back=Audit\nsession Report class=fast\n");
        let asks = Status::WaitingConsent { step: 1 };
        assert_eq!(state_after(&events).work("w1").unwrap().status, asks);
        assert!(owed(&events).is_empty(), "no child work before the consent");
        events.push(consent(1, true));
        let waits = Status::WaitingChildren { step: 0 };
        assert_eq!(state_after(&events).work("w1").unwrap().status, waits);
        assert_eq!(owed(&events), ["w1"]);

        // the commit of the parent where it has one, and its start where it has none
        events.push(child_with("w2", &every));
        let first = named(&[("api", "audit"), ("docs", "base"), ("web", "base")]);
        assert_eq!(starts(&events, "w2"), first);
        assert!(owed(&events).is_empty(), "the second entry waits for w2");
        assert_eq!(to_collect(&events), None, "it walks still");
        // the first session brings no other start
        let mut start = started(0, StartReason::FirstRun);
        if let Event::SessionStarted { work, starts, .. } = &mut start {
            (*work, *starts) = ("w2".into(), vec![at("api", "moved")]);
        }
        events.push(start);
        assert_eq!(starts(&events, "w2"), first);

        events.extend(walked("w2", &[at("api", "one"), at("web", "base")]));
        assert_eq!(to_collect(&events).as_deref(), Some("w2"));
        assert_eq!(owed(&events), ["w1"]);
        assert!(
            to_clean(&events).is_empty(),
            "its files hold its commit alone"
        );
        let before = state_after(&events);
        let commits = before.work("w2").unwrap().written();
        assert_eq!(commits, [at("api", "one")], "it left web as it found it");
        assert_eq!(commits_of(&before, "w1"), named(&[("api", "audit")]));

        events.push(collected("w2", &commits));
        let state = state_after(&events);
        let parent = state.work("w1").unwrap();
        assert_eq!(commits_of(&state, "w1"), named(&[("api", "one")]));
        assert_eq!((&parent.status, parent.rounds_used), (&waits, 0));
        assert_eq!(parent.starts["api"], "base", "a start does not move");
        assert_eq!(parent.last_record, events.len() as u64 - 1);
        assert_eq!(to_collect(&events), None);
        assert_eq!(to_clean(&events), ["w2"]);
        assert_eq!(owed(&events), ["w1"], "the second entry has its turn");

        // one that only reads api, and stands there where the parent stands too
        events.push(child_with("w3", &[("api", false)]));
        assert_eq!(starts(&events, "w3"), named(&[("api", "one")]));
        events.extend(walked("w3", &[]));
        assert_eq!(to_collect(&events).as_deref(), Some("w3"));
        assert!(
            state_after(&events)
                .work("w3")
                .unwrap()
                .written()
                .is_empty()
        );
        events.push(collected("w3", &[]));
        assert_eq!(
            commits_of(&state_after(&events), "w1"),
            named(&[("api", "one")])
        );
        assert_eq!(to_clean(&events), ["w2", "w3"]);

        events.push(child_with("w4", &every));
        events.extend(walked("w4", &[at("api", "one"), at("web", "two")]));
        assert_eq!(requests(state_after(&events).work("w1").unwrap()), [""; 0]);
        assert_eq!(owed(&events), ["w1"], "the last one is to be collected");
        events.push(collected("w4", &[at("web", "two")]));
        events.push(children_ended());
        let state = state_after(&events);
        assert_eq!(state.work("w1").unwrap().status, Status::Ready { step: 2 });
        let last = named(&[("api", "one"), ("web", "two")]);
        assert_eq!(commits_of(&state, "w1"), last);
    }

    // the stop of the work w1 at the step, which the backup that was restored held it at
    fn restored_at(step: usize) -> Event {
        Event::StepStopped {
            work: "w1".into(),
            step,
            reason: StopReason::Restored,
            pull_requests: Vec::new(),
            pushed: Vec::new(),
        }
    }

    #[test]
    fn a_restore_holds_up_the_wait_for_child_works_and_a_retry_returns_to_it_with_no_new_visit() {
        const STEPS: &str = "session Audit class=strong children=fix\nconsent Approve back=Audit\nsession Report class=fast\n";
        let waits = Status::WaitingChildren { step: 0 };
        let mut events = listing(STEPS);
        events.push(ended(0, list(&["One.", "Two."])));
        let consents = [&events[..], &[consent(1, false)]].concat();
        events.extend([consent(1, true), child("w2")]);
        let before = fold(&events);
        events.push(restored_at(0));
        let work = fold(&events);
        assert_eq!(work.status, stopped(0, StopReason::Restored));
        assert_eq!(work.listing_step(), Some(0));
        assert_eq!(requests(&work), ["Two."]);
        assert!(owed(&events).is_empty(), "nothing is filed by itself");

        // the owner may end the work there, which ends the wait
        let end = [&events[..], &[ended_by_owner("w1"), ended_by_owner("w2")]].concat();
        let work = fold(&end);
        assert_eq!(work.listing_step(), None);
        assert!(work.files().contains_key(CHILDREN_FILE));

        // and so does another flow, which leaves the entry that is no work yet
        let steps = "flow quick\nrounds 1\nsession Build class=fast\n";
        let quick = [ended_by_owner("w2"), flow_changed(steps, 0)];
        let work = fold(&[&events[..], &quick].concat());
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert!(work.listed.is_empty());
        assert!(work.files().contains_key(CHILDREN_FILE));

        for _ in 0..2 {
            events.push(retried());
            let work = fold(&events);
            assert_eq!(work.status, waits);
            assert_eq!((&work.visits, work.rounds_used), (&before.visits, 0));
            assert_eq!(work.moves(), before.moves());
            assert_eq!(requests(&work), ["Two."]);
            assert_eq!(owed(&events), ["w1"]);
            // the store may be restored again
            events.push(restored_at(0));
        }
        events.extend([retried(), child("w3")]);
        events.extend(["w2", "w3"].map(ended_by_owner));
        events.push(restored_at(0));
        assert!(owed(&events).is_empty(), "nor does it go on by itself");
        events.extend([retried(), children_ended()]);
        let work = fold(&events);
        assert_eq!(work.status, Status::Ready { step: 2 });
        assert_eq!(work.start_reason(2), StartReason::FirstRun);

        // a consent that was not passed sent the work back to the step, which runs again
        let again = [&consents[..], &[restored_at(0)]].concat();
        assert_eq!(fold(&again).listing_step(), None);
        let work = fold(&[&again[..], &[retried()]].concat());
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!(work.visit(0), 3);
        assert_eq!(work.start_reason(0), StartReason::OwnerCommand);
    }

    #[test]
    fn a_restore_between_two_collected_child_works_keeps_the_commits_until_the_owner_goes_on() {
        let mut events = collecting("session Report class=fast\n");
        events.push(child_with("w2", &[("api", true)]));
        events.extend(walked("w2", &[at("api", "one")]));
        assert_eq!(to_collect(&events).as_deref(), Some("w2"));
        events.push(restored_at(0));
        assert_eq!(to_collect(&events), None);
        assert!(owed(&events).is_empty());
        assert!(to_clean(&events).is_empty(), "its files are still needed");
        events.push(retried());
        assert_eq!(to_collect(&events).as_deref(), Some("w2"));
        events.push(collected("w2", &[at("api", "one")]));
        let state = state_after(&events);
        assert_eq!(to_clean(&events), ["w2"]);
        // what came to the work is one of its commits, also once a later one takes its place
        let work = state.work("w1").unwrap();
        let known: Vec<_> = work.recorded_commits().collect();
        assert_eq!(known, [&at("api", "audit"), &at("api", "one")]);
        // and the step that listed the child works recorded its own alone
        let Entry::Step(audit) = &work.history[0] else {
            panic!("{:?}", work.history);
        };
        assert_eq!(audit.commits, [at("api", "audit")]);
    }

    // the commit from which the work starts in each of its repositories
    fn starts_of(events: &[Event], work: &str) -> Vec<(String, String)> {
        let state = state_after(events);
        let starts = &state.work(work).unwrap().starts;
        starts.clone().into_iter().collect()
    }

    fn pairs(commits: &[(&str, &str)]) -> Vec<(String, String)> {
        let owned = |(name, commit): &(&str, &str)| (name.to_string(), commit.to_string());
        commits.iter().map(owned).collect()
    }

    // the first session of the child work, which read these start commits
    fn begun(child: &str, read: &[RecordedCommit]) -> Event {
        let mut start = started(0, StartReason::FirstRun);
        if let Event::SessionStarted { work, starts, .. } = &mut start {
            (*work, *starts) = (child.into(), read.to_vec());
        }
        start
    }

    #[test]
    fn a_parent_takes_the_start_of_a_repository_that_its_collected_child_work_read_first() {
        let mut events = collecting("consent Approve back=Audit\n");
        // the owner gives it at the consent, so no session of the parent had it
        events.extend([given("tools", true, 3), consent(1, true)]);
        let every = [("api", true), ("tools", true)];
        events.push(child_with("w2", &every));
        assert_eq!(starts_of(&events, "w2"), pairs(&[("api", "audit")]));
        events.push(begun("w2", &[at("tools", "head")]));
        events.extend(walked("w2", &[at("api", "audit"), at("tools", "head")]));
        events.push(collected("w2", &[]));
        let parent = [("api", "base"), ("docs", "base"), ("tools", "head")];
        let parent = [&parent[..], &[("web", "base")]].concat();
        assert_eq!(starts_of(&events, "w1"), pairs(&parent));
        // so the next one starts there too, wherever the base branch is by then
        events.push(child_with("w3", &every));
        let next = pairs(&[("api", "audit"), ("tools", "head")]);
        assert_eq!(starts_of(&events, "w3"), next);
        events.extend(walked("w3", &[at("tools", "one")]));
        events.push(collected("w3", &[at("tools", "one")]));
        assert_eq!(starts_of(&events, "w1"), pairs(&parent), "it stays");
        events.push(child_with("w4", &every));
        let last = pairs(&[("api", "audit"), ("tools", "one")]);
        assert_eq!(starts_of(&events, "w4"), last);
    }

    #[test]
    fn a_child_work_given_a_repository_of_its_parent_starts_where_its_kind_does() {
        let given_to = |child: &str, name: &str, writable| {
            let mut event = given(name, writable, 1);
            if let Event::RepositoryGiven { work, .. } = &mut event {
                *work = child.into();
            }
            event
        };
        let asks = |child: &str| Event::StepEnded {
            work: child.into(),
            step: 0,
            verdict: Verdict::Question {
                questions: Vec::new(),
            },
            files: Vec::new(),
            removed: Vec::new(),
            commits: Vec::new(),
            conflicts: Vec::new(),
            reviews: Vec::new(),
            pull_requests: Vec::new(),
            usage: None,
        };
        let mut events = collecting("");
        events.extend([child_with("w2", &[("web", true)]), asks("w2")]);
        events.extend([given_to("w2", "api", true), given_to("w2", "docs", false)]);
        let stands = pairs(&[("api", "audit"), ("docs", "base"), ("web", "base")]);
        assert_eq!(starts_of(&events, "w2"), stands);

        // one that stands alone reads the base branch at its next session
        let mut events = listing("session Audit class=strong children=fix\n");
        if let Event::WorkFiled { repositories, .. } = &mut events[0] {
            *repositories = holds(&[("api", true), ("web", true)]);
        }
        let read = ["api", "web"].map(|name| at(name, "base"));
        events.extend([begun("w1", &read), ended(0, list(&["One."]))]);
        events.extend([child_with("w2", &[("web", true)]), asks("w2")]);
        events.push(given_to("w2", "api", true));
        assert_eq!(starts_of(&events, "w2"), []);
    }

    #[test]
    fn a_child_work_reads_a_repository_that_a_merge_closed_for_its_parent_where_the_parent_reads_it()
     {
        for setting in ["children", "collected"] {
            let mut events = collecting("");
            if let Event::WorkFiled { flow, .. } = &mut events[0] {
                *flow = flow.replace("collected", setting);
            }
            let merged = RecordedPullRequest {
                repository: "web".into(),
                number: 7,
                url: "https://hosting/web/pull/7".into(),
                merged: true,
                green: None,
            };
            if let Event::SessionStarted { merged: found, .. } = &mut events[1] {
                *found = vec![merged];
            }
            // the parent committed there before the merge
            if let Event::StepEnded { commits, .. } = &mut events[2] {
                commits.push(at("web", "before"));
            }
            let child = child_with("w2", &[("api", true), ("web", false)]);
            let own = match setting {
                "collected" => &[("api", "audit")][..],
                _ => &[],
            };
            // no head is known, so the first session of the child work reads it
            let unread = [&events[..], std::slice::from_ref(&child)].concat();
            assert_eq!(starts_of(&unread, "w2"), pairs(own), "{setting}");
            if let Event::SessionStarted { heads, .. } = &mut events[1] {
                *heads = vec![at("web", "after")];
            }
            events.push(child);
            let known = [own, &[("web", "after")]].concat();
            assert_eq!(starts_of(&events, "w2"), pairs(&known), "{setting}");
        }
    }

    #[test]
    fn the_commit_of_a_collected_child_work_takes_the_green_mark_of_its_pull_request_alone() {
        let mut events = collecting("");
        let pull = |repository: &str| RecordedPullRequest {
            repository: repository.into(),
            number: 7,
            url: "https://hosting/pull/7".into(),
            merged: false,
            green: Some(true),
        };
        if let Some(Event::StepEnded {
            pull_requests,
            commits,
            ..
        }) = events.last_mut()
        {
            *pull_requests = ["api", "web"].map(pull).into();
            // a new commit in the same record would take the mark before any child work
            commits.clear();
        }
        let api = ("api", true);
        events.push(child_with("w2", &[api]));
        events.extend(walked("w2", &[at("api", "one")]));
        events.push(collected("w2", &[at("api", "one")]));
        let work = state_after(&events).works.remove(0);
        let green: Vec<_> = work.pull_requests.values().map(|pull| pull.green).collect();
        assert_eq!(green, [None, Some(true)]);
    }

    #[test]
    fn a_collected_child_work_owes_its_cleanup_once_it_is_settled_or_its_parent_has_ended() {
        let mut walks = collecting("session Report class=fast\n");
        walks.push(child_with("w2", &[("api", true)]));
        let ends = [walks.clone(), walked("w2", &[at("api", "one")])].concat();
        for (before, event, owes) in [
            // the owner ended it: nothing of it is collected
            (&walks, ended_by_owner("w2"), vec!["w2"]),
            (&walks, ended_by_owner("w1"), vec!["w1"]),
            // the parent behind its child work
            (&ends, ended_by_owner("w1"), vec!["w2"]),
            (&ends, collected("w2", &[]), vec!["w2"]),
            (&ends, lacks_start("w2"), vec!["w2"]),
        ] {
            let told = format!("{event:?}");
            assert!(to_clean(before).is_empty(), "{told}");
            let events = [&before[..], &[event]].concat();
            assert_eq!(to_clean(&events), owes, "{told}");
            assert_eq!(to_collect(&events), None, "{told}");
            let commits = commits_of(&state_after(&events), "w1");
            assert_eq!(commits, [("api".into(), "audit".into())], "{told}");
        }

        // the one behind a child work that the owner ended starts from the state before it
        let mut events = [walks, vec![ended_by_owner("w2")]].concat();
        assert_eq!(owed(&events), ["w1"]);
        events.push(child_with("w3", &[("api", true)]));
        assert_eq!(
            state_after(&events).work("w3").unwrap().starts["api"],
            "audit"
        );
        // one whose parent ended while it walked has nobody to collect it
        events.push(ended_by_owner("w1"));
        events.extend(walked("w3", &[at("api", "two")]));
        assert_eq!(to_clean(&events), ["w2", "w3"]);
    }

    #[test]
    fn a_child_work_whose_commit_lacks_its_start_stops_its_parent_until_that_lists_again() {
        let mut events = collecting("session Report class=fast\n");
        events.push(child_with("w2", &[("api", true)]));
        events.extend(walked("w2", &[at("api", "one")]));
        events.push(lacks_start("w2"));
        let state = state_after(&events);
        let work = state.work("w1").unwrap();
        let reason = StopReason::ChildLacksStart { child: "w2".into() };
        assert_eq!(work.status, stopped(0, reason.clone()));
        assert_eq!(reason.id(), "child-lacks-start");
        assert_eq!(reason.takes(), [Command::Back, Command::End]);
        assert_eq!(requests(work), [""; 0], "the entries left are dropped");
        assert!(work.files().contains_key(CHILDREN_FILE), "the wait is over");
        assert!(owed(&events).is_empty());

        // the new list starts from what was collected, and nothing of w2 comes back
        events.push(Event::WorkSentBack {
            work: "w1".into(),
            to: 0,
            remark: "factory/remarks/1.md".into(),
        });
        let state = state_after(&events);
        let work = state.work("w1").unwrap();
        assert_eq!((work.visit(0), work.rounds_used), (2, 0));
        assert_eq!(work.start_reason(0), StartReason::OwnerCommand);
        let mut lists = ended(0, list(&["Again."]));
        if let Event::StepEnded { commits, .. } = &mut lists {
            commits.clear();
        }
        events.push(lists);
        assert_eq!(owed(&events), ["w1"]);
        assert_eq!(to_collect(&events), None);
        events.push(child_with("w3", &[("api", true)]));
        assert_eq!(
            state_after(&events).work("w3").unwrap().starts["api"],
            "audit"
        );
        assert_eq!(to_clean(&events), ["w2"]);
    }

    #[test]
    fn a_work_keeps_the_flows_its_child_works_run_as_recorded_until_the_owner_changes_its_flow() {
        let mut events = filed();
        if let Event::WorkFiled { child_flows, .. } = &mut events[0] {
            *child_flows = vec![FIX.into(), FLOW.into()];
        }
        let texts = |work: &Work| -> Vec<(String, String)> {
            let flows = work.child_flows.iter();
            flows
                .map(|named| (named.flow.name.clone(), named.text.clone()))
                .collect()
        };
        let named = |name: &str, text: &str| (name.to_string(), text.to_string());
        // the owner replaces one of them, and the work keeps what was checked with it
        events.push(Event::FlowAdded {
            project: None,
            text: "flow fix\nrounds 1\nsession Other class=fast\n".into(),
        });
        events.push(ended(0, PASSED));
        events.push(ended(1, PASSED));
        assert_eq!(
            texts(&fold(&events)),
            [named("fix", FIX), named("build", FLOW)]
        );
        let mut changed = flow_changed(FLOW, 0);
        if let Event::FlowChanged { child_flows, .. } = &mut changed {
            *child_flows = vec![FIX.into()];
        }
        events.push(changed);
        assert_eq!(texts(&fold(&events)), [named("fix", FIX)]);
    }

    #[test]
    fn the_owner_changes_the_flow_of_a_stopped_work_and_the_rounds_used_stay() {
        let mut events = reviews_not_passed(3);
        events.push(flow_changed(FIX, 0));
        let work = fold(&events);
        assert_eq!(work.flow.name, "fix");
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!(
            (work.rounds_used, work.flow.rounds),
            (2, 5),
            "the limit comes from the new flow"
        );
        assert_eq!(work.visit(0), 4, "Build goes on counting its visits");
        assert_eq!(work.visit(1), 0);
        assert_eq!(
            commands(&work),
            [(Command::Flow, "Review", "to fix at Build")]
        );
        assert_eq!(
            work.last_run_of("Review", Some(3)).unwrap().step,
            "Review",
            "the history keeps the steps of the earlier flow"
        );

        events.push(ended(0, PASSED));
        events.push(ended(1, not_passed()));
        let work = fold(&events);
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!(work.rounds_used, 3);
        assert_eq!(
            work.files()["steps/report.md"],
            Origin::Step {
                step: "Check".into(),
                visit: 1
            }
        );
    }

    #[test]
    fn a_retry_sets_the_limit_it_names_where_the_rounds_used_lie_above_that_of_the_flow() {
        // two rounds were used when the owner changed to a flow that allows one
        let shorter = FLOW.replace("rounds 2", "rounds 1");
        let mut events = reviews_not_passed(3);
        events.extend([flow_changed(&shorter, 1), ended(1, not_passed())]);
        for (rounds, limit) in [(Some(2), 4), (None, 5)] {
            assert_eq!(fold(&events).status, stopped(1, StopReason::RoundLimit));
            events.push(retried_to(limit, rounds));
            while fold(&events).status == (Status::Ready { step: 0 }) {
                events.extend([ended(0, PASSED), ended(1, not_passed())]);
            }
            let work = fold(&events);
            assert_eq!((work.rounds_used, work.flow.rounds), (limit, limit));
        }
    }

    #[test]
    fn the_first_event_that_does_not_apply_is_a_fault_with_the_number_of_its_record() {
        let w1 = || "w1".to_string();
        let file = || "factory/answers/1.md".to_string();
        let answered = || Event::QuestionAnswered {
            work: w1(),
            file: file(),
        };
        let back = |to| Event::WorkSentBack {
            work: w1(),
            to,
            remark: file(),
        };
        let passed = || Event::StepPassedByOwner { work: w1() };
        let ended_by_owner = || Event::WorkEnded { work: w1() };
        let cleaned = || Event::WorkCleanedUp {
            work: w1(),
            left: Vec::new(),
            files_stayed: None,
        };
        let stopped_at = |step| Event::StepStopped {
            work: w1(),
            step,
            reason: StopReason::NoWayBack,
            pull_requests: Vec::new(),
            pushed: Vec::new(),
        };
        let consent = |step| Event::ConsentGiven {
            work: w1(),
            step,
            passed: true,
            remark: None,
            struck: Vec::new(),
        };
        let cut = "flow build";
        let reason = "line 1: the flow has no `rounds <number>` line";
        let unread = &format!("the flow of work `w1` does not parse: {reason}");
        let unread_alone = &format!("the flow does not parse: {reason}");
        let mut filed_cut = filed();
        if let Event::WorkFiled { flow, .. } = &mut filed_cut[0] {
            *flow = cut.into();
        }
        let mut filed_cut_child = filed();
        if let Event::WorkFiled { child_flows, .. } = &mut filed_cut_child[0] {
            *child_flows = vec![cut.into()];
        }
        let mut filed_nowhere = filed();
        if let Event::WorkFiled { project, .. } = &mut filed_nowhere[0] {
            *project = "client".into();
        }
        let forbidding = Event::ProjectSet(ProjectData {
            project: "client".into(),
            forbidden: vec!["merge".into(), "deploy".into()],
            ..ProjectData::default()
        });
        let instructions = Event::InstructionsSet {
            project: "client".into(),
            repository: "api".into(),
        };
        let added = Event::FlowAdded {
            project: None,
            text: cut.into(),
        };
        let (nothing, ready, stopped) = (Vec::new(), filed(), reviews_not_passed(3));
        let ended_work = [filed(), vec![ended_by_owner()]].concat();
        // at the consent on a list of one child work, and past it once that one is a work
        let mut asks =
            listing("session Audit class=strong children=fix\nconsent Approve back=Audit\n");
        asks.push(ended(0, list(&["Fix the list."])));
        let served = [asks.clone(), vec![consent(1), child("w2")]].concat();
        let mut cases = vec![
            (&nothing, added, unread_alone.as_str()),
            (&nothing, filed_cut.remove(0), unread),
            (&nothing, filed_cut_child.remove(0), unread),
            (&stopped, flow_changed(cut, 0), unread),
            (
                &nothing,
                forbidding,
                "project `client` forbids `deploy`, which is not an operation of the factory",
            ),
            (&nothing, instructions, "no project `client`"),
            (&nothing, filed_nowhere.remove(0), "no project `client`"),
            (&ready, answered(), "work `w1` waits for no answer"),
            (&ready, retried(), "work `w1` is not stopped"),
            (&ready, back(0), "work `w1` is not stopped"),
            (&ready, passed(), "work `w1` is not stopped"),
            (&ready, cleaned(), "work `w1` has not ended"),
            (
                &ready,
                flow_changed(FIX, 0),
                "work `w1` does not wait for the owner",
            ),
            (&stopped, flow_changed(FIX, 2), "flow `fix` has no step 2"),
            (
                &stopped,
                retried(),
                "the retry of work `w1` at its round limit names no limit",
            ),
            (&ended_work, ended_by_owner(), "work `w1` has ended"),
            (
                &ready,
                children_ended(),
                "work `w1` waits for no child works",
            ),
            (&ready, child("w2"), "work `w1` lists no more child works"),
            (&nothing, child("w2"), "work `w1` lists no more child works"),
            (&asks, child("w2"), "work `w1` lists no more child works"),
            (&served, child("w3"), "work `w1` lists no more child works"),
            (&ended_work, harness_changed("kilo"), "work `w1` has ended"),
            (
                &ready,
                collected("w2", &[]),
                "work `w1` waits for no child works",
            ),
            // child works that stand alone are never collected
            (
                &served,
                collected("w2", &[]),
                "work `w1` has no child work `w2` to collect",
            ),
            (
                &served,
                lacks_start("w2"),
                "work `w1` has no child work `w2` to collect",
            ),
        ];
        let no_step = "the flow of work `w1` has no step 3";
        for event in [
            ended(3, PASSED),
            unfinished(3, true),
            stopped_at(3),
            consent(3),
        ] {
            cases.push((&ready, event, no_step));
        }
        cases.push((&stopped, back(3), no_step));
        // each event of a work that the log does not file
        for event in [
            ended(0, PASSED),
            started(0, StartReason::FirstRun),
            unfinished(0, true),
            stopped_at(0),
            answered(),
            retried(),
            back(0),
            passed(),
            Event::RemarkSent {
                work: w1(),
                file: file(),
            },
            Event::FilesAttached {
                work: w1(),
                to: file(),
                files: Vec::new(),
            },
            ended_by_owner(),
            cleaned(),
            flow_changed(FIX, 0),
            harness_changed("kilo"),
            consent(0),
            collected("w2", &[]),
        ] {
            cases.push((&nothing, event, "no work `w1`"));
        }
        for (before, event, told) in cases {
            let unknown = Event::RemarkSent {
                work: "w9".into(),
                file: file(),
            };
            let log = [&before[..], &[event, unknown]].concat();
            let state = folded((1..).zip(&log).map(|(record, event)| (record, 0, event)));
            let fault = (before.len() as u64 + 1, told.to_string());
            assert_eq!(state.fault, Some(fault), "{log:?}");
        }
    }

    #[test]
    fn the_flow_changes_only_while_the_work_waits_for_the_owner() {
        let mut events = filed();
        events.push(flow_changed(FIX, 1));
        let state = folded(events.iter().map(|event| (1, 0, event)));
        assert_eq!(state.works[0].flow.name, "build");
        assert!(commands(&state.works[0]).is_empty());

        events[1] = ended(
            0,
            Verdict::FlowProposal {
                report: "steps/proposal.md".into(),
            },
        );
        events.push(flow_changed(FIX, 1));
        let work = fold(&events);
        assert_eq!(work.flow.name, "fix");
        assert_eq!(work.status, Status::Ready { step: 1 });
    }

    #[test]
    fn a_later_project_set_replaces_the_data_whole_and_keeps_the_instructions() {
        let data = |base: &str, forbidden: Vec<String>| {
            Event::ProjectSet(ProjectData {
                project: "client".into(),
                repositories: vec![ProjectRepository {
                    name: "api".into(),
                    address: "github:owner/api".into(),
                    base: base.into(),
                }],
                forbidden,
                ..ProjectData::default()
            })
        };
        let events = [
            data("main", vec!["merge".into()]),
            Event::InstructionsSet {
                project: "client".into(),
                repository: "api".into(),
            },
            data("release", Vec::new()),
        ];
        let state = State::fold(events.iter().map(|e| (0, 0, e)));
        let project = &state.projects["client"];
        assert_eq!(project.repository("api").unwrap().base, "release");
        assert!(project.forbidden.is_empty());
        assert_eq!(project.instructions, ["api"]);
    }

    #[test]
    fn a_work_takes_the_skill_of_its_project_before_the_owners_and_starts_with_the_library() {
        let skill = |project: Option<&str>, skill: &str| Event::SkillAdded {
            project: project.map(str::to_string),
            skill: skill.into(),
        };
        let events = [
            skill(None, "plan"),
            skill(None, "review"),
            skill(Some("client"), "plan"),
        ];
        let state = State::fold(events.iter().map(|e| (0, 0, e)));
        assert_eq!(state.skill_level("client", "plan"), Some(Some("client")));
        assert_eq!(state.skill_level("client", "review"), Some(None));
        assert_eq!(state.skill_level("other", "plan"), Some(None));
        assert_eq!(state.skill_level("client", "fix"), None);
        let library: Vec<_> = state.owner_flows.keys().map(String::as_str).collect();
        assert_eq!(library, ["audit", "build", "fix", "specification"]);
    }

    #[test]
    fn a_project_names_each_forbidden_operation_a_flow_holds_once_in_the_order_of_the_flow() {
        let events = [Event::ProjectSet(ProjectData {
            project: "client".into(),
            forbidden: vec!["merge".into(), "open-pull-request".into(), "merge".into()],
            ..ProjectData::default()
        })];
        let state = State::fold(events.iter().map(|e| (0, 0, e)));
        let project = &state.projects["client"];
        let merging = Flow::parse(
            "flow f\nrounds 1\noperation open-pull-request\noperation wait-for-checks\noperation merge\n",
        )
        .unwrap();
        let waiting = Flow::parse("flow f\nrounds 1\noperation wait-for-merge\n").unwrap();
        assert_eq!(
            project.forbidden_in(&merging),
            [Operation::OpenPullRequest, Operation::Merge]
        );
        assert!(project.forbidden_in(&waiting).is_empty());
    }

    #[test]
    fn a_project_flow_replaces_the_owner_flow_of_the_same_name() {
        let events = [
            Event::FlowAdded {
                project: None,
                text: FLOW.into(),
            },
            Event::FlowAdded {
                project: Some("shop".into()),
                text: "flow build\nrounds 5\nsession Build class=fast\n".into(),
            },
        ];
        let state = State::fold(events.iter().map(|e| (0, 0, e)));
        assert_eq!(state.flow("shop", "build").unwrap().flow.rounds, 5);
        assert_eq!(state.flow("other", "build").unwrap().flow.rounds, 2);
    }

    #[test]
    fn the_files_of_an_unfinished_step_last_until_a_session_of_another_visit_starts() {
        let started = |reason| Event::SessionStarted {
            work: "w1".into(),
            step: 0,
            reason,
            starts: Vec::new(),
            merged: Vec::new(),
            heads: Vec::new(),
        };
        let unfinished = Event::StepUnfinished {
            work: "w1".into(),
            step: 0,
            reason: "gone".into(),
            known: true,
            usage: None,
            stop: None,
            cause: None,
            lost: false,
        };
        let left = |events: &[Event]| {
            fold(events)
                .unfinished_step()
                .map(|(s, v)| (s.to_string(), v))
        };
        let build = |visit| Some(("Build".to_string(), visit));
        let mut events = filed();
        events.push(started(StartReason::FirstRun));
        assert_eq!(left(&events), None);
        events.push(unfinished.clone());
        assert_eq!(left(&events), build(1));
        events.push(started(StartReason::FreshStart));
        assert_eq!(left(&events), build(1), "a fresh start keeps the files");

        let mut passed = events.clone();
        passed.push(ended(0, PASSED));
        assert_eq!(left(&passed), None);

        for _ in 0..2 {
            events.push(unfinished.clone());
            events.push(started(StartReason::FreshStart));
        }
        events.pop();
        assert_eq!(fold(&events).status, stopped(0, StopReason::Unfinished));
        // the owner moves the work on to the first visit of another step
        let mut moved = events.clone();
        moved.push(flow_changed(FLOW, 1));
        assert_eq!(left(&moved), build(1), "no session of Review started");
        moved.push(self::started(1, StartReason::FirstRun));
        assert_eq!(left(&moved), None);
        events.push(retried());
        assert_eq!(
            left(&events),
            build(1),
            "no session of the new visit started"
        );
        events.push(started(StartReason::OwnerCommand));
        assert_eq!(left(&events), None);
        events.push(unfinished);
        assert_eq!(left(&events), build(2));
        events.push(Event::WorkEnded { work: "w1".into() });
        assert_eq!(left(&events), None);
    }
}
