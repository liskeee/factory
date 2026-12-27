use serde::{Deserialize, Serialize};

use crate::messages::{Asked, Failure, RepositoryCommit};

// The opening of a connection has one form in both contracts, but for the `refuses_work` of the Machine contract, which a
// welcome of the client contract leaves out. So its types serve both.
typify::import_types!(
    schema = "schemas/machine/20.0.json",
    derives = [PartialEq, Eq],
    replace = { FieldProblem = crate::FieldProblem },
);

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

pub const STEPS_PART: &str = "steps/";

// The result file of a session step, in the one form the executor checks and the engine reads.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "verdict", rename_all = "kebab-case")]
pub enum StepResult {
    Passed {
        report: Option<String>,
    },
    NotPassed {
        report: String,
    },
    Question {
        #[serde(deserialize_with = "one_or_more")]
        questions: Vec<Asked>,
    },
    FlowProposal {
        report: String,
    },
}

fn one_or_more<'de, D: serde::Deserializer<'de>>(reader: D) -> Result<Vec<Asked>, D::Error> {
    // serde reads a question out of a list of its fields too, and a form with a flattened field out of an object alone
    #[derive(Deserialize)]
    #[serde(expecting = "a map")]
    struct Object {
        #[serde(flatten)]
        asked: Asked,
    }
    let questions = Vec::<Object>::deserialize(reader)?;
    match questions.is_empty() {
        true => Err(serde::de::Error::invalid_length(
            0,
            &"one or more questions",
        )),
        false => Ok(questions.into_iter().map(|object| object.asked).collect()),
    }
}

impl StepResult {
    pub fn read(result: &[u8]) -> Result<StepResult, String> {
        // the file holds one object, and serde reads the form out of a list of its fields too
        serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(result)
            .and_then(|_| serde_json::from_slice(result))
            .map_err(|error| escaped(&error.to_string()))
    }

    pub fn report(&self) -> Option<&str> {
        match self {
            StepResult::Passed { report } => report.as_deref(),
            StepResult::NotPassed { report } | StepResult::FlowProposal { report } => Some(report),
            StepResult::Question { .. } => None,
        }
    }
}

// What makes a result file bad at the handover, given the files of steps the folder holds then.
pub fn result_fault(result: &[u8], files_of_steps: &[String]) -> Option<String> {
    let problem = match StepResult::read(result) {
        Ok(result) => {
            let report = result.report()?;
            if files_of_steps.iter().any(|file| file == report) {
                return None;
            }
            format!("the report `{}` is not a file of steps", escaped(report))
        }
        Err(problem) => problem,
    };
    Some(format!("the result file is not valid: {problem}"))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "order", rename_all = "kebab-case")]
pub enum Order {
    PrepareWork(PrepareOrder),
    RunSession(Box<SessionOrder>),
    PushBranch(PushOrder),
    EndWork(EndOrder),
    // answered at once, also while a session runs
    ReadUnfinished(UnfinishedOrder),
}

impl Order {
    // Whether an executor that drains or that the owner stopped does not take it. The cleanup of an ended work and a look
    // at the files of an unfinished step are no new work.
    pub fn is_new_work(&self) -> bool {
        !matches!(self, Order::EndWork(_) | Order::ReadUnfinished(_))
    }
}

// The files of steps an unfinished step left in the work folder on the executor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnfinishedOrder {
    pub work: String,
    // as in the order of a session: files that another session left are not those of the unfinished step
    pub sessions: Vec<u64>,
    // the one file whose content is asked for
    pub path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "unfinished", rename_all = "kebab-case", deny_unknown_fields)]
pub enum UnfinishedReport {
    // `asked` is the file of the order, `None` where the folder does not hold it
    Found {
        files: Vec<String>,
        asked: Option<FolderFile>,
    },
    Refused {
        failure: Failure,
    },
}

// Before every session: the checks of its harness and of the machine, and the refresh of the mirrors of the work.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrepareOrder {
    pub work: String,
    pub harness: String,
    // as in the order of the session
    pub configuration: Option<String>,
    pub repositories: Vec<RepositoryToPrepare>,
    pub toolchains: Vec<String>,
    pub host_tools: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryToPrepare {
    pub name: String,
    pub address: String,
    // the base branch whose head is asked for; none once the work has its start commit
    pub base: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "prepare", rename_all = "kebab-case", deny_unknown_fields)]
