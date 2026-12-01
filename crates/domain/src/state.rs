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
    pub visit: u32,
    pub verdict: Verdict,
    pub files: Vec<String>,
    pub commits: Vec<RecordedCommit>,
    pub record: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Retry,
    Back,
    Pass,
    End,
}

impl Command {
    pub fn id(self) -> &'static str {
        match self {
            Command::Retry => "retry",
            Command::Back => "back",
            Command::Pass => "pass",
            Command::End => "end",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Step(StepRun),
    Unfinished {
        step: usize,
        visit: u32,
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
    Remark {
        file: String,
    },
    Stop {
        step: usize,
        reason: StopReason,
    },
    Command {
        command: Command,
        step: usize,
        description: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    RoundLimit,
    NoWayBack,
    Unfinished,
}

impl StopReason {
    pub fn id(self) -> &'static str {
        match self {
            StopReason::RoundLimit => "round-limit",
            StopReason::NoWayBack => "no-way-back",
            StopReason::Unfinished => "unfinished",
        }
    }

    // the commands the stop takes, in the order the owner reads them
    pub fn takes(self) -> &'static [Command] {
        match self {
            StopReason::RoundLimit => &[Command::Retry, Command::Back, Command::Pass, Command::End],
            StopReason::NoWayBack | StopReason::Unfinished => {
                &[Command::Retry, Command::Back, Command::End]
            }
        }
    }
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
    Ended {
        by_owner: bool,
    },
}

impl Status {
    pub fn is_ended(&self) -> bool {
        matches!(self, Status::Ended { .. })
    }

