use std::fs::File;
use std::io::{self, Read};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

pub use client::{
    Asked, ChildView, ClassEntry, ClassView, ConsentView, ContextSpread, CostView, EngineView,
    EntryView, ExecutorSession, ExecutorView, FileView, FlowView, HarnessView, HeldHarness,
    InterruptedSession, Keep, LimitWindowView, LimitsView, ListedWorkView, OutcomeView,
    PendingDecision, ProjectRepositoryView, PullRequestView, ReadinessCheck, ReceiptView, Reply,
    ReportView, RepositoryChoice, RepositorySetting, Request, RequestRefusal, Response,
    RunningSessionView, SentRequest, SessionView, SkillView, Spread, StandingAnswerView,
    StatusView, TokensSpread, UsageView, WorkLine, WorkRepositoryView,
};

// The types of the opening, a failure and a commit serve both contracts and come from the document of the other one. The
// words stay text: the document holds them where they come in, and a test of the engine those that go out.
mod client {
    typify::import_types!(
        schema = "schemas/client/23.1.json",
        derives = [PartialEq, Eq],
        replace = {
            Bytes = crate::Bytes,
            ChecksOutcome = ::std::string::String,
            ClassName = ::std::string::String,
            CommandName = ::std::string::String,
            ConnectionRefusal = crate::ConnectionRefusal,
            EngineState = ::std::string::String,
            ExecutorState = ::std::string::String,
            ExportedContent = crate::messages::SentContent,
            ExportedFile = crate::SentFile,
            Failure = crate::Failure,
            FieldProblem = crate::FieldProblem,
            FlowLevel = ::std::string::String,
            Greeting = crate::Greeting,
            HarnessState = ::std::string::String,
            Hello = crate::Hello,
            ProtocolRange = crate::ProtocolRange,
            ReadinessOutcome = ::std::string::String,
            ReceiptState = ::std::string::String,
            RepositoryCommit = crate::RepositoryCommit,
            SelectedVersion = crate::SelectedVersion,
            SentContent = crate::messages::SentContent,
            SentFile = crate::SentFile,
            SpokenRange = crate::SpokenRange,
            StartReason = ::std::string::String,
            StopName = ::std::string::String,
            VerdictName = ::std::string::String,
            Welcome = crate::Welcome,
            WorkOutcome = ::std::string::String,
        },
    );
}

impl Request {
    // Whether it is a command that changes the store: it alone has an identity, and the engine keeps its receipt.
    pub fn changes_store(&self) -> bool {
        match self {
            Request::AddProject { .. }
            | Request::SetRepository { .. }
            | Request::SetRepositoryOrder { .. }
            | Request::SetForbidden { .. }
            | Request::SetToolchains { .. }
            | Request::SetHostTools { .. }
            | Request::SetHarness { .. }
            | Request::SetDefaultFlow { .. }
            | Request::AddFlow { .. }
            | Request::SetOwnerDefaultFlow { .. }
            | Request::AddSkill { .. }
            | Request::SetInstructions { .. }
            | Request::AddStandingAnswer { .. }
            | Request::RemoveStandingAnswer { .. }
            | Request::FileWork { .. }
            | Request::Answer { .. }
            | Request::Consent { .. }
            | Request::Remark { .. }
            | Request::Retry { .. }
            | Request::Back { .. }
            | Request::Pass { .. }
            | Request::End { .. }
            | Request::ChangeFlow { .. }
            | Request::GiveRepository { .. }
            | Request::ChangeHarness { .. }
            | Request::AddHarness { .. }
            | Request::ResumeHarness { .. }
            | Request::SetHarnessLimit { .. }
            | Request::SetHarnessClass { .. }
            | Request::Suspend
            | Request::Resume
            | Request::Backup { .. } => true,
            Request::ShowProject { .. }
            | Request::ShowFlow { .. }
            | Request::ListSkills { .. }
            | Request::ListStandingAnswers { .. }
            | Request::ShowWork { .. }
            | Request::ListWorks { .. }
            | Request::ListFiles { .. }
            | Request::ReadFile { .. }
            | Request::UnfinishedFiles { .. }
            | Request::ExportWork { .. }
            | Request::Pending { .. }
            | Request::ListFlows { .. }
            | Request::ListHarnesses
            | Request::ShowHarness { .. }
            | Request::ShowReceipt { .. }
            | Request::StopEngine
            | Request::InterruptSessions
            | Request::ShowEngine
            | Request::NameHarnessProgram { .. }
            | Request::CheckReadiness
            | Request::StopExecutor
            | Request::ShowExecutor
            | Request::ResumeExecutor => false,
        }
    }

    // its text in this field, or `None` where it has no such field
    pub fn text(&self, field: &str) -> Option<String> {
        let request = serde_json::to_value(self).expect("a request is JSON");
        request[field].as_str().map(str::to_string)
    }

    // What the receipt of a command says that it acts on: the work, else the project, else the harness.
    pub fn target(&self) -> Option<String> {
        ["work", "project", "harness"]
            .into_iter()
            .find_map(|field| self.text(field))
    }
}

// the failure of a request that tells nothing of a receipt
impl From<crate::Failure> for RequestRefusal {
    fn from(failure: crate::Failure) -> RequestRefusal {
        RequestRefusal {
            code: failure.code,
            description: failure.description,
            retry_safe: failure.retry_safe,
            problems: failure.problems,
            state: None,
        }
    }
}

impl SentRequest {
    // a request of a client, with a new identity and the time where it is a command that changes the store
    pub fn new(request: Request) -> io::Result<SentRequest> {
        let (mut identity, mut sent_at) = (None, None);
        if request.changes_store() {
            let mut random = [0; 16];
            File::open("/dev/urandom")?.read_exact(&mut random)?;
            identity = Some(format!("{:032x}", u128::from_ne_bytes(random)));
            let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
            sent_at = Some(utc(now.map_err(io::Error::other)?.as_secs()));
        }
        Ok(SentRequest {
            identity,
            sent_at,
            request,
        })
    }
}

// A file that a request, an order, a report or the reply `export` carries. The message holds its path and its length, and
// the content crosses after it on a line of its own.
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

// a content that stays in its message
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bytes(#[serde(with = "crate::base64_text")] pub Vec<u8>);

// A time as the client contract writes it, `YYYY-MM-DDTHH:MM:SSZ`, from the seconds since the Unix epoch, by the civil
// calendar of Howard Hinnant.
pub fn utc(seconds: u64) -> String {
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    use super::utc;

    #[test]
    fn a_time_is_written_in_utc() {
        assert_eq!(utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(utc(1_796_114_412), "2026-12-01T08:40:12Z");
    }
}
