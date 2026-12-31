use serde::{Deserialize, Serialize};

use crate::state::{Cause, StartReason, StopReason};

// A repository of a work, with the address and the base branch it recorded when it was filed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkRepository {
    pub name: String,
    pub writable: bool,
    pub address: String,
    pub base: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRepository {
    pub name: String,
    pub address: String,
    pub base: String,
}

// The data of a project, recorded whole at every change; the order of `repositories` is the project's.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectData {
    pub project: String,
    pub repositories: Vec<ProjectRepository>,
    pub forbidden: Vec<String>,
    pub toolchains: Vec<String>,
    pub host_tools: Vec<String>,
    pub harness: Option<String>,
    pub checking_harness: Option<String>,
    pub default_flow: Option<String>,
}

// What the sessions of a model class run on: the model exactly as the harness takes it, and an effort where one is set.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClassEntry {
    pub model: String,
    pub effort: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedCommit {
    pub repository: String,
    pub commit: String,
}

// A pull request that conflicts with `commit`, the tip of its base branch `base`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conflict {
    pub repository: String,
    pub base: String,
    pub commit: String,
}

// A review on the hosting that requests changes, handed back to the work with its remarks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedReview {
    pub repository: String,
    // the number that the hosting gave it
    pub review: u64,
}

// A pull request of a work, as an operation read it on the hosting.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedPullRequest {
    pub repository: String,
    pub number: u64,
    pub url: String,
    // whoever merged it
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub merged: bool,
    // whether its checks are green, where Wait for checks read a result of them
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub green: Option<bool>,
}

// One window of the limit state of a harness: its share used and its reset time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitWindow {
    pub window: String,
    pub used_percent: u32,
    pub resets_at: u64,
}

// What the adapter reported of a session with its report; a figure it does not know is `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub model: Option<String>,
    // the version the harness gave of itself, where the adapter read one
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_version: Option<String>,
    pub tokens: Option<u64>,
    pub context_at_start: Option<u64>,
    pub limits: Vec<LimitWindow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "kebab-case")]
pub enum Verdict {
    Passed { report: Option<String> },
    NotPassed { report: String },
    Question { questions: Vec<Asked> },
    FlowProposal { report: String },
    ChildWorks { children: Vec<ListedWork> },
}

// One question of a question result, with the answer the session recommends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asked {
    pub question: String,
    pub recommendation: Option<String>,
}

// One entry of a list of child works. The request is that of a work, so it stands as the session wrote it, and what shows
// it to the owner escapes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedWork {
    pub request: String,
    // none: every repository of the parent in the mode the parent holds it
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<ListedRepository>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedRepository {
    pub name: String,
    pub writable: bool,
}

