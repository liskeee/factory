use serde::de::{DeserializeOwned, Error};
use serde::{Deserialize, Deserializer};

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
        #[serde(deserialize_with = "questions")]
        questions: Vec<Asked>,
    },
    FlowProposal {
        report: String,
    },
    ChildWorks {
        #[serde(deserialize_with = "children")]
        children: Vec<ListedWork>,
    },
}

// an entry of a list of child works
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ListedWork {
    pub request: String,
    // none: every repository of the parent in the mode the parent holds it
    #[serde(default, deserialize_with = "objects")]
    pub repositories: Vec<ListedRepository>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ListedRepository {
    pub name: String,
    pub writable: bool,
}

fn questions<'de, D: Deserializer<'de>>(reader: D) -> Result<Vec<Asked>, D::Error> {
    one_or_more(reader, "one or more questions")
}

fn children<'de, D: Deserializer<'de>>(reader: D) -> Result<Vec<ListedWork>, D::Error> {
    one_or_more(reader, "one or more child works")
}

fn one_or_more<'de, D: Deserializer<'de>, T: DeserializeOwned>(
    reader: D,
    expected: &str,
) -> Result<Vec<T>, D::Error> {
    let values: Vec<T> = objects(reader)?;
    match values.is_empty() {
        true => Err(Error::invalid_length(0, &expected)),
        false => Ok(values),
    }
}

// serde reads a value out of a list of its fields too, and a form with a flattened field out of an object alone
fn objects<'de, D: Deserializer<'de>, T: DeserializeOwned>(reader: D) -> Result<Vec<T>, D::Error> {
    #[derive(Deserialize)]
    #[serde(expecting = "a map")]
    struct Object<T> {
        #[serde(flatten)]
        value: T,
    }
    let objects = Vec::<Object<T>>::deserialize(reader)?;
    Ok(objects.into_iter().map(|object| object.value).collect())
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
            StepResult::Question { .. } | StepResult::ChildWorks { .. } => None,
        }
    }

    // What is wrong with a list of child works, given the repositories of the work that listed them, each with whether
    // the work writes to it. They are none where the step names no flow for child works.
    pub fn list_fault(&self, repositories: Option<&[(&str, bool)]>) -> Option<String> {
        let StepResult::ChildWorks { children } = self else {
            return None;
        };
        let Some(held) = repositories else {
            return Some("the step names no flow for child works".into());
        };
        let mut faults = children.iter().zip(1..).flat_map(|(child, entry)| {
            let request = match child.request.trim() {
                "" => Some("an empty request"),
                // no program takes one in an argument, so a harness that gets its first message there would never start
                request if request.contains('\0') => Some("a NUL character in its request"),
                _ => None,
            };
            let request = request.map(|fault| format!("child work {entry} has {fault}"));
            let named = child.repositories.iter().enumerate();
            let named = named.flat_map(move |(at, named)| {
                let mut earlier = child.repositories[..at].iter();
                let faults = match held.iter().find(|(name, _)| *name == named.name) {
                    None => [Some(", which this work lacks"), None],
                    Some((_, writable)) => [
                        earlier
                            .any(|earlier| earlier.name == named.name)
                            .then_some(" twice"),
                        (named.writable && !writable)
                            .then_some(", which this work holds read-only"),
                    ],
                };
                let name = escaped(&named.name);
                faults.into_iter().flatten().map(move |fault| {
                    format!("child work {entry} names the repository `{name}`{fault}")
                })
            });
            request.into_iter().chain(named)
        });
        // the session gets one remark on its result file, so it hears of every fault, and of more than ten the first ten
        // and that there are more
        let mut told: Vec<_> = faults.by_ref().take(10).collect();
        told.extend(faults.next().map(|_| "and more".into()));
        (!told.is_empty()).then(|| told.join("; "))
    }
}