pub enum PrepareReport {
    // the head of each base branch that the order names, in its refreshed mirror
    Prepared { heads: Vec<RepositoryCommit> },
    Stopped { stop: MachineStop },
    // a refresh that failed for a transient cause, ordered again after an interval
    Failed { reason: String },
    // the login of the harness is not there to start a session on, so the harness is held
    Held { reason: String },
    Refused { failure: Failure },
}

// A cause on the machine of the executor that stops the work for the owner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "stop", rename_all = "kebab-case", deny_unknown_fields)]
pub enum MachineStop {
    NoCommitIdentity,
    ToolchainInstallFailed { toolchain: String, cause: String },
    HostToolMissing { tool: String },
    HostingRefused { cause: String },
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
    pub visit: u32,
    // the time of each start of a session of the work in seconds since the Unix epoch, this one last: after a restore
    // the machine may hold what a session left that the store does not know
    pub sessions: Vec<u64>,
    pub harness: String,
    // the text of a configuration the owner added; none for a harness built into the factory
    pub configuration: Option<String>,
    // what the class of the step means on the harness, as the engine resolved it; none: the default of the harness
    pub model: Option<String>,
    pub effort: Option<String>,
    pub note: Option<String>,
    pub skill: Option<String>,
    pub skills: Vec<FolderFile>,
    pub request: String,
    pub start: SessionStart,
    // the work branch, `factory/<instance>/<work>`, which the engine forms and the executor never does
    pub branch: String,
    // the toolchains of the work, in the order of PATH
    pub toolchains: Vec<String>,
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
    pub harness_version: Option<String>,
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
    // `github:<owner>/<repository>`, which names the mirror on the machine
    pub address: String,
    // the start commit of the work in the repository
    pub start: String,
    // the commit recorded at the last handover
    pub commit: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FolderFile {
    pub path: String,
    #[serde(with = "crate::base64_text")]
    pub content: Vec<u8>,
}

// The running total of tokens of a session, sent between the order and the report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub tokens: u64,
}

// A line the executor writes on the connection of a session order: progress, then one report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SessionMessage {
    Report(SessionReport),
    Progress(Progress),
}

// Why a harness cut its session, where the work waits for the harness and the step uses no fresh start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cause", rename_all = "kebab-case", deny_unknown_fields)]
pub enum SessionCause {
    // its limit is spent; `resets_at` in seconds since the Unix epoch, where the harness gave it
    Limit { resets_at: Option<u64> },
    // it has no working login on this machine
    Login,
}

