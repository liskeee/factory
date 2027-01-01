use std::collections::BTreeSet;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    OpenPullRequest,
    WaitForChecks,
    Merge,
    WaitForMerge,
}

impl Operation {
    pub const ALL: [Operation; 4] = [
        Operation::OpenPullRequest,
        Operation::WaitForChecks,
        Operation::Merge,
        Operation::WaitForMerge,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Operation::OpenPullRequest => "open-pull-request",
            Operation::WaitForChecks => "wait-for-checks",
            Operation::Merge => "merge",
            Operation::WaitForMerge => "wait-for-merge",
        }
    }

    pub fn from_id(id: &str) -> Option<Operation> {
        Operation::ALL
            .into_iter()
            .find(|operation| operation.id() == id)
    }
}

// The model classes a session step names one of, in the order in which the owner reads them.
pub const CLASSES: [&str; 3] = ["strong", "standard", "fast"];

// The words by which a step names the capabilities it requires of a harness.
pub const CAPABILITIES: [&str; 7] = [
    "model-choice",
    "live-question",
    "remark",
    "token-usage",
    "limit-state",
    "end-reason",
    "skill-discovery",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepKind {
    Session {
        class: String,
        skill: Option<String>,
        // the further skills delivered beside the skill of the step
        skills: Vec<String>,
        // the capabilities the harness of the step must have, each by its word of `CAPABILITIES`
        requires: BTreeSet<String>,
        // what the flow tells the session of this step, on one line
        note: Option<String>,
        // none for a step that may end with no list of child works
        child_works: Option<ChildWorks>,
    },
    Operation(Operation),
    Consent,
}

// The child works that a step may end with a list of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildWorks {
    // the name of the flow they run
    pub flow: String,
    // whether they are collected on the branch of the parent, in place of each standing alone
    pub collected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub name: String,
    pub kind: StepKind,
    pub back: Option<usize>,
}

impl Step {
    // the skill of a session step and those it lists, which the factory delivers to its session
    pub fn delivered_skills(&self) -> Vec<&str> {
        match &self.kind {
            StepKind::Session { skill, skills, .. } => {
                skill.iter().chain(skills).map(String::as_str).collect()
            }
            _ => Vec::new(),
        }
    }

    pub fn child_works(&self) -> Option<&ChildWorks> {
        match &self.kind {
            StepKind::Session { child_works, .. } => child_works.as_ref(),
            _ => None,
        }
    }

