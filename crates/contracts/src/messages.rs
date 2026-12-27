use serde::{Deserialize, Serialize};

pub use client::{
    Asked, ClassEntry, ClassView, ConsentView, ContextSpread, CostView, EntryView, ExecutorSession,
    ExecutorView, Failure, FileView, FlowView, HarnessView, HeldHarness, Keep, LimitWindowView,
    LimitsView, OutcomeView, PendingDecision, ProjectRepositoryView, PullRequestView,
    ReadinessCheck, Reply, ReportView, RepositoryChoice, RepositoryCommit, RepositorySetting,
    Request, Response, RunningSessionView, SessionView, SkillView, Spread, StandingAnswerView,
    StatusView, TokensSpread, UsageView, WorkLine, WorkRepositoryView,
};

// The types of the opening serve both contracts and come from the document of the other one. The words stay text: the
// document holds them where they come in, and a test of the engine those that go out.
mod client {
    typify::import_types!(
        schema = "schemas/client/23.0.json",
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
            FieldProblem = crate::FieldProblem,
            FlowLevel = ::std::string::String,
            Greeting = crate::Greeting,
            HarnessState = ::std::string::String,
            Hello = crate::Hello,
            ProtocolRange = crate::ProtocolRange,
            ReadinessOutcome = ::std::string::String,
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

// A file that a request or the reply `export` carries. The message holds its path and its length, and the content
// crosses after it on a line of its own.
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

// the content of the one file that a message is about, which stays inside it
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bytes(#[serde(with = "crate::base64_text")] pub Vec<u8>);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldProblem {
    pub code: String,
    pub field: Option<String>,
    pub description: String,
}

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
