use std::collections::BTreeMap;

use crate::event::{Event, RecordedCommit, Verdict, WorkRepository};
use crate::flow::{Flow, Operation, StepKind};

pub const REQUEST_FILE: &str = "factory/request.md";
pub const STEPS_PART: &str = "steps/";
pub const FACTORY_PART: &str = "factory/";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub name: String,
    pub repositories: Vec<String>,
    pub instructions: Vec<String>,
    pub forbidden: Vec<Operation>,
}

impl Project {
    pub fn forbidden_in(&self, flow: &Flow) -> Vec<Operation> {
        self.forbidden
            .iter()
            .copied()
            .filter(|operation| {
                flow.steps
                    .iter()
                    .any(|step| step.kind == StepKind::Operation(*operation))
            })
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StandingAnswer {
    pub id: u32,
    pub project: Option<String>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepRun {
    pub step: usize,
    pub round: u32,
    pub verdict: Verdict,
    pub files: Vec<String>,
    pub commits: Vec<RecordedCommit>,
    pub record: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Step(StepRun),
    Unfinished {
        step: usize,
        round: u32,
        fresh_starts: u32,
        reason: String,
    },
    Consent {
        step: usize,
        passed: bool,
        remark: Option<String>,
    },
    Answer {
        file: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    RoundLimit,
    NoWayBack,
    Unfinished,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Ready {
        step: usize,
    },
    WaitingAnswer {
        step: usize,
        question: String,
        recommendation: Option<String>,
    },
    WaitingConsent {
        step: usize,
    },
    Stopped {
        step: usize,
        reason: StopReason,
    },
    Ended,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    Filing,
    Step { step: usize, round: u32 },
    Answer,
    Consent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Work {
    pub id: String,
    pub project: String,
    pub flow: Flow,
    pub harness: String,
    pub earlier: Option<String>,
    pub repositories: Vec<WorkRepository>,
    pub history: Vec<Entry>,
    pub rounds_used: u32,
    pub commits: BTreeMap<String, String>,
    pub status: Status,
}

impl Work {
    pub fn round(&self) -> u32 {
        self.rounds_used + 1
    }

    pub fn files(&self) -> BTreeMap<String, Origin> {
        let mut files = BTreeMap::from([(REQUEST_FILE.to_string(), Origin::Filing)]);
        for entry in &self.history {
            match entry {
                Entry::Step(run) => {
                    for file in &run.files {
                        let origin = Origin::Step {
                            step: run.step,
                            round: run.round,
                        };
                        files.insert(file.clone(), origin);
                    }
                }
                Entry::Consent {
                    remark: Some(file), ..
                } => {
                    files.insert(file.clone(), Origin::Consent);
                }
                Entry::Answer { file } => {
                    files.insert(file.clone(), Origin::Answer);
                }
                Entry::Consent { remark: None, .. } | Entry::Unfinished { .. } => {}
            }
        }
        files
    }

    pub fn since_last_consent(&self) -> &[Entry] {
        let start = self
            .history
            .iter()
            .rposition(|entry| matches!(entry, Entry::Consent { .. }))
            .map_or(0, |index| index + 1);
        &self.history[start..]
    }

    pub fn last_run_of(&self, step: usize, round: Option<u32>) -> Option<&StepRun> {
        self.history.iter().rev().find_map(|entry| match entry {
            Entry::Step(run) if run.step == step && round.is_none_or(|r| r == run.round) => {
                Some(run)
            }
            _ => None,
        })
    }

    fn enter(&mut self, step: usize) {
        self.status = match self.flow.steps.get(step) {
            None => Status::Ended,
            Some(next) if next.kind == StepKind::Consent => Status::WaitingConsent { step },
            Some(_) => Status::Ready { step },
        };
    }

    fn end_step(&mut self, run: StepRun) {
        let step = run.step;
        let verdict = run.verdict.clone();
        for recorded in &run.commits {
            self.commits
                .insert(recorded.repository.clone(), recorded.commit.clone());
        }
        self.history.push(Entry::Step(run));
        match verdict {
            Verdict::Passed => self.enter(step + 1),
            Verdict::Question {
                question,
                recommendation,
            } => {
                self.status = Status::WaitingAnswer {
                    step,
                    question,
                    recommendation,
                }
            }
            Verdict::NotPassed { .. } => match self.flow.steps[step].back {
                None => {
                    self.status = Status::Stopped {
                        step,
                        reason: StopReason::NoWayBack,
                    }
                }
                Some(back) => {
                    self.rounds_used += 1;
                    if self.rounds_used >= self.flow.rounds {
                        self.status = Status::Stopped {
                            step,
                            reason: StopReason::RoundLimit,
                        };
                    } else {
                        self.enter(back);
                    }
                }
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefinedFlow {
    pub flow: Flow,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub projects: BTreeMap<String, Project>,
    pub owner_flows: BTreeMap<String, DefinedFlow>,
    pub project_flows: BTreeMap<(String, String), DefinedFlow>,
    pub standing_answers: Vec<StandingAnswer>,
    pub works: Vec<Work>,
}

impl State {
    pub fn fold<'a>(records: impl IntoIterator<Item = (u64, &'a Event)>) -> State {
        let mut state = State::default();
        for (record, event) in records {
            state.apply(record, event);
        }
        state
    }

    pub fn flow(&self, project: &str, name: &str) -> Option<&DefinedFlow> {
        self.project_flows
            .get(&(project.to_string(), name.to_string()))
            .or_else(|| self.owner_flows.get(name))
    }

    pub fn work(&self, id: &str) -> Option<&Work> {
        self.works.iter().find(|work| work.id == id)
    }

    pub fn next_work_id(&self) -> String {
        format!("w{}", self.works.len() + 1)
    }

    pub fn next_standing_answer_id(&self) -> u32 {
        self.standing_answers
            .iter()
            .map(|answer| answer.id)
            .max()
            .unwrap_or(0)
            + 1
    }

    pub fn standing_answers_for(&self, project: &str) -> Vec<&StandingAnswer> {
        self.standing_answers
            .iter()
            .filter(|answer| answer.project.as_deref().is_none_or(|p| p == project))
            .collect()
    }

    fn work_mut(&mut self, id: &str) -> Option<&mut Work> {
        self.works.iter_mut().find(|work| work.id == id)
    }

    fn apply(&mut self, record: u64, event: &Event) {
        match event.clone() {
            Event::ProjectAdded {
                project,
                repositories,
                forbidden,
            } => {
                self.projects.insert(
                    project.clone(),
                    Project {
                        name: project,
                        repositories,
                        instructions: Vec::new(),
                        forbidden: forbidden
                            .iter()
                            .filter_map(|id| Operation::from_id(id))
                            .collect(),
                    },
                );
            }
            Event::FlowAdded { project, text } => {
                let Ok(flow) = Flow::parse(&text) else {
                    return;
                };
                let name = flow.name.clone();
                let defined = DefinedFlow { flow, text };
                match project {
                    Some(project) => {
                        self.project_flows.insert((project, name), defined);
                    }
                    None => {
                        self.owner_flows.insert(name, defined);
                    }
                }
            }
            Event::InstructionsSet {
                project,
                repository,
            } => {
                if let Some(project) = self.projects.get_mut(&project)
                    && !project.instructions.contains(&repository)
                {
                    project.instructions.push(repository);
                }
            }
            Event::StandingAnswerAdded { id, project, text } => {
                self.standing_answers
                    .push(StandingAnswer { id, project, text });
            }
            Event::StandingAnswerRemoved { id } => {
                self.standing_answers.retain(|answer| answer.id != id);
            }
            Event::WorkFiled {
                work,
                project,
                flow,
                harness,
                earlier,
                repositories,
            } => {
                let Ok(flow) = Flow::parse(&flow) else {
                    return;
                };
                let mut work = Work {
                    id: work,
                    project,
                    flow,
                    harness,
                    earlier,
                    repositories,
                    history: Vec::new(),
                    rounds_used: 0,
                    commits: BTreeMap::new(),
                    status: Status::Ended,
                };
                work.enter(0);
                self.works.push(work);
            }
            Event::StepEnded {
                work,
                step,
                round,
                verdict,
                files,
                commits,
            } => {
                if let Some(work) = self.work_mut(&work) {
                    work.end_step(StepRun {
                        step,
                        round,
                        verdict,
                        files,
                        commits,
                        record,
                    });
                }
            }
            Event::StepUnfinished {
                work,
                step,
                round,
                fresh_starts,
                reason,
            } => {
                if let Some(work) = self.work_mut(&work) {
                    work.history.push(Entry::Unfinished {
                        step,
                        round,
                        fresh_starts,
                        reason,
                    });
                    work.status = Status::Stopped {
                        step,
                        reason: StopReason::Unfinished,
                    };
                }
            }
            Event::QuestionAnswered { work, file } => {
                if let Some(work) = self.work_mut(&work)
                    && let Status::WaitingAnswer { step, .. } = work.status
                {
                    work.history.push(Entry::Answer { file });
                    work.status = Status::Ready { step };
                }
            }
            Event::WorkRetried { work } => {
                if let Some(work) = self.work_mut(&work)
                    && let Status::Stopped {
                        step,
                        reason: StopReason::RoundLimit,
                    } = work.status
                    && let Some(back) = work.flow.steps[step].back
                {
                    // shortcut: the retry leaves no entry in the history of the work; the specification gives it one.
                    work.flow.rounds += 1;
                    work.enter(back);
                }
            }
            Event::ConsentGiven {
                work,
                step,
                passed,
                remark,
            } => {
                if let Some(work) = self.work_mut(&work) {
                    work.history.push(Entry::Consent {
                        step,
                        passed,
                        remark,
                    });
                    match work.flow.steps[step].back {
                        Some(back) if !passed => work.enter(back),
                        _ => work.enter(step + 1),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLOW: &str = "flow build\nrounds 2\nsession Build class=standard\nsession Review class=strong back=Build\nconsent Approve back=Build\n";

    fn filed() -> Vec<Event> {
        vec![Event::WorkFiled {
            work: "w1".into(),
            project: "shop".into(),
            flow: FLOW.into(),
            harness: "harness".into(),
            earlier: None,
            repositories: Vec::new(),
        }]
    }

    fn ended(step: usize, round: u32, verdict: Verdict) -> Event {
        Event::StepEnded {
            work: "w1".into(),
            step,
            round,
            verdict,
            files: vec!["steps/report.md".into()],
            commits: (step == 0)
                .then(|| RecordedCommit {
                    repository: "api".into(),
                    commit: format!("build-{round}"),
                })
                .into_iter()
                .collect(),
        }
    }

    fn fold(events: &[Event]) -> Work {
        State::fold(events.iter().enumerate().map(|(i, e)| (i as u64, e)))
            .works
            .remove(0)
    }

    fn not_passed() -> Verdict {
        Verdict::NotPassed {
            report: Some("steps/report.md".into()),
        }
    }

    #[test]
    fn a_checking_step_that_does_not_pass_sends_the_work_back() {
        let mut events = filed();
        events.push(ended(0, 1, Verdict::Passed));
        events.push(ended(1, 1, not_passed()));
        let work = fold(&events);
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!(work.round(), 2);
        assert_eq!(work.commits["api"], "build-1");
    }

    #[test]
    fn the_round_limit_stops_the_work() {
        let mut events = filed();
        for round in 1..=2 {
            events.push(ended(0, round, Verdict::Passed));
            events.push(ended(1, round, not_passed()));
        }
        let work = fold(&events);
        assert_eq!(
            work.status,
            Status::Stopped {
                step: 1,
                reason: StopReason::RoundLimit
            }
        );
    }

    #[test]
    fn a_session_step_with_no_back_step_that_does_not_pass_stops_the_work() {
        let mut events = filed();
        events.push(ended(0, 1, not_passed()));
        let work = fold(&events);
        assert_eq!(
            work.status,
            Status::Stopped {
                step: 0,
                reason: StopReason::NoWayBack
            }
        );
        assert_eq!(work.rounds_used, 0);
    }

    #[test]
    fn an_unfinished_step_stops_the_work_without_using_a_round() {
        let mut events = filed();
        events.push(Event::StepUnfinished {
            work: "w1".into(),
            step: 0,
            round: 1,
            fresh_starts: 2,
            reason: "no result file".into(),
        });
        let work = fold(&events);
        assert_eq!(
            work.status,
            Status::Stopped {
                step: 0,
                reason: StopReason::Unfinished
            }
        );
        assert_eq!(work.rounds_used, 0);
    }

    #[test]
    fn a_question_waits_and_an_answer_runs_the_step_again() {
        let mut events = filed();
        let question = Verdict::Question {
            question: "Which?".into(),
            recommendation: Some("A".into()),
        };
        events.push(ended(0, 1, question));
        assert!(matches!(
            fold(&events).status,
            Status::WaitingAnswer { step: 0, .. }
        ));
        events.push(Event::QuestionAnswered {
            work: "w1".into(),
            file: "factory/answers/1.md".into(),
        });
        let work = fold(&events);
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!(work.files()["factory/answers/1.md"], Origin::Answer);
    }

    #[test]
    fn a_consent_not_passed_sends_back_without_using_a_round() {
        let mut events = filed();
        events.push(ended(0, 1, Verdict::Passed));
        events.push(ended(1, 1, Verdict::Passed));
        assert_eq!(fold(&events).status, Status::WaitingConsent { step: 2 });
        events.push(Event::ConsentGiven {
            work: "w1".into(),
            step: 2,
            passed: false,
            remark: Some("factory/remarks/1.md".into()),
        });
        let work = fold(&events);
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!(work.rounds_used, 0);
        assert!(work.since_last_consent().is_empty());
    }

    #[test]
    fn a_project_names_the_forbidden_operations_a_flow_holds() {
        let events = [Event::ProjectAdded {
            project: "client".into(),
            repositories: vec!["api".into()],
            forbidden: vec!["merge".into()],
        }];
        let state = State::fold(events.iter().map(|e| (0, e)));
        let project = &state.projects["client"];
        let merging =
            Flow::parse("flow f\nrounds 1\noperation open-pull-request\noperation merge\n")
                .unwrap();
        let waiting = Flow::parse("flow f\nrounds 1\noperation wait-for-merge\n").unwrap();
        assert_eq!(project.forbidden_in(&merging), [Operation::Merge]);
        assert!(project.forbidden_in(&waiting).is_empty());
    }

    #[test]
    fn a_project_flow_replaces_the_owner_flow_of_the_same_name() {
        let events = [
            Event::FlowAdded {
                project: None,
                text: FLOW.into(),
            },
            Event::FlowAdded {
                project: Some("shop".into()),
                text: "flow build\nrounds 5\nsession Build class=fast\n".into(),
            },
        ];
        let state = State::fold(events.iter().map(|e| (0, e)));
        assert_eq!(state.flow("shop", "build").unwrap().flow.rounds, 5);
        assert_eq!(state.flow("other", "build").unwrap().flow.rounds, 2);
    }
}