    pub fn is_checking(&self) -> bool {
        matches!(self.kind, StepKind::Session { .. }) && self.back.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Flow {
    pub name: String,
    pub rounds: u32,
    pub steps: Vec<Step>,
}

// The flows the owner's library starts with; one the owner adds under the same name replaces it.
pub const LIBRARY: [&str; 4] = [
    include_str!("../flows/specification.flow"),
    include_str!("../flows/build.flow"),
    include_str!("../flows/fix.flow"),
    include_str!("../flows/audit.flow"),
];

#[derive(Debug, PartialEq, Eq)]
pub struct FlowError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for FlowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl Flow {
    pub fn parse(text: &str) -> Result<Flow, FlowError> {
        let mut name = None;
        let mut rounds = None;
        let mut steps: Vec<Step> = Vec::new();
        let mut last_line = 0;
        for (index, raw) in text.lines().enumerate() {
            let line = index + 1;
            last_line = line;
            let fail = |message: String| FlowError { line, message };
            let mut words = raw.split_whitespace();
            let Some(keyword) = words.next() else {
                continue;
            };
            let words: Vec<&str> = words.collect();
            match keyword {
                "flow" => match words.as_slice() {
                    [value] if name.is_none() => name = Some(value.to_string()),
                    _ => return Err(fail("expected one `flow <name>` line".into())),
                },
                "rounds" => match words.as_slice() {
                    [value] if rounds.is_none() => match value.parse::<u32>() {
                        Ok(number) if number > 0 => rounds = Some(number),
                        _ => return Err(fail("rounds must be a positive number".into())),
                    },
                    _ => return Err(fail("expected one `rounds <number>` line".into())),
                },
                "session" | "operation" | "consent" => {
                    let step = parse_step(keyword, &words, &steps).map_err(fail)?;
                    steps.push(step);
                }
                "note" => match steps.last_mut() {
                    _ if words.is_empty() => return Err(fail("a note needs a text".into())),
                    Some(Step {
                        name: step,
                        kind: StepKind::Session { note, .. },
                        ..
                    }) => {
                        if note.is_some() {
                            return Err(fail(format!("step `{step}` has two notes")));
                        }
                        *note = Some(words.join(" "));
                    }
                    _ => return Err(fail("a note follows a session step".into())),
                },
                other => return Err(fail(format!("unknown keyword `{other}`"))),
            }
        }
        let missing = |message: &str| FlowError {
            line: last_line,
            message: message.into(),
        };
        let name = name.ok_or_else(|| missing("the flow has no `flow <name>` line"))?;
        let rounds = rounds.ok_or_else(|| missing("the flow has no `rounds <number>` line"))?;
        if steps.is_empty() {
            return Err(missing("the flow has no steps"));
        }
        Ok(Flow {
            name,
            rounds,
            steps,
        })
    }
}

fn parse_step(keyword: &str, words: &[&str], earlier: &[Step]) -> Result<Step, String> {
    let Some((name, settings)) = words.split_first() else {
        return Err(format!("a {keyword} step needs a name"));
    };
    if earlier.iter().any(|step| step.name == *name) {
        return Err(format!("step `{name}` is named twice"));
    }
    let mut class = None;
    let mut skill = None;
    let mut skills = Vec::new();
    let mut requires = BTreeSet::new();
    let mut back = None;
    let mut child_works: Option<ChildWorks> = None;
    for setting in settings {
        let Some((key, value)) = setting.split_once('=') else {
            return Err(format!("expected key=value, found `{setting}`"));
        };
        match key {
            "class" if keyword == "session" => {
                if !CLASSES.contains(&value) {
                    return Err(format!("`{setting}` names no model class"));
                }
                class = Some(value.to_string());
            }
            "skill" if keyword == "session" => skill = Some(value.to_string()),
            "skills" | "requires"
                if keyword == "session" && value.split(',').any(str::is_empty) =>
            {
                return Err(format!("`{setting}` holds an empty name"));
            }
            "skills" if keyword == "session" => {
                skills = value.split(',').map(str::to_string).collect();
            }
            "requires" if keyword == "session" => {
                if let Some(word) = value.split(',').find(|word| !CAPABILITIES.contains(word)) {
                    return Err(format!("`{setting}` names no harness capability: {word}"));
                }
                requires = value.split(',').map(str::to_string).collect();
            }
            "children" | "collected" if keyword == "session" => {
                if value.is_empty() {
                    return Err(format!("`{setting}` holds an empty name"));
                }
                let collected = key == "collected";
                if child_works.is_some_and(|named| named.collected != collected) {
                    return Err(format!(
                        "session step `{name}` takes one of `children` and `collected`"
                    ));
                }
                child_works = Some(ChildWorks {
                    flow: value.to_string(),
                    collected,
                });
            }
            "back" => {
                let target = earlier
                    .iter()
                    .position(|step| step.name == value)
                    .ok_or_else(|| format!("`back={value}` names no earlier step"))?;
                back = Some(target);
            }
            _ => return Err(format!("a {keyword} step takes no `{key}`")),
        }
    }
    let kind = match keyword {
        "session" => {
            if skill.is_none() && !skills.is_empty() {
                return Err(format!(
                    "session step `{name}` lists skills and names no skill"
                ));
            }
            StepKind::Session {
                class: class.ok_or_else(|| format!("session step `{name}` needs a class"))?,
                skill,
                skills,
                requires,
                note: None,
                child_works,
            }
        }
        "operation" => StepKind::Operation(
            Operation::from_id(name)
                .ok_or_else(|| format!("`{name}` is not an operation of the factory"))?,
        ),
        _ => {
            if back.is_none() {
                return Err(format!("consent step `{name}` needs a back step"));
            }
            StepKind::Consent
        }
    };
    Ok(Step {
        name: name.to_string(),
        kind,
        back,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUILD: &str = "flow build\nrounds 3\n\nsession Plan class=strong skill=writing-plans\nsession Build class=standard\nsession Review class=strong back=Build\noperation open-pull-request\noperation wait-for-checks back=Build\n";

    #[test]
    fn parses_session_operation_and_checking_steps() {
        let flow = Flow::parse(BUILD).unwrap();
        assert_eq!(flow.name, "build");
        assert_eq!(flow.rounds, 3);
        assert_eq!(flow.steps.len(), 5);
        assert!(flow.steps[2].is_checking());
        assert_eq!(flow.steps[2].back, Some(1));
        assert_eq!(
            flow.steps[4].kind,
            StepKind::Operation(Operation::WaitForChecks)
        );
        assert!(!flow.steps[0].is_checking());
    }

    #[test]
    fn refuses_a_back_step_that_is_not_earlier() {
        let error = Flow::parse("flow f\nrounds 1\nsession A class=strong back=B\n").unwrap_err();
        assert_eq!(error.line, 3);
    }

    #[test]
    fn refuses_an_operation_outside_the_closed_list() {
        assert!(Flow::parse("flow f\nrounds 1\noperation deploy\n").is_err());
    }

    #[test]
    fn refuses_a_consent_step_with_nowhere_to_go_back_to() {
        assert!(Flow::parse("flow f\nrounds 1\nconsent Approve\n").is_err());
    }

    #[test]
    fn the_class_of_a_session_step_is_strong_standard_or_fast() {
        let parse = |class| Flow::parse(&format!("flow f\nrounds 1\nsession A class={class}\n"));
        for class in ["strong", "standard", "fast"] {
            assert!(parse(class).is_ok(), "{class}");
        }
        for word in ["foo", "Fast", "", "strong,fast"] {
            assert_eq!(
                parse(word).unwrap_err().to_string(),
                format!("line 3: `class={word}` names no model class")
            );
        }
    }

    #[test]
    fn a_step_lists_further_skills_beside_its_own() {
        let flow = Flow::parse(
            "flow f\nrounds 1\nsession Build class=standard skill=build skills=executing-plans,test-driven-development\n",
        )
        .unwrap();
        assert_eq!(
            flow.steps[0].delivered_skills(),
            ["build", "executing-plans", "test-driven-development"]
        );
        let empty = Flow::parse("flow f\nrounds 1\nsession A class=strong skill=a skills=b,\n")
            .unwrap_err();
        assert_eq!(empty.message, "`skills=b,` holds an empty name");
        let alone = Flow::parse("flow f\nrounds 1\nsession A class=strong skills=b\n").unwrap_err();
        assert_eq!(
            alone.message,
            "session step `A` lists skills and names no skill"
        );
    }

    #[test]
    fn a_session_step_requires_capabilities_by_their_seven_words() {
        let flow = Flow::parse(
            "flow f\nrounds 1\nsession A class=fast requires=model-choice,live-question,remark,token-usage,limit-state,end-reason,skill-discovery\nsession B class=fast requires=end-reason requires=remark,live-question,remark\nsession C class=fast\n",
        )
        .unwrap();
        let requires = |step: usize| match &flow.steps[step].kind {
            StepKind::Session { requires, .. } => requires.iter().map(String::as_str).collect(),
            _ => Vec::new(),
        };
        assert_eq!(requires(0).len(), 7);
        // the last setting of a key holds, and a word named twice is one requirement
        assert_eq!(requires(1), ["live-question", "remark"]);
        assert!(requires(2).is_empty());
    }

    #[test]
    fn refuses_a_word_that_names_no_capability_an_empty_name_and_a_requirement_of_another_step() {
        for (step, refusal) in [
            (
                "session B class=fast requires=telepathy",
                "line 4: `requires=telepathy` names no harness capability: telepathy",
            ),
            (
                "session B class=fast requires=remark,transcript",
                "line 4: `requires=remark,transcript` names no harness capability: transcript",
            ),
            (
                "session B class=fast requires=remark,",
                "line 4: `requires=remark,` holds an empty name",
            ),
            (
                "session B class=fast requires=",
                "line 4: `requires=` holds an empty name",
            ),
            (
                "operation merge requires=remark",
                "line 4: a operation step takes no `requires`",
            ),
            (
                "consent B back=A requires=remark",
                "line 4: a consent step takes no `requires`",
            ),
        ] {
            let text = format!("flow f\nrounds 1\nsession A class=fast\n{step}\n");
            assert_eq!(Flow::parse(&text).unwrap_err().to_string(), refusal);
        }
    }

    #[test]
    fn a_note_belongs_to_the_session_step_above_it() {
        let flow = Flow::parse(
            "flow f\nsession Plan class=strong skill=plan\nrounds 1\n\n  note Keep  the\tplan to class=one page. \nsession Build class=standard\n",
        )
        .unwrap();
        let note = |step: usize| match &flow.steps[step].kind {
            StepKind::Session { note, .. } => note.as_deref(),
            _ => None,
        };
        assert_eq!(note(0), Some("Keep the plan to class=one page."));
        assert_eq!(note(1), None);
    }

    #[test]
    fn refuses_a_note_with_no_text_with_no_session_step_above_it_and_a_second_one() {
        for (lines, refusal) in [
            (
                "session A class=fast\nnote \n",
                "line 4: a note needs a text",
            ),
            (
                "note Be brief.\nsession A class=fast\n",
                "line 3: a note follows a session step",
            ),
            (
                "session A class=fast\noperation merge\nnote Be brief.\n",
                "line 5: a note follows a session step",
            ),
            (
                "session A class=fast\nconsent Approve back=A\nnote Be brief.\n",
                "line 5: a note follows a session step",
            ),
            (
                "session A class=fast\nnote Be brief.\nnote Be brief.\n",
                "line 5: step `A` has two notes",
            ),
        ] {
            let refused = Flow::parse(&format!("flow f\nrounds 1\n{lines}")).unwrap_err();
            assert_eq!(refused.to_string(), refusal);
        }
    }

    #[test]
    fn a_session_step_names_the_flow_of_its_child_works_and_whether_they_are_collected() {
        let flow = Flow::parse(
            "flow f\nrounds 1\nsession Audit class=strong children=fix\nsession Split class=strong children=fix children=slice\nsession Build class=standard collected=slice back=Audit\nsession Review class=strong\nconsent Approve back=Split\n",
        )
        .unwrap();
        let named = |flow: &str, collected| {
            Some(ChildWorks {
                flow: flow.into(),
                collected,
            })
        };
        let steps: Vec<_> = flow.steps.iter().map(Step::child_works).collect();
        assert_eq!(
            steps
                .into_iter()
                .map(Option::<&_>::cloned)
                .collect::<Vec<_>>(),
            [
                named("fix", false),
                // the last setting of a key holds, as for every other key
                named("slice", false),
                named("slice", true),
                None,
                None
            ]
        );
    }

    #[test]
    fn refuses_both_settings_on_one_step_an_empty_name_and_either_on_another_step() {
        for (step, refusal) in [
            (
                "session B class=fast children=fix collected=slice",
                "line 4: session step `B` takes one of `children` and `collected`",
            ),
            (
                "session B collected=fix class=fast children=fix",
                "line 4: session step `B` takes one of `children` and `collected`",
            ),
            (
                "session B class=fast children=",
                "line 4: `children=` holds an empty name",
            ),
            (
                "session B class=fast collected=",
                "line 4: `collected=` holds an empty name",
            ),
            (
                "operation merge children=fix",
                "line 4: a operation step takes no `children`",
            ),
            (
                "operation merge collected=fix",
                "line 4: a operation step takes no `collected`",
            ),
            (
                "consent B back=A children=fix",
                "line 4: a consent step takes no `children`",
            ),
            (
                "consent B back=A collected=fix",
                "line 4: a consent step takes no `collected`",
            ),
        ] {
            let text = format!("flow f\nrounds 1\nsession A class=fast\n{step}\n");
            assert_eq!(Flow::parse(&text).unwrap_err().to_string(), refusal);
        }
    }

    #[test]
    fn the_library_holds_four_flows_and_that_of_the_audit_starts_fixes_that_stand_alone() {
        let flows = LIBRARY.map(|text| Flow::parse(text).unwrap());
        assert_eq!(
            flows.each_ref().map(|flow| flow.name.as_str()),
            ["specification", "build", "fix", "audit"]
        );
        let [.., audit] = flows;
        assert_eq!(audit.rounds, 3);
        let [step, consent] = &audit.steps[..] else {
            panic!("{audit:?}");
        };
        assert_eq!(step.name, "Audit");
        assert_eq!(step.delivered_skills(), ["audit"]);
        assert!(matches!(&step.kind, StepKind::Session { class, .. } if class == "strong"));
        let fixes = ChildWorks {
            flow: "fix".into(),
            collected: false,
        };
        assert_eq!(step.child_works(), Some(&fixes));
        assert_eq!((&*consent.name, consent.back), ("Approve", Some(0)));
        assert_eq!(consent.kind, StepKind::Consent);
    }

    #[test]
    fn each_operation_and_consent_of_the_library_that_follows_a_build_goes_back_to_it() {
        for text in LIBRARY {
            let flow = Flow::parse(text).unwrap();
            let Some(build) = flow.steps.iter().position(|step| step.name == "Build") else {
                continue;
            };
            for step in &flow.steps[build + 1..] {
                assert_eq!(step.back, Some(build), "{} of {}", step.name, flow.name);
            }
        }
    }

    #[test]
    fn refuses_a_flow_without_rounds() {
        assert!(Flow::parse("flow f\nsession A class=strong\n").is_err());
    }
}
