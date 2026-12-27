use serde::{Deserialize, Serialize};

pub use client::{ClassEntry, Keep, RepositoryChoice, RepositorySetting, Request};

// The types of the opening serve both contracts and come from the document of the other one.
mod client {
    typify::import_types!(
        schema = "schemas/client/23.0.json",
        derives = [PartialEq, Eq],
        replace = {
            ConnectionRefusal = crate::ConnectionRefusal,
            FieldProblem = crate::FieldProblem,
            Greeting = crate::Greeting,
            Hello = crate::Hello,
            ProtocolRange = crate::ProtocolRange,
            SelectedVersion = crate::SelectedVersion,
            SentContent = crate::messages::SentContent,
            SentFile = crate::SentFile,
            SpokenRange = crate::SpokenRange,
            Welcome = crate::Welcome,
        },
    );
}

impl Request {
    // the list of files that a request of this kind has, with its name
    pub(crate) fn files(&mut self) -> Option<(&'static str, &mut Vec<SentFile>)> {
        match self {
            Request::AddSkill { files, .. } => Some(("files", files)),
            Request::FileWork { attachments, .. }
            | Request::Answer { attachments, .. }
            | Request::Consent { attachments, .. }
            | Request::Remark { attachments, .. }
            | Request::Back { attachments, .. } => Some(("attachments", attachments)),
            _ => None,
        }
    }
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

// A file that a request carries. The message holds its path and its length, and the content crosses after it on a line
// of its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentFile {
    pub path: String,
    pub(crate) bytes: u64,
    #[serde(skip)]
    pub content: Vec<u8>,
}

impl SentFile {
    pub fn new(path: String, content: Vec<u8>) -> SentFile {
        SentFile {
            path,
            bytes: content.len() as u64,
            content,
        }
    }
}