    pub fn step(&self) -> Option<usize> {
        match self {
            Status::Ready { step }
            | Status::WaitingAnswer { step, .. }
            | Status::WaitingConsent { step }
            | Status::Stopped { step, .. } => Some(*step),
            Status::Ended { .. } => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    Filing,
    Step { step: usize, visit: u32 },
    Answer,
    Remark,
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
    // how many times the work arrived at each step
    pub visits: Vec<u32>,
    pub rounds_used: u32,
    pub commits: BTreeMap<String, String>,
    pub status: Status,
}

impl Work {
    pub fn visit(&self, step: usize) -> u32 {
        self.visits.get(step).copied().unwrap_or(0)
    }

    pub fn files(&self) -> BTreeMap<String, Origin> {
        let mut files = BTreeMap::from([(REQUEST_FILE.to_string(), Origin::Filing)]);
        for entry in &self.history {
            match entry {
                Entry::Step(run) => {
                    for file in &run.files {
                        let origin = Origin::Step {
                            step: run.step,
                            visit: run.visit,
                        };
                        files.insert(file.clone(), origin);
                    }
                }
                Entry::Consent {
                    remark: Some(file), ..
                } => {
                    files.insert(file.clone(), Origin::Remark);
                }
                Entry::Remark { file } => {
                    files.insert(file.clone(), Origin::Remark);
                }
                Entry::Answer { file } => {
                    files.insert(file.clone(), Origin::Answer);
                }
                Entry::Consent { remark: None, .. }
                | Entry::Unfinished { .. }
                | Entry::Stop { .. }
                | Entry::Command { .. } => {}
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

    pub fn last_run_of(&self, step: usize, visit: Option<u32>) -> Option<&StepRun> {
        self.history.iter().rev().find_map(|entry| match entry {
            Entry::Step(run) if run.step == step && visit.is_none_or(|v| v == run.visit) => {
                Some(run)
            }
            _ => None,
        })
    }

    fn enter(&mut self, step: usize) {
        if let Some(visits) = self.visits.get_mut(step) {
            *visits += 1;
        }
        self.status = match self.flow.steps.get(step) {
            None => Status::Ended { by_owner: false },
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
                None => self.stop(step, StopReason::NoWayBack),
                // a limit of N allows N ways back; the work stops at the next step not passed
                Some(_) if self.rounds_used >= self.flow.rounds => {
                    self.stop(step, StopReason::RoundLimit)
                }
                Some(back) => {
                    self.rounds_used += 1;
                    self.enter(back);
                }
            },
        }
    }

    fn stop(&mut self, step: usize, reason: StopReason) {
        self.history.push(Entry::Stop { step, reason });
        self.status = Status::Stopped { step, reason };
    }

    fn command(&mut self, command: Command, step: usize, description: String) {
        self.history.push(Entry::Command {
            command,
            step,
            description,
        });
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
                    harness,
                    earlier,
                    repositories,
                    history: Vec::new(),
                    visits: vec![0; flow.steps.len()],
                    flow,
                    rounds_used: 0,
                    commits: BTreeMap::new(),
                    status: Status::Ended { by_owner: false },
                };
                work.enter(0);
                self.works.push(work);
            }
            Event::StepEnded {
                work,
                step,
                verdict,
                files,
                commits,
            } => {
                if let Some(work) = self.work_mut(&work) {
                    work.end_step(StepRun {
                        step,
                        visit: work.visit(step),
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
                fresh_starts,
                reason,
            } => {
                if let Some(work) = self.work_mut(&work) {
                    work.history.push(Entry::Unfinished {
                        step,
                        visit: work.visit(step),
                        fresh_starts,
                        reason,
                    });
                    work.stop(step, StopReason::Unfinished);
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
            Event::WorkRetried { work, rounds } => {
                if let Some(work) = self.work_mut(&work)
                    && let Status::Stopped { step, reason } = work.status
                {
                    match (reason, work.flow.steps[step].back) {
                        (StopReason::RoundLimit, Some(back)) => {
                            let more = rounds.unwrap_or(1);
                            let rounds = if more == 1 { "round" } else { "rounds" };
                            work.command(Command::Retry, step, format!("{more} more {rounds}"));
                            // the way back the limit held is taken now and uses one of the new rounds
                            work.flow.rounds += more;
                            work.rounds_used += 1;
                            work.enter(back);
                        }
                        _ => {
                            work.command(Command::Retry, step, String::new());
                            work.enter(step);
                        }
                    }
                }
            }
            Event::WorkSentBack { work, to, remark } => {
                if let Some(work) = self.work_mut(&work)
                    && let Status::Stopped { step, .. } = work.status
                    && let Some(target) = work.flow.steps.get(to)
                {
                    let description = format!("to {}", target.name);
                    work.command(Command::Back, step, description);
                    work.history.push(Entry::Remark { file: remark });
                    work.enter(to);
                }
            }
            Event::StepPassedByOwner { work } => {
                if let Some(work) = self.work_mut(&work)
                    && let Status::Stopped { step, .. } = work.status
                {
                    work.command(Command::Pass, step, String::new());
                    work.enter(step + 1);
                }
            }
            Event::WorkEnded { work } => {
                if let Some(work) = self.work_mut(&work)
                    && let Some(step) = work.status.step()
                {
                    work.command(Command::End, step, String::new());
                    work.status = Status::Ended { by_owner: true };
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

    fn ended(step: usize, verdict: Verdict) -> Event {
        Event::StepEnded {
            work: "w1".into(),
            step,
            verdict,
            files: vec!["steps/report.md".into()],
            commits: (step == 0)
                .then(|| RecordedCommit {
                    repository: "api".into(),
                    commit: "build".into(),
                })
                .into_iter()
                .collect(),
        }
    }

    // Build passes and Review does not, `times` times
    fn reviews_not_passed(times: usize) -> Vec<Event> {
        let mut events = filed();
        for _ in 0..times {
            events.push(ended(0, Verdict::Passed));
            events.push(ended(1, not_passed()));
        }
        events
    }

    fn stopped(step: usize, reason: StopReason) -> Status {
        Status::Stopped { step, reason }
    }

    fn commands(work: &Work) -> Vec<(Command, usize, &str)> {
        work.history
            .iter()
            .filter_map(|entry| match entry {
                Entry::Command {
                    command,
                    step,
                    description,
                } => Some((*command, *step, description.as_str())),
                _ => None,
            })
            .collect()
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
        let work = fold(&reviews_not_passed(1));
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!(work.rounds_used, 1);
        assert_eq!(work.visit(0), 2, "every way back makes a new visit");
        assert_eq!(work.visit(1), 1);
        assert_eq!(work.commits["api"], "build");
    }

    #[test]
    fn a_limit_of_two_rounds_allows_two_ways_back_and_stops_at_the_third() {
        let work = fold(&reviews_not_passed(2));
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!(work.rounds_used, 2);

        let work = fold(&reviews_not_passed(3));
        assert_eq!(work.status, stopped(1, StopReason::RoundLimit));
        assert_eq!(work.rounds_used, 2);
        assert_eq!(
            work.history.last(),
            Some(&Entry::Stop {
                step: 1,
                reason: StopReason::RoundLimit
            })
        );
    }

    #[test]
    fn a_retry_at_the_round_limit_gives_rounds_and_takes_the_way_back() {
        let mut events = reviews_not_passed(3);
        events.push(Event::WorkRetried {
            work: "w1".into(),
            rounds: None,
        });
        let work = fold(&events);
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!((work.rounds_used, work.flow.rounds), (3, 3));
        assert_eq!(commands(&work), [(Command::Retry, 1, "1 more round")]);

        events.push(ended(0, Verdict::Passed));
        events.push(ended(1, not_passed()));
        assert_eq!(fold(&events).status, stopped(1, StopReason::RoundLimit));

        events.push(Event::WorkRetried {
            work: "w1".into(),
            rounds: Some(3),
        });
        let work = fold(&events);
        assert_eq!((work.rounds_used, work.flow.rounds), (4, 6));
    }

    #[test]
    fn a_retry_at_another_stop_runs_the_stopped_step_in_a_new_visit() {
        let mut events = filed();
        events.push(ended(0, not_passed()));
        events.push(Event::WorkRetried {
            work: "w1".into(),
            rounds: None,
        });
        let work = fold(&events);
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!(work.visit(0), 2);
        assert_eq!((work.rounds_used, work.flow.rounds), (0, 2));
    }

    #[test]
    fn the_owner_sends_a_stopped_work_back_with_a_remark_and_no_round() {
        let mut events = reviews_not_passed(3);
        events.push(Event::WorkSentBack {
            work: "w1".into(),
            to: 0,
            remark: "factory/remarks/1.md".into(),
        });
        let work = fold(&events);
        assert_eq!(work.status, Status::Ready { step: 0 });
        assert_eq!(work.rounds_used, 2);
        assert_eq!(commands(&work), [(Command::Back, 1, "to Build")]);
        assert_eq!(work.files()["factory/remarks/1.md"], Origin::Remark);
    }

    #[test]
    fn the_owner_passes_the_step_that_stopped_at_the_round_limit() {
        let mut events = reviews_not_passed(3);
        events.push(Event::StepPassedByOwner { work: "w1".into() });
        let work = fold(&events);
        assert_eq!(work.status, Status::WaitingConsent { step: 2 });
        assert_eq!(commands(&work), [(Command::Pass, 1, "")]);
        assert!(
            matches!(
                work.last_run_of(1, None).unwrap().verdict,
                Verdict::NotPassed { .. }
            ),
            "the step keeps the verdict it ended with"
        );
    }

    #[test]
    fn the_owner_ends_a_work_in_any_state() {
        for mut events in [filed(), reviews_not_passed(3)] {
            events.push(Event::WorkEnded { work: "w1".into() });
            let work = fold(&events);
            assert_eq!(work.status, Status::Ended { by_owner: true });
            assert_eq!(commands(&work).last().unwrap().0, Command::End);
        }
    }

    #[test]
    fn each_stop_takes_only_the_commands_that_make_sense_for_it() {
        use Command::{Back, End, Pass, Retry};
        assert_eq!(StopReason::RoundLimit.takes(), [Retry, Back, Pass, End]);
        assert_eq!(StopReason::NoWayBack.takes(), [Retry, Back, End]);
        assert_eq!(StopReason::Unfinished.takes(), [Retry, Back, End]);
    }

    #[test]
    fn a_session_step_with_no_back_step_that_does_not_pass_stops_the_work() {
        let mut events = filed();
        events.push(ended(0, not_passed()));
        let work = fold(&events);
        assert_eq!(work.status, stopped(0, StopReason::NoWayBack));
        assert_eq!(work.rounds_used, 0);
    }

    #[test]
    fn an_unfinished_step_stops_the_work_without_using_a_round() {
        let mut events = filed();
        events.push(Event::StepUnfinished {
            work: "w1".into(),
            step: 0,
            fresh_starts: 2,
            reason: "no result file".into(),
        });
        let work = fold(&events);
        assert_eq!(work.status, stopped(0, StopReason::Unfinished));
        assert_eq!(work.rounds_used, 0);
    }

    #[test]
    fn a_question_waits_and_an_answer_runs_the_step_again() {
        let mut events = filed();
        let question = Verdict::Question {
            question: "Which?".into(),
            recommendation: Some("A".into()),
        };
        events.push(ended(0, question));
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
        assert_eq!(
            work.visit(0),
            1,
            "the session after an answer continues the visit"
        );
        assert_eq!(work.files()["factory/answers/1.md"], Origin::Answer);
    }

    #[test]
    fn a_consent_not_passed_sends_back_without_using_a_round() {
        let mut events = filed();
        events.push(ended(0, Verdict::Passed));
        events.push(ended(1, Verdict::Passed));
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
