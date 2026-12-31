use serde::Deserialize;

use crate::messages::Asked;

// The opening of a connection, a failure and a commit have one form in both contracts, but for the `refuses_work` of the
// Machine contract, which a welcome of the client contract leaves out. So their types serve both.
typify::import_types!(
    schema = "schemas/machine/20.1.json",
    derives = [PartialEq, Eq],
    patch = { SessionUsage = { derives = [Default] } },
    replace = {
        Bytes = crate::Bytes,
        ReportedContent = crate::messages::SentContent,
        ReportedFile = crate::SentFile,
        SentContent = crate::messages::SentContent,
        SentFile = crate::SentFile,
    },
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

impl Order {
    // Whether an executor that drains or that the owner stopped does not take it. The cleanup of an ended work, a look at
    // the files of an unfinished step and one at what it holds are no new work.
    pub fn is_new_work(&self) -> bool {
        !matches!(
            self,
            Order::EndWork(_) | Order::ReadUnfinished(_) | Order::ListWorks(_)
        )
    }
}

// The code of a refusal where the executor could not confirm that what an order started has ended: it takes no
// more work and stops.
pub const UNRESOLVED_EXECUTION: &str = "unresolved-execution";

// The reason in the report of a session that ended because the engine closed its half of the connection, and not for a
// fault of its own.
pub const GIVEN_UP: &str = "the engine gave up the session";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Bytes;

    #[test]
    fn bytes_cross_as_base64_text_with_padding() {
        let bytes = Bytes(b"plan\n\xff".to_vec());
        let text = r#""cGxhbgr/""#;
        assert_eq!(serde_json::to_string(&bytes).unwrap(), text);
        assert_eq!(serde_json::from_str::<Bytes>(text).unwrap(), bytes);
        for bad in [r#""cGxhbg""#, r#""cGxhbgr_""#, "[112]"] {
            assert!(serde_json::from_str::<Bytes>(bad).is_err(), "{bad}");
        }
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
    fn session_text_is_shown_only_escaped() {
        let forged = "steps/a\n\u{1b}[31mforged\u{7}";
        let shown = escaped(forged);
        assert_eq!(shown, "steps/a\\u{a}\\u{1b}[31mforged\\u{7}");
        assert!(!shown.chars().any(char::is_control));
        assert_eq!(escaped_lines("one\ntwo\u{1b}"), "one\ntwo\\u{1b}");
    }
}
