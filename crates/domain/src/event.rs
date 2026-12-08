use serde::{Deserialize, Serialize};

use crate::state::{StartReason, StopReason};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkRepository {
    pub name: String,
    pub writable: bool,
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "kebab-case")]
pub enum Verdict {
    Passed,
    NotPassed {
        report: Option<String>,
    },
    Question {
        question: String,
        recommendation: Option<String>,
    },
    FlowProposal {
        report: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum Event {
    ProjectAdded {
        project: String,
        repositories: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        forbidden: Vec<String>,
    },
    FlowAdded {
        project: Option<String>,
        text: String,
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
        earlier: Option<String>,
        repositories: Vec<WorkRepository>,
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
        // an operation that did not pass for a conflict alone, which uses no round
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        conflicts: Vec<Conflict>,
    },
    // recorded when the engine sends the order of a session
    SessionStarted {
        work: String,
        step: usize,
        reason: StartReason,
    },
    // a session ended with no valid result; `known` reasons start the step fresh
    StepUnfinished {
        work: String,
        step: usize,
        reason: String,
        known: bool,
    },
    // an operation met a cause outside the change: the work stops for the owner
    StepStopped {
        work: String,
        step: usize,
        reason: StopReason,
    },
    QuestionAnswered {
        work: String,
        file: String,
    },
    // the owner's four commands at a stop; `rounds` only at the round limit
    WorkRetried {
        work: String,
        rounds: Option<u32>,
    },
    WorkSentBack {
        work: String,
        to: usize,
        remark: String,
    },
    StepPassedByOwner {
        work: String,
    },
    WorkEnded {
        work: String,
    },
    // the built-in cleanup of an ended work ran; `left` says what stayed and why
    WorkCleanedUp {
        work: String,
        left: Vec<String>,
    },
    // the owner changed the flow of a waiting work; it goes on at `at` of the new flow
    FlowChanged {
        work: String,
        flow: String,
        at: usize,
    },
    ConsentGiven {
        work: String,
        step: usize,
        passed: bool,
        remark: Option<String>,
    },
}