// What makes a result file bad at the handover, given the files of steps the folder holds then and, for a list of child
// works, what `StepResult::list_fault` takes.
pub fn result_fault(
    result: &[u8],
    files_of_steps: &[String],
    repositories: Option<&[(&str, bool)]>,
) -> Option<String> {
    let problem = match StepResult::read(result) {
        Ok(result) => match result.report() {
            Some(report) if files_of_steps.iter().all(|file| file != report) => {
                format!("the report `{}` is not a file of steps", escaped(report))
            }
            _ => result.list_fault(repositories)?,
        },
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
        let fault = |result: &str| result_fault(result.as_bytes(), &files, None);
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
        // the engine escapes a question before it is shown or handed on
        assert_eq!(
            fault(r#"{"verdict":"question","questions":[{"question":"Split at \u0000?"}]}"#),
            None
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

    fn child_works(children: &str) -> String {
        format!(r#"{{"verdict":"child-works","children":{children}}}"#)
    }

    #[test]
    fn a_list_of_child_works_is_read_with_the_repositories_each_entry_names_or_with_none() {
        let read = |children: &str| {
            let list = child_works(children);
            let repositories = [("api", true), ("web", false)];
            let fault = result_fault(list.as_bytes(), &[], Some(&repositories));
            assert_eq!(fault, None, "{children}");
            let result = StepResult::read(list.as_bytes()).unwrap();
            assert_eq!(result.report(), None);
            let StepResult::ChildWorks { children } = result else {
                panic!("{result:?}");
            };
            children
        };
        let named = |name: &str, writable| ListedRepository {
            name: name.into(),
            writable,
        };
        let entry = |request: &str, repositories| ListedWork {
            request: request.into(),
            repositories,
        };
        assert_eq!(
            read(
                r#"[{"request":" Add the route.\n"},{"request":"Add the button.","repositories":[{"name":"web","writable":false},{"name":"api","writable":true}]}]"#
            ),
            [
                entry(" Add the route.\n", Vec::new()),
                entry(
                    "Add the button.",
                    vec![named("web", false), named("api", true)]
                ),
            ]
        );
        // an entry may hold a repository that the parent writes to read-only
        assert_eq!(
            read(r#"[{"request":"Read it.","repositories":[{"name":"api","writable":false}]}]"#),
            [entry("Read it.", vec![named("api", false)])]
        );
        // no harness is taken from an entry, as no other field the form does not name
        assert_eq!(
            read(
                r#"[{"request":"Fix it.","harness":"codex","repositories":[{"name":"api","writable":true,"base":"dev"}]}]"#
            ),
            [entry("Fix it.", vec![named("api", true)])]
        );
        // each other control character reaches the session of the child work
        assert_eq!(
            read(r#"[{"request":"Print \u001b[2J, \u0001 and \u007f."}]"#),
            [entry("Print \u{1b}[2J, \u{1} and \u{7f}.", Vec::new())]
        );
        // an empty list counts as left out
        assert_eq!(
            read(r#"[{"request":"Fix it.","repositories":[]}]"#),
            [entry("Fix it.", Vec::new())]
        );
    }

    #[test]
    fn a_list_of_child_works_that_its_step_or_its_work_does_not_allow_is_a_bad_result() {
        let repositories = [("api", true), ("web", false)];
        let fault = |children: &str, repositories: Option<&[(&str, bool)]>| {
            let fault = result_fault(child_works(children).as_bytes(), &[], repositories).unwrap();
            let problem = fault.strip_prefix("the result file is not valid: ");
            problem.unwrap().to_string()
        };
        assert_eq!(
            fault(r#"[{"request":"Fix it."}]"#, None),
            "the step names no flow for child works"
        );
        let entries = |children: &str| fault(children, Some(&repositories));
        for (children, problem) in [
            ("[]", "invalid length 0, expected one or more child works"),
            (
                r#"[{"request":" \n"}]"#,
                "child work 1 has an empty request",
            ),
            (
                r#"[{"request":"Fix it."},{"request":"Split the list at \u0000."}]"#,
                "child work 2 has a NUL character in its request",
            ),
            (
                r#"[{"request":"Fix it."},{"request":"Fix it.","repositories":[{"name":"mobile","writable":false}]}]"#,
                "child work 2 names the repository `mobile`, which this work lacks",
            ),
            (
                r#"[{"request":"Fix it.","repositories":[{"name":"api","writable":true},{"name":"api","writable":false}]}]"#,
                "child work 1 names the repository `api` twice",
            ),
            (
                r#"[{"request":"Fix it.","repositories":[{"name":"web","writable":true}]}]"#,
                "child work 1 names the repository `web`, which this work holds read-only",
            ),
            (
                r#"[{"request":"Fix it.","repositories":[{"name":"a\u001b[2J","writable":true}]}]"#,
                r"child work 1 names the repository `a\u{1b}[2J`, which this work lacks",
            ),
            // serde reads each of these objects out of a list of its fields too
            (r#"[["Fix it."]]"#, "invalid type: sequence, expected a map"),
            (
                r#"[{"request":"Fix it.","repositories":[["api",true]]}]"#,
                "invalid type: sequence, expected a map",
            ),
            ("[{}]", "missing field `request`"),
            (
                r#"[{"request":"Fix it.","repositories":[{"name":"api"}]}]"#,
                "missing field `writable`",
            ),
        ] {
            assert_eq!(entries(children), problem, "{children}");
        }
    }

    #[test]
    fn one_remark_tells_every_fault_of_a_list_and_of_a_long_one_the_first_ten() {
        let fault = |children: &str| {
            let list = child_works(children);
            result_fault(
                list.as_bytes(),
                &[],
                Some(&[("api", true), ("docs", false)]),
            )
            .unwrap()
        };
        assert_eq!(
            fault(
                r#"[{"request":"","repositories":[{"name":"web","writable":true},{"name":"api","writable":true}]},{"request":"Fix it."},{"request":" "}]"#
            ),
            "the result file is not valid: child work 1 has an empty request; child work 1 names the repository `web`, which this work lacks; child work 3 has an empty request"
        );
        for (count, end) in [(10, ""), (11, "; and more")] {
            let long = fault(&format!("[{}]", vec![r#"{"request":""}"#; count].join(",")));
            let end = format!("; child work 10 has an empty request{end}");
            assert!(long.ends_with(&end), "{long}");
        }
        // a second mention is judged for its mode too
        assert_eq!(
            fault(
                r#"[{"request":"Fix it.","repositories":[{"name":"docs","writable":false},{"name":"docs","writable":true}]}]"#
            ),
            "the result file is not valid: child work 1 names the repository `docs` twice; child work 1 names the repository `docs`, which this work holds read-only"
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