// The code of a refusal where the executor could not confirm that what an order started has ended: it takes no
// more work and stops.
pub const UNRESOLVED_EXECUTION: &str = "unresolved-execution";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "session", rename_all = "kebab-case", deny_unknown_fields)]
pub enum SessionReport {
    HandedOver {
        #[serde(with = "crate::base64_text")]
        result: Vec<u8>,
        files: Vec<FolderFile>,
        // the files of steps the order carried that the session deleted
        removed: Vec<String>,
        commits: Vec<RepositoryCommit>,
        usage: SessionUsage,
    },
    // a harness killed from outside the factory has no `known` reason: `reason` is then the name of the signal
    // and the end of the harness's log, where it has one
    Unfinished {
        reason: String,
        known: bool,
        cause: Option<SessionCause>,
        usage: SessionUsage,
    },
    // a call of the question tool the adapter cannot read: the work stops for the owner
    UnreadableQuestion {
        problem: String,
        usage: SessionUsage,
    },
    Refused {
        failure: Failure,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION_ORDER: &str = r#"{"order":"run-session","work":"w1","step":"Build","visit":1,"sessions":[7],"harness":"codex","configuration":null,"model":"gpt-6-luna","effort":"low","note":null,"skill":null,"skills":[],"request":"","start":{"start":"first"},"branch":"factory/main/w1","toolchains":[],"reason":null,"answered":[],"repositories":[],"folder":[],"standing_answers":"","instructions":[],"earlier":[]}"#;

    #[test]
    fn an_order_with_an_unknown_field_is_rejected() {
        assert!(serde_json::from_str::<Order>(SESSION_ORDER).is_ok());
        let unknown = SESSION_ORDER.replace(r#""visit":1"#, r#""visit":1,"login":"any""#);
        assert!(serde_json::from_str::<Order>(&unknown).is_err());
    }

    #[test]
    fn the_order_of_a_session_carries_the_model_and_the_effort_where_it_has_them_and_no_class() {
        let both = r#""model":"gpt-6-luna","effort":"low""#;
        for fields in [
            both,
            r#""model":"gpt-6-luna","effort":null"#,
            r#""model":null,"effort":null"#,
        ] {
            let order = SESSION_ORDER.replace(both, fields);
            let read: Order = serde_json::from_str(&order).unwrap();
            assert_eq!(serde_json::to_string(&read).unwrap(), order);
        }
        let class = SESSION_ORDER.replace(both, &format!(r#""class":"fast",{both}"#));
        assert!(serde_json::from_str::<Order>(&class).is_err());
    }

    #[test]
    fn a_preparation_names_the_harness_and_the_configuration_of_an_added_one() {
        let order = r#"{"order":"prepare-work","work":"w1","harness":"kilo","configuration":"{}","repositories":[],"toolchains":[],"host_tools":[]}"#;
        let read: Order = serde_json::from_str(order).unwrap();
        assert_eq!(serde_json::to_string(&read).unwrap(), order);
        for refused in [
            order.replace(r#""harness":"kilo","#, ""),
            order.replace(r#""work":"w1""#, r#""work":"w1","class":"fast""#),
        ] {
            assert!(
                serde_json::from_str::<Order>(&refused).is_err(),
                "{refused}"
            );
        }
    }

    #[test]
    fn bytes_cross_as_base64_text_with_padding() {
        let file = FolderFile {
            path: "steps/plan.md".into(),
            content: b"plan\n\xff".to_vec(),
        };
        let text = r#"{"path":"steps/plan.md","content":"cGxhbgr/"}"#;
        assert_eq!(serde_json::to_string(&file).unwrap(), text);
        assert_eq!(serde_json::from_str::<FolderFile>(text).unwrap(), file);
        for bad in [r#""cGxhbg""#, r#""cGxhbgr_""#, "[112]"] {
            let text = format!(r#"{{"path":"steps/plan.md","content":{bad}}}"#);
            assert!(serde_json::from_str::<FolderFile>(&text).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_stop_of_the_machine_names_its_cause() {
        let report: PrepareReport = serde_json::from_str(
            r#"{"prepare":"stopped","stop":{"stop":"host-tool-missing","tool":"python3"}}"#,
        )
        .unwrap();
        assert_eq!(
            report,
            PrepareReport::Stopped {
                stop: MachineStop::HostToolMissing {
                    tool: "python3".into()
                }
            }
        );
    }

    #[test]
    fn a_result_is_bad_when_it_is_no_result_or_names_a_report_outside_the_files_of_steps() {
        let files = ["steps/review.md".to_string()];
        let fault = |result: &str| result_fault(result.as_bytes(), &files);
        assert_eq!(fault(r#"{"verdict":"passed"}"#), None);
        for verdict in ["passed", "not-passed", "flow-proposal"] {
            let naming = |report: &str| format!(r#"{{"verdict":"{verdict}","report":"{report}"}}"#);
            let read = StepResult::read(naming("steps/review.md").as_bytes()).unwrap();
            assert_eq!(read.report(), Some("steps/review.md"), "{verdict}");
            assert_eq!(fault(&naming("steps/review.md")), None);
            for report in ["factory/request.md", "steps/gone.md"] {
                assert_eq!(
                    fault(&naming(report)),
                    Some(format!(
                        "the result file is not valid: the report `{report}` is not a file of steps"
                    )),
                    "{verdict}"
                );
            }
        }
        for verdict in ["not-passed", "flow-proposal"] {
            assert_eq!(
                fault(&format!(r#"{{"verdict":"{verdict}"}}"#)).as_deref(),
                Some("the result file is not valid: missing field `report`"),
                "{verdict}"
            );
        }
        assert_eq!(
            fault(r#"{"verdict":"passed","report":"steps/\u001b[2J\nstatus: ended"}"#).unwrap(),
            r"the result file is not valid: the report `steps/\u{1b}[2J\u{a}status: ended` is not a file of steps"
        );
        assert!(
            fault(r#"{"verdict":"maybe\u001b"}"#)
                .unwrap()
                .starts_with(r"the result file is not valid: unknown variant `maybe\u{1b}`")
        );
        assert_eq!(
            fault(
                r#"{"verdict":"question","questions":[{"question":"a?"},{"question":"b?","recommendation":"b"}]}"#
            ),
            None
        );
        assert_eq!(
            fault(r#"{"verdict":"question","questions":[]}"#).unwrap(),
            "the result file is not valid: invalid length 0, expected one or more questions"
        );
        assert!(
            fault(r#"{"verdict":"question","question":"a?","recommendation":"a"}"#)
                .unwrap()
                .starts_with("the result file is not valid: missing field `questions`")
        );
        for (asked, problem) in [
            (r#"["a?","b"]"#, "invalid type: sequence, expected a map"),
            (
                r#"{"question":"a?","question":"b?"}"#,
                "duplicate field `question`",
            ),
        ] {
            assert_eq!(
                fault(&format!(
                    r#"{{"verdict":"question","questions":[{asked}]}}"#
                )),
                Some(format!("the result file is not valid: {problem}")),
                "{asked}"
            );
        }
        for list in [
            r#"["not-passed","steps/review.md"]"#,
            r#"["passed",null]"#,
            r#"["passed"]"#,
        ] {
            assert_eq!(
                fault(list).as_deref(),
                Some(
                    "the result file is not valid: invalid type: sequence, expected a map at line 1 column 0"
                ),
                "{list}"
            );
        }
        // the place of a fault in an object is told
        assert!(
            fault("{\"verdict\":\n\"maybe\"}")
                .unwrap()
                .ends_with(" at line 2 column 7")
        );
    }

    #[test]
    fn a_line_of_a_session_order_is_progress_or_the_report() {
        let line = |text: &str| serde_json::from_str::<SessionMessage>(text).unwrap();
        assert_eq!(
            line(r#"{"tokens":1204551}"#),
            SessionMessage::Progress(Progress { tokens: 1204551 })
        );
        assert!(matches!(
            line(
                r#"{"session":"unfinished","reason":"gone","known":true,"usage":{"tokens":null,"context_at_start":null,"model":null,"seconds":4,"limits":[]}}"#
            ),
            SessionMessage::Report(SessionReport::Unfinished { .. })
        ));
    }

    #[test]
    fn a_held_preparation_gives_the_reason_of_the_hold() {
        let text = r#"{"prepare":"held","reason":"Fake has no login"}"#;
        let report = PrepareReport::Held {
            reason: "Fake has no login".into(),
        };
        assert_eq!(serde_json::to_string(&report).unwrap(), text);
        assert_eq!(serde_json::from_str::<PrepareReport>(text).unwrap(), report);
    }

    #[test]
    fn the_report_of_a_session_its_harness_cut_names_its_cause_and_the_reset_of_a_limit() {
        let usage = r#"{"tokens":1500,"context_at_start":null,"model":null,"harness_version":null,"seconds":4,"limits":[]}"#;
        for (text, cause) in [
            (
                r#"{"cause":"limit","resets_at":1788000000}"#,
                Some(SessionCause::Limit {
                    resets_at: Some(1_788_000_000),
                }),
            ),
            (
                r#"{"cause":"limit","resets_at":null}"#,
                Some(SessionCause::Limit { resets_at: None }),
            ),
            (r#"{"cause":"login"}"#, Some(SessionCause::Login)),
            ("null", None),
        ] {
            let text = format!(
                r#"{{"session":"unfinished","reason":"spent","known":true,"cause":{text},"usage":{usage}}}"#
            );
            let report = SessionReport::Unfinished {
                reason: "spent".into(),
                known: true,
                cause,
                usage: serde_json::from_str(usage).unwrap(),
            };
            assert_eq!(serde_json::to_string(&report).unwrap(), text);
            assert_eq!(
                serde_json::from_str::<SessionReport>(&text).unwrap(),
                report
            );
        }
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