// the line that carries the content of one file
#[derive(Serialize, Deserialize)]
pub(crate) struct SentContent {
    #[serde(with = "crate::base64_text")]
    pub content: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillView {
    pub skill: String,
    // `None` for the owner's library
    pub project: Option<String>,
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
    FlowAdded {
        flow: String,
    },
    Flow {
        flow: String,
        project: Option<String>,
        text: String,
    },
    SkillAdded {
        skill: String,
    },
    Skills {
        skills: Vec<SkillView>,
    },
    StandingAnswerAdded {
        id: u32,
    },
    StandingAnswers {
        answers: Vec<StandingAnswerView>,
    },
    WorkFiled {
        work: String,
    },
    Work(Box<WorkView>),
    Works {
        works: Vec<WorkLine>,
    },
    Files {
        files: Vec<FileView>,
    },
    Content {
        #[serde(with = "crate::base64_text")]
        content: Vec<u8>,
    },
    Export {
        files: Vec<ExportedFile>,
    },
    Pending {
        decisions: Vec<PendingDecision>,
        harnesses: Vec<HeldHarness>,
    },
    Flows {
        project: Option<String>,
        harness: Option<String>,
        flows: Vec<FlowView>,
    },
    Project(Box<ProjectView>),
    HarnessAdded {
        harness: String,
    },
    Harnesses {
        harnesses: Vec<HarnessView>,
    },
    Harness(Box<HarnessView>),
    // a program that was asked to stop, with the sessions that it waits for
    Stopping {
        sessions: u32,
    },
    Executor(ExecutorView),
    Readiness {
        ready: bool,
        checks: Vec<ReadinessCheck>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutorView {
    // `running`, `draining` or `stopped`
    pub state: String,
    // `None` where no executor runs
    pub version: Option<String>,
    pub stopped_by_owner: bool,
    pub sessions: Vec<ExecutorSession>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutorSession {
    pub work: String,
    pub step: String,
    pub seconds: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadinessCheck {
    pub subject: String,
    // `ok`, `warning` or `failed`
    pub outcome: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessView {
    pub harness: String,
    pub built_in: bool,
    // `ready` or `held`, with the reason of a hold
    pub state: String,
    pub reason: Option<String>,
    // the location named on the machine of the CLI, which the CLI looks up there
    pub program: Option<String>,
    pub session_limit: u32,
    pub session_limit_default: u32,
    pub sessions_running: u32,
    // empty where the sessions run on the default model of the harness
    pub classes: Vec<ClassView>,
    pub versions_run_against: Vec<String>,
    pub version_installed: Option<String>,
    // `None` where the limit state is unknown
    pub limits: Option<LimitsView>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClassView {
    pub class: String,
    pub model: String,
    pub effort: Option<String>,
    pub overridden: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitsView {
    pub read_at: u64,
    pub windows: Vec<crate::LimitWindow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectView {
    pub project: String,
    pub repositories: Vec<ProjectRepositoryView>,
    pub forbidden: Vec<String>,
    pub toolchains: Vec<String>,
    pub host_tools: Vec<String>,
    pub harness: Option<String>,
    pub checking_harness: Option<String>,
    pub default_flow: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRepositoryView {
    pub name: String,
    pub address: String,
    pub base: String,
    // the project has instructions for the repository
    pub instructions: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowView {
    pub flow: String,
    // `owner` or `project`
    pub level: String,
    pub default: bool,
    pub works: u64,
    // `None` below three works, and where no project and harness name whose works count
    pub cost: Option<CostView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostView {
    pub tokens: TokensSpread,
    pub session_seconds: Spread,
    pub work_seconds: Spread,
    pub rounds_back: Spread,
    pub consents_not_passed: Spread,
    pub red_checks: Spread,
    pub merged_without_fix: Spread,
    pub context_at_start: ContextSpread,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spread {
    pub median: u64,
    pub min: u64,
    pub max: u64,
}

// the figures are `None` where no work has a known usage
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokensSpread {
    pub median: Option<u64>,
    pub min: Option<u64>,
    pub max: Option<u64>,
    pub unknown_works: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextSpread {
    pub median: Option<u64>,
    pub min: Option<u64>,
    pub max: Option<u64>,
    pub unknown_sessions: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandingAnswerView {
    pub id: u32,
    pub project: Option<String>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkLine {
    pub work: String,
    pub project: String,
    pub flow: String,
    pub harness: String,
    pub parent: Option<String>,
    pub status: StatusView,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkRepositoryView {
    pub name: String,
    pub writable: bool,
    pub base: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkView {
    pub work: String,
    pub project: String,
    pub flow: String,
    pub harness: String,
    pub earlier: Option<String>,
    pub repositories: Vec<WorkRepositoryView>,
    pub status: StatusView,
    pub rounds_used: u32,
    pub round_limit: u32,
    pub commits: Vec<RepositoryCommit>,
    pub history: Vec<EntryView>,
    pub consent: Option<ConsentView>,
    // what the hosting or the executor did not let the cleanup finish
    pub cleanup_left: Vec<String>,
    pub session: Option<RunningSessionView>,
    pub usage: UsageView,
    pub outcome: OutcomeView,
    // none for a work that writes to no repository
    pub branch: Option<String>,
    pub pull_requests: Vec<PullRequestView>,
    // such as a harness of another version than the adapter or the configuration was run against
    pub warnings: Vec<String>,
}

// The running session of a work: `tokens` is the last running total the engine heard, if any.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningSessionView {
    pub step: String,
    pub visit: u32,
    pub harness: String,
    pub class: String,
    pub reason: String,
    pub seconds: u64,
    pub tokens: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageView {
    pub tokens: u64,
    pub unknown_sessions: u64,
    pub repeated_tokens: u64,
    pub session_seconds: u64,
    pub work_seconds: u64,
    pub tokens_with_children: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutcomeView {
    pub rounds_back: u64,
    pub consents_not_passed: u64,
    pub red_checks: u64,
    pub merged_without_fix: u64,
}

// The record of an ended session; `model`, `tokens` and `context_at_start` are `None` when unknown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionView {
    pub harness: String,
    pub harness_version: Option<String>,
    pub class: String,
    pub model: Option<String>,
    pub reason: String,
    pub seconds: u64,
    pub tokens: Option<u64>,
    pub context_at_start: Option<u64>,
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
    // `resets_at` in seconds since the Unix epoch, as the hosting names it
    WaitingForBudget {
        step: String,
        resets_at: u64,
    },
    WaitingForPlace {
        step: String,
        harness: String,
    },
    // `resets_at` in seconds since the Unix epoch, `None` where the harness did not say when its limit passes
    WaitingForLimit {
        step: String,
        harness: String,
        resets_at: Option<u64>,
    },
    // `reason` is that of the hold, which the owner ends
    WaitingForHarness {
        step: String,
        harness: String,
        reason: String,
    },
    WaitingAnswer {
        step: String,
        questions: Vec<Asked>,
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

// `checks` is `green`, `red` or `unknown`, on the recorded commit of the repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestView {
    pub repository: String,
    pub url: String,
    pub checks: String,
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
        session: Option<SessionView>,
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
        session: Option<SessionView>,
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
    pub deleted_files: Vec<String>,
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
    #[serde(with = "crate::base64_text")]
    pub content: Vec<u8>,
}

// One question of a question result, with the answer the session recommends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asked {
    pub question: String,
    pub recommendation: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingDecision {
    pub project: String,
    pub work: String,
    pub description: String,
    pub commands: Vec<String>,
}

// A harness that waits for the owner, beside the works and whatever their project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldHarness {
    pub harness: String,
    pub description: String,
    pub commands: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_readiness_check_has_the_form_of_part_10() {
        let reply = Response::Ok(Reply::Readiness {
            ready: false,
            checks: vec![ReadinessCheck {
                subject: "gh".into(),
                outcome: "failed".into(),
                description: "not logged in on this machine".into(),
            }],
        });
        assert_eq!(
            serde_json::to_string(&reply).unwrap(),
            r#"{"ok":{"reply":"readiness","ready":false,"checks":[{"subject":"gh","outcome":"failed","description":"not logged in on this machine"}]}}"#
        );
    }
}