// The questions of one result as one text: one stands as asked, several as numbered lines.
pub fn numbered(questions: &[Asked]) -> String {
    match questions {
        [only] => only.question.clone(),
        several => several
            .iter()
            .enumerate()
            .map(|(index, asked)| format!("{}. {}", index + 1, asked.question))
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

// What became of one command that changes the store. It holds nothing of the texts and the files that the command sent,
// and the sentences of its failure leave out what they quoted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub identity: String,
    // who gave the command
    pub authority: String,
    pub command: String,
    pub target: Option<String>,
    // `Work::precondition` of the work of the command as it arrived, empty for a command on no work
    pub precondition: String,
    pub digest: String,
    // Whether the command is still carried out, as a backup is that goes on beside other records. What became of it comes
    // with `command-ended`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub executing: bool,
    // why the command was refused or failed, or why its outcome is not known; none where it was carried out
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<CommandFailure>,
}

// the code of a command of which nobody knows whether it was carried out
pub const OUTCOME_UNKNOWN: &str = "outcome-unknown";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandFailure {
    pub code: String,
    pub description: String,
    pub retry_safe: bool,
    pub problems: Vec<CommandProblem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandProblem {
    pub code: String,
    pub field: Option<String>,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum Event {
    ProjectSet(ProjectData),
    FlowAdded {
        project: Option<String>,
        text: String,
    },
    // a harness configuration the owner added, kept as the text was added; one of the same name replaces it
    HarnessAdded {
        harness: String,
        text: String,
    },
    // the harness has no working login: no session starts on it until the owner resumes it
    HarnessHeld {
        harness: String,
        reason: String,
    },
    HarnessResumed {
        harness: String,
    },
    // no step starts until the owner resumes factory work
    FactorySuspended,
    FactoryResumed,
    // the owner's session limit of a harness in place of that of its configuration; `None` withdraws it
    HarnessLimitSet {
        harness: String,
        limit: Option<u32>,
    },
    // the owner's entry of the class table of a harness in place of that of its configuration; `None` withdraws it
    HarnessClassSet {
        harness: String,
        class: String,
        entry: Option<ClassEntry>,
    },
    // the owner's default flow, which a work of a project with none runs
    DefaultFlowSet {
        flow: String,
    },
    // the files of the skill rest in the store at its level, written with this record
    SkillAdded {
        project: Option<String>,
        skill: String,
    },
    InstructionsSet {
        project: String,
        repository: String,
    },
    StandingAnswerAdded {
        id: u32,
        project: Option<String>,
        text: String,
    },
    StandingAnswerRemoved {
        id: u32,
    },
    WorkFiled {
        work: String,
        project: String,
        flow: String,
        harness: String,
        // the checking harness of the project when the work was filed
        checking_harness: Option<String>,
        earlier: Option<String>,
        repositories: Vec<WorkRepository>,
        // the toolchains of the project when the work was filed
        toolchains: Vec<String>,
        // the text of each flow that a step of the flow names for its child works, as it was checked with the filing
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        child_flows: Vec<String>,
        // the work whose list this child work comes from, as its next entry
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
    },
    StepEnded {
        work: String,
        step: usize,
        verdict: Verdict,
        files: Vec<String>,
        // the reports of an earlier visit that left the folder
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        removed: Vec<String>,
        commits: Vec<RecordedCommit>,
        // those that an operation which did not pass handed back; they use no round unless red checks stand beside them
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        conflicts: Vec<Conflict>,
        // the requests for changes that an operation which did not pass handed back
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reviews: Vec<RecordedReview>,
        // those the operation found open or merged, the ones it opened or merged itself among them
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pull_requests: Vec<RecordedPullRequest>,
        // the usage the report of the session carried; none for an operation
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<Usage>,
    },
    // recorded when the engine sends the order of a session
    SessionStarted {
        work: String,
        step: usize,
        reason: StartReason,
        // the start commits, which the executor read before the first session of the work
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        starts: Vec<RecordedCommit>,
        // those that the hosting showed merged as it was asked before the session
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        merged: Vec<RecordedPullRequest>,
        // the head of the base branch of each repository closed for the work, read before the first session after its merge
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        heads: Vec<RecordedCommit>,
    },
    // a session ended with no valid result; `known` reasons start the step fresh, unless the owner ended the work first
    StepUnfinished {
        work: String,
        step: usize,
        reason: String,
        known: bool,
        // none where the session never reached its report
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<Usage>,
        // the stop of a session the step cannot start again, in place of `unfinished` and `unknown-end`
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stop: Option<StopReason>,
        // why the harness ended the session, where the work waits for the harness and uses no fresh start
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<Cause>,
        // written by an engine that started again: when the session ended, or whether one ran, it cannot say
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        lost: bool,
    },
    // an operation met a cause outside the change: the work stops for the owner
    StepStopped {
        work: String,
        step: usize,
        reason: StopReason,
        // those it had found open or merged before, the ones it opened or merged itself among them
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pull_requests: Vec<RecordedPullRequest>,
        // the repositories in which a push of that visit passed
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pushed: Vec<String>,
    },
    QuestionAnswered {
        work: String,
        file: String,
    },
    // the owner's four commands at a stop; `rounds` only at the round limit
    WorkRetried {
        work: String,
        rounds: Option<u32>,
        // the round limit from then on, at that stop alone
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    WorkSentBack {
        work: String,
        to: usize,
        remark: String,
    },
    StepPassedByOwner {
        work: String,
    },
    // a remark the owner sent to the work: a file for the next session, which moves nothing
    RemarkSent {
        work: String,
        file: String,
    },
    // the files the owner attached to `to`, the request, an answer or a remark, in the same record
    FilesAttached {
        work: String,
        to: String,
        files: Vec<String>,
    },
    // the owner ended the work; where it waited for its child works, the record brings the list of `ChildrenEnded` too
    WorkEnded {
        work: String,
    },
    // The built-in cleanup of an ended work ran; `left` says what stayed and why. The files of the work are apart: while
    // `files_stayed` says why the executor has not removed them, it is asked again, and the event comes once more.
    WorkCleanedUp {
        work: String,
        left: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        files_stayed: Option<String>,
    },
    // the owner changed the flow of a waiting work; it goes on at `at` of the new flow
    FlowChanged {
        work: String,
        flow: String,
        at: usize,
        // as with a filing, those of the new flow
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        child_flows: Vec<String>,
    },
    // The owner gave a waiting work a repository. One that it held read-only it writes to from then on, at the start commit
    // that it has. `place` is the one among the repositories of the work.
    RepositoryGiven {
        work: String,
        repository: WorkRepository,
        place: usize,
    },
    // The commits of a child work that walked to its end are those of the work, its parent, from now on: one in each
    // repository in which it committed something. The executor brought them before this record.
    ChildCollected {
        work: String,
        child: String,
        commits: Vec<RecordedCommit>,
    },
    // every child work of the work has ended, and it goes on; the record brings the list of how each one ended
    ChildrenEnded {
        work: String,
    },
    // the owner put every step of the work on this harness, the checking ones too
    HarnessChanged {
        work: String,
        harness: String,
    },
    ConsentGiven {
        work: String,
        step: usize,
        passed: bool,
        remark: Option<String>,
        // the numbers of the entries of the list of child works that the owner struck, counted from 1, in order
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        struck: Vec<u32>,
    },
    // The store is a restored backup from this record on. Its fields are what the marker of the restore said, and the
    // highest number of a work that is known from before the restore, 0 where none is.
    Restored {
        // when the backup was restored, in seconds since the Unix epoch
        at: u64,
        // the path of the backup
        file: String,
        last_work: u64,
    },
    // in the record of the change that the command made, or in one of its own where it changed nothing
    CommandReceived(Receipt),
    // what became of a command whose receipt said that it is still carried out
    CommandEnded {
        identity: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<CommandFailure>,
    },
    // A backup is complete at its path. It does not hold this event.
    BackupMade {
        // the time up to which it holds the store, as its manifest writes it
        at: String,
    },
}
