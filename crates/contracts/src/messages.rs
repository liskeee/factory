use serde::{Deserialize, Serialize};

pub const PROTOCOL_MIN: u32 = 5;
pub const PROTOCOL_MAX: u32 = 5;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtocolRange {
    pub min: u32,
    pub max: u32,
}

impl ProtocolRange {
    pub fn supported() -> ProtocolRange {
        ProtocolRange {
            min: PROTOCOL_MIN,
            max: PROTOCOL_MAX,
        }
    }

    pub fn select(&self, other: &ProtocolRange) -> Option<u32> {
        let highest = self.max.min(other.max);
        (highest >= self.min.max(other.min)).then_some(highest)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub component: String,
    pub version: String,
    pub protocol: ProtocolRange,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Greeting {
    Welcome {
        engine_version: String,
        protocol: u32,
    },
    Refused(Failure),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryChoice {
    pub name: String,
    pub writable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Keep {
    Project,
    All,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Request {
    AddProject {
        project: String,
        repositories: Vec<String>,
        #[serde(default)]
        forbidden: Vec<String>,
    },
    AddFlow {
        project: Option<String>,
        text: String,
    },
    SetInstructions {
        project: String,
        repository: String,
        text: String,
    },
    AddStandingAnswer {
        project: Option<String>,
        text: String,
    },
    ListStandingAnswers {
        project: Option<String>,
    },
    RemoveStandingAnswer {
        id: u32,
    },
    FileWork {
        project: String,
        flow: String,
        harness: String,
        earlier: Option<String>,
        repositories: Vec<RepositoryChoice>,
        request: String,
    },
    ShowWork {
        work: String,
    },
    ListFiles {
        work: String,
    },
    ReadFile {
        work: String,
        path: String,
        step: Option<String>,
        visit: Option<u32>,
    },
    ExportWork {
        work: String,
    },
    Answer {
        work: String,
        text: String,
        keep: Option<Keep>,
    },
    Consent {
        work: String,
        passed: bool,
        remark: Option<String>,
    },
    Retry {
        work: String,
        rounds: Option<u32>,
    },
    Back {
        work: String,
        to: String,
        remark: String,
    },
    Pass {
        work: String,
    },
    End {
        work: String,
    },
    ChangeFlow {
        work: String,
        flow: String,
        at: Option<String>,
    },
    Pending {
        project: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Response {
    Ok(Reply),
    Refused(Failure),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub code: String,
    pub description: String,
    pub retry_safe: bool,
    pub problems: Vec<FieldProblem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldProblem {
    pub code: String,
    pub field: Option<String>,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "kebab-case")]
pub enum Reply {
    Done,
    FlowAdded { flow: String },
    StandingAnswerAdded { id: u32 },
    StandingAnswers { answers: Vec<StandingAnswerView> },
    WorkFiled { work: String },
    Work(Box<WorkView>),
    Files { files: Vec<FileView> },
    Content { content: Vec<u8> },
    Export { files: Vec<ExportedFile> },
    Pending { decisions: Vec<PendingDecision> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandingAnswerView {
    pub id: u32,
    pub project: Option<String>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkView {
    pub work: String,
    pub project: String,
    pub flow: String,
    pub harness: String,
    pub earlier: Option<String>,
    pub repositories: Vec<RepositoryChoice>,
    pub status: StatusView,
    pub rounds_used: u32,
    pub round_limit: u32,
    pub commits: Vec<RepositoryCommit>,
    pub history: Vec<EntryView>,
    pub consent: Option<ConsentView>,
    // what the hosting or the executor did not let the cleanup finish
    pub cleanup_left: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum StatusView {
    Running {
        step: String,
    },
    WaitingForExecutor {
        step: String,
        reason: String,
    },
    WaitingAnswer {
        step: String,
        question: String,
        recommendation: Option<String>,
    },
    WaitingConsent {
        step: String,
    },
    // `proposal` is the report of the step, in the work folder
    WaitingProposal {
        step: String,
        proposal: String,
    },
    Stopped {
        step: String,
        stop: String,
        reason: String,
        commands: Vec<String>,
    },
    // `walked` or `cancelled`; `cleaned` once the built-in cleanup ran
    Ended {
        outcome: String,
        cleaned: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryCommit {
    pub repository: String,
    pub commit: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "entry", rename_all = "kebab-case")]
pub enum EntryView {
    Step {
        step: String,
        visit: u32,
        verdict: String,
        report: Option<String>,
        files: Vec<String>,
        commits: Vec<RepositoryCommit>,
    },
    Consent {
        step: String,
        passed: bool,
        remark: Option<String>,
    },
    Answer {
        file: String,
    },
    Unfinished {
        step: String,
        visit: u32,
        description: String,
    },
    Remark {
        file: String,
    },
    Stop {
        step: String,
        stop: String,
        reason: String,
    },
    Command {
        command: String,
        step: String,
        description: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsentView {
    pub step: String,
    pub walked: Vec<EntryView>,
    pub last_reports: Vec<ReportView>,
    pub checking_step_before: bool,
    pub rounds_used: u32,
    pub round_limit: u32,
    pub rounds_used_by: Vec<ReportView>,
    pub changed_files: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportView {
    pub step: String,
    pub visit: u32,
    pub report: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileView {
    pub path: String,
    pub changed_by: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportedFile {
    pub path: String,
    pub content: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingDecision {
    pub project: String,
    pub work: String,
    pub description: String,
    pub commands: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_the_highest_version_both_sides_support() {
        let engine = ProtocolRange { min: 2, max: 5 };
        assert_eq!(engine.select(&ProtocolRange { min: 1, max: 3 }), Some(3));
        assert_eq!(engine.select(&ProtocolRange { min: 6, max: 7 }), None);
    }

    #[test]
    fn rejects_an_unknown_command_and_an_unknown_field() {
        let unknown_command = r#"{"command":"delete-work","work":"w1"}"#;
        assert!(serde_json::from_str::<Request>(unknown_command).is_err());
        let unknown_field = r#"{"command":"show-work","work":"w1","force":true}"#;
        assert!(serde_json::from_str::<Request>(unknown_field).is_err());
    }
}
