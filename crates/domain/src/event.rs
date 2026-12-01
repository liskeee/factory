use serde::{Deserialize, Serialize};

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
        commits: Vec<RecordedCommit>,
    },
    StepUnfinished {
        work: String,
        step: usize,
        fresh_starts: u32,
        reason: String,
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
    ConsentGiven {
        work: String,
        step: usize,
        passed: bool,
        remark: Option<String>,
    },
}
