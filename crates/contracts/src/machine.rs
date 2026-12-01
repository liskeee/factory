use serde::{Deserialize, Serialize};

use crate::messages::{Failure, ProtocolRange, RepositoryCommit};

pub const MACHINE_PROTOCOL_MIN: u32 = 4;
pub const MACHINE_PROTOCOL_MAX: u32 = 4;
pub const FILE_LIMIT: u64 = 20_000_000;
pub const FOLDER_LIMIT: u64 = 200_000_000;

pub fn escaped(text: &str) -> String {
    text.chars()
        .map(|character| match character.is_control() {
            true => character.escape_unicode().to_string(),
            false => character.to_string(),
        })
        .collect()
}

pub fn escaped_lines(text: &str) -> String {
    text.split('\n').map(escaped).collect::<Vec<_>>().join("\n")
}

pub fn machine_protocol() -> ProtocolRange {
    ProtocolRange {
        min: MACHINE_PROTOCOL_MIN,
        max: MACHINE_PROTOCOL_MAX,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MachineGreeting {
    Welcome {
        executor_version: String,
        protocol: u32,
    },
    Refused(Failure),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "order", rename_all = "kebab-case")]
pub enum Order {
    RunSession(Box<SessionOrder>),
    PushBranch(PushOrder),
    EndWork(EndOrder),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PushOrder {
    pub work: String,
    pub repository: String,
    pub commit: String,
    pub slug: String,
    pub branch: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "push", rename_all = "kebab-case", deny_unknown_fields)]
pub enum PushReport {
    Pushed,
    Rejected { reason: String },
    Failed { reason: String },
    Refused { failure: Failure },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EndOrder {
    pub work: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "end", rename_all = "kebab-case", deny_unknown_fields)]
pub enum EndReport {
    Removed,
    Refused { failure: Failure },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionOrder {
    pub work: String,
    pub step: String,
    pub round: u32,
    pub harness: String,
    pub class: String,
    pub skill: Option<String>,
    pub skills: Vec<FolderFile>,
    pub request: String,
    pub start: SessionStart,
    // why the visit of the step began, and each question of that visit with its answer, in order
    pub reason: Option<String>,
    pub answered: Vec<String>,
    pub repositories: Vec<RepositoryAtStep>,
    pub folder: Vec<FolderFile>,
    pub standing_answers: String,
    pub instructions: Vec<FolderFile>,
    pub earlier: Vec<FolderFile>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionUsage {
    pub tokens: Option<u64>,
    // the input tokens of the first model call of the main conversation, cache included
    pub context_at_start: Option<u64>,
    pub model: Option<String>,
    pub seconds: u64,
    pub limits: Vec<LimitWindow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitWindow {
    pub window: String,
    pub used_percent: u32,
    pub resets_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "start", rename_all = "kebab-case", deny_unknown_fields)]
pub enum SessionStart {
    First,
    Fresh { interrupted: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryAtStep {
    pub name: String,
    pub writable: bool,
    pub commit: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FolderFile {
    pub path: String,
    pub content: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "session", rename_all = "kebab-case", deny_unknown_fields)]
pub enum SessionReport {
    HandedOver {
        result: Vec<u8>,
        files: Vec<FolderFile>,
        commits: Vec<RepositoryCommit>,
        usage: SessionUsage,
    },
    Unfinished {
        reason: String,
        known: bool,
        usage: SessionUsage,
    },
    Refused {
        failure: Failure,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_order_with_an_unknown_field_is_rejected() {
        let order = r#"{"order":"run-session","work":"w1","step":"Build","round":1,"harness":"stand-in","class":"fast","skill":null,"skills":[],"request":"","start":{"start":"first"},"reason":null,"answered":[],"repositories":[],"folder":[],"standing_answers":"","instructions":[],"earlier":[]}"#;
        assert!(serde_json::from_str::<Order>(order).is_ok());
        let unknown = order.replace(r#""round":1"#, r#""round":1,"login":"any""#);
        assert!(serde_json::from_str::<Order>(&unknown).is_err());
    }

    #[test]
    fn session_text_is_shown_only_escaped() {
        let forged = "steps/a\n\u{1b}[31mforged\u{7}";
        let shown = escaped(forged);
        assert_eq!(shown, "steps/a\\u{a}\\u{1b}[31mforged\\u{7}");
        assert!(!shown.chars().any(char::is_control));
        assert_eq!(escaped_lines("one\ntwo\u{1b}"), "one\ntwo\\u{1b}");
    }
}
