use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use contracts::{
    ExportedFile, Failure, FieldProblem, Reply, Request, Response, SentFile, SkillView,
    StandingAnswerView,
};
use domain::{ProjectData, ProjectRepository, Status};
use workflow::{
    Budget, ChosenRepository, Factory, FileEntry, Filing, Keep, Problem, ProjectChange, Refusal,
    RunningTotal, StepEnd, StepRepository, StepRequest, Stopper,
};

use crate::store::GitStore;
use crate::views;

// shortcut: a step that cannot be prepared and a task that gets no thread are tried again every second and hold the
// tasks after them meanwhile; a wait for each work, doubled up to 30 seconds, comes with the retry of the works that
// wait for an executor
const LOOK_AGAIN: Duration = Duration::from_secs(1);

// What a thread of the engine carries out: a step of a work, or the built-in cleanup of a work that ended.
pub enum Task {
    Step(Box<StepRequest>),
    CleanUp {
        work: String,
        repositories: Vec<StepRepository>,
        cancelled: bool,
    },
}

pub struct Core {
    factory: Factory<GitStore>,
    waiting: BTreeMap<String, String>,
    // works whose operation with no time limit comes back to its step at this time; kept in memory
    later: BTreeMap<String, Instant>,
    // when to look for a task again after a look that failed
    look_again: Option<Instant>,
    // cleanups that ran and could not be recorded; tried again when the engine starts again
    unrecorded: BTreeSet<String>,
    // works whose step or cleanup a thread carries out: a work has one task at a time
    in_flight: BTreeSet<String>,
    stop_session: Stopper,
    running_total: RunningTotal,
    budget: Budget,
}

impl Core {
    pub fn new(
        store: workspace::Store,
        stop_session: Stopper,
        running_total: RunningTotal,
        budget: Budget,
    ) -> Core {
        let factory = Factory::new(GitStore(store));
        if let Err(refusal) = factory.close_lost_sessions() {
            eprintln!(
                "factory-engine: cannot end the sessions lost with the engine: {}",
                failure(refusal).description
            );
        }
        Core {
            factory,
            waiting: BTreeMap::new(),
            later: BTreeMap::new(),
            look_again: None,
            unrecorded: BTreeSet::new(),
            in_flight: BTreeSet::new(),
            stop_session,
            running_total,
            budget,
        }
    }

    pub fn record_start(
        &self,
        request: &StepRequest,
        starts: &[domain::RecordedCommit],
    ) -> Result<StepRequest, String> {
        self.factory
            .record_start(request, starts)
            .map_err(|refusal| failure(refusal).description)
    }

    pub fn handle(&mut self, request: Request) -> Response {
        match self.reply(request) {
            Ok(reply) => Response::Ok(reply),
            Err(refusal) => Response::Refused(failure(refusal)),
        }
    }

    // The next task that can start now, with its work marked as in flight until `finish`, `cleaned` or `hand_back`.
    pub fn next_task(&mut self) -> Option<Task> {
        let state = self.factory.state();
        // on every look, one that returns a cleanup too: a time that has passed would keep the engine from waiting
        let now = Instant::now();
        self.later.retain(|_, at| *at > now);
        if let Ok(state) = &state
            && let Some(work) = state.owed_cleanups().find(|work| {
                !self.unrecorded.contains(&work.id) && !self.in_flight.contains(&work.id)
            })
        {
            self.in_flight.insert(work.id.clone());
            return Some(Task::CleanUp {
                work: work.id.clone(),
                cancelled: work.status == Status::Ended { by_owner: true },
                repositories: work
                    .repositories
                    .iter()
                    // only Open pull request pushes: a work that never stood at it has nothing on the hosting
                    .filter(|_| {
                        work.visits
                            .contains_key(domain::Operation::OpenPullRequest.id())
                    })
                    .map(|repository| StepRepository {
                        name: repository.name.clone(),
                        writable: repository.writable,
                        address: repository.address.clone(),
                        base: repository.base.clone(),
                        start: work.starts.get(&repository.name).cloned(),
                        commit: work.commits.get(&repository.name).cloned(),
                    })
                    .collect(),
            });
        }
        self.look_again = None;
        let skip: Vec<String> = self
            .waiting
            .keys()
            .chain(self.later.keys())
            .chain(&self.in_flight)
            .cloned()
            .collect();
        match state.and_then(|state| self.factory.next_request(&state, &skip)) {
            Ok(request) => request.map(|request| {
                self.in_flight.insert(request.work.clone());
                Task::Step(Box::new(request))
            }),
            Err(refusal) => {
                eprintln!(
                    "factory-engine: cannot prepare a step: {}",
                    failure(refusal).description
                );
                self.look_again = Some(now + LOOK_AGAIN);
                None
            }
        }
    }

    // takes back the task of a work that got no thread
    pub fn hand_back(&mut self, work: &str) {
        self.in_flight.remove(work);
        self.look_again = Some(Instant::now() + LOOK_AGAIN);
    }

    // when to look for a task again with no command of the owner and no end of a task
    pub fn next_wake(&self) -> Option<Instant> {
        self.later.values().copied().chain(self.look_again).min()
    }

    pub fn finish(&mut self, request: &StepRequest, end: Result<StepEnd, String>) {
        self.in_flight.remove(&request.work);
        // the session of a work the owner ended was stopped, and its end is dropped
        if self.has_ended(&request.work) {
            return;
        }
        let handed = end.and_then(|end| {
            match end {
                StepEnd::Handed(outcome) => self.factory.hand_over(request, outcome),
                StepEnd::Unfinished {
                    reason,
                    known,
                    usage,
                    stop,
                } => self
                    .factory
                    .record_unfinished(request, &reason, known, usage, stop),
                StepEnd::Stopped(reason) => self.factory.stop_step(request, reason),
                StepEnd::NotYet { after } => {
                    self.later
                        .insert(request.work.clone(), Instant::now() + after);
                    Ok(())
                }
            }
            .map_err(|refusal| failure(refusal).description)
        });
        if let Err(reason) = handed {
            self.waiting.insert(request.work.clone(), reason);
        }
    }

    pub fn cleaned(&mut self, work: &str, left: Vec<String>) {
        self.in_flight.remove(work);
        if let Err(refusal) = self.factory.record_cleanup(work, left) {
            eprintln!(
                "factory-engine: cannot record the cleanup of {work}: {}",
                failure(refusal).description
            );
            self.unrecorded.insert(work.to_string());
        }
    }

    fn has_ended(&self, work: &str) -> bool {
        self.factory
            .state()
            .is_ok_and(|state| state.work(work).is_some_and(|work| work.status.is_ended()))
    }

    // the step and the visit whose files rest on the executor, if any
    pub fn unfinished_step(&self, work: &str) -> Result<Option<(String, u32)>, Refusal> {
        let state = self.factory.state()?;
        let known = state.work(work).ok_or_else(|| unknown_work(work))?;
        Ok(known
            .unfinished_step()
            .map(|(step, visit)| (step.to_string(), visit)))
    }

    fn reply(&mut self, request: Request) -> Result<Reply, Refusal> {
        let factory = &self.factory;
        Ok(match request {
            Request::AddProject {
                project,
                repositories,
                forbidden,
            } => {
                factory.add_project(ProjectData {
                    project,
                    repositories: repositories.into_iter().map(repository).collect(),
                    forbidden,
                    ..ProjectData::default()
                })?;
                Reply::Done
            }
            Request::SetRepository {
                project,
                repository: setting,
            } => change(
                factory,
                &project,
                ProjectChange::Repository(repository(setting)),
            )?,
            Request::SetForbidden { project, forbidden } => {
                change(factory, &project, ProjectChange::Forbidden(forbidden))?
            }
            Request::SetToolchains {
                project,
                toolchains,
            } => change(factory, &project, ProjectChange::Toolchains(toolchains))?,
            Request::SetHostTools {
                project,
                host_tools,
            } => change(factory, &project, ProjectChange::HostTools(host_tools))?,
            Request::SetHarness { project, harness } => {
                change(factory, &project, ProjectChange::Harness(harness))?
            }
            Request::SetDefaultFlow { project, flow } => {
                change(factory, &project, ProjectChange::DefaultFlow(flow))?
            }
            Request::ShowProject { project } => {
                let state = factory.state()?;
                Reply::Project(Box::new(views::project_view(workflow::known_project(
                    &state, &project,
                )?)))
            }
            Request::AddFlow { project, text } => Reply::FlowAdded {
                flow: factory.add_flow(project.as_deref(), &text)?,
            },
            Request::ShowFlow { flow, project } => {
                let state = factory.state()?;
                let defined = match &project {
                    Some(project) => {
                        workflow::known_project(&state, project)?;
                        state.flow(project, &flow)
                    }
                    None => state.owner_flows.get(&flow),
                };
                let Some(defined) = defined else {
                    return Err(Refusal::Problems(vec![Problem {
                        code: "unknown-flow",
                        field: Some("flow"),
                        description: match &project {
                            Some(project) => format!("no flow `{flow}` for project `{project}`"),
                            None => format!("no flow `{flow}` in the owner's library"),
                        },
                    }]));
                };
                Reply::Flow {
                    flow,
                    project,
                    text: defined.text.clone(),
                }
            }
            Request::SetOwnerDefaultFlow { flow } => {
                factory.set_default_flow(&flow)?;
                Reply::Done
            }
            Request::AddSkill {
                project,
                skill,
                files,
            } => {
                factory.add_skill(project.as_deref(), &skill, entries(files))?;
                Reply::SkillAdded { skill }
            }
            Request::ListSkills { project } => {
                let state = factory.state()?;
                if let Some(project) = &project {
                    workflow::known_project(&state, project)?;
                }
                Reply::Skills {
                    skills: state
                        .skills
                        .into_iter()
                        .filter(|(level, _)| {
                            project.is_none() || level.is_none() || *level == project
                        })
                        .map(|(project, skill)| SkillView { skill, project })
                        .collect(),
                }
            }
            Request::SetInstructions {
                project,
                repository,
                text,
            } => {
                factory.set_instructions(&project, &repository, text.into_bytes())?;
                Reply::Done
            }
            Request::AddStandingAnswer { project, text } => Reply::StandingAnswerAdded {
                id: factory.add_standing_answer(project.as_deref(), &text)?,
            },
            Request::ListStandingAnswers { project } => Reply::StandingAnswers {
                answers: factory
                    .state()?
                    .standing_answers
                    .into_iter()
                    .filter(|answer| {
                        project.is_none() || answer.project.is_none() || answer.project == project
                    })
                    .map(|answer| StandingAnswerView {
                        id: answer.id,
                        project: answer.project,
                        text: answer.text,
                    })
                    .collect(),
            },
            Request::RemoveStandingAnswer { id } => {
                factory.remove_standing_answer(id)?;
                Reply::Done
            }
            Request::FileWork {
                project,
                flow,
                harness,
                earlier,
                repositories,
                request,
                attachments,
            } => {
                let repositories = repositories
                    .into_iter()
                    .map(|choice| ChosenRepository {
                        name: choice.name,
                        writable: choice.writable,
                        base: choice.base,
                    })
                    .collect();
                let work = factory.file_work(Filing {
                    project,
                    flow,
                    harness,
                    earlier,
                    repositories,
                    request,
                    attachments: entries(attachments),
                })?;
                Reply::WorkFiled { work }
            }
            Request::ShowWork { work } => {
                let state = factory.state()?;
                let work = state.work(&work).ok_or_else(|| unknown_work(&work))?;
                let tokens = (self.running_total)(&work.id);
                Reply::Work(Box::new(views::work_view(
                    work,
                    &self.waiting,
                    (self.budget)(&work.id),
                    tokens,
                    now(),
                    &views::harness_descriptions(&state),
                )))
            }
            Request::ListWorks { project, all } => {
                let state = factory.state()?;
                if let Some(project) = &project {
                    workflow::known_project(&state, project)?;
                }
                Reply::Works {
                    works: state
                        .works
                        .iter()
                        .filter(|work| all || !work.status.is_ended())
                        .filter(|work| project.as_ref().is_none_or(|name| *name == work.project))
                        .map(|work| views::work_line(work, &self.waiting, (self.budget)(&work.id)))
                        .collect(),
                }
            }
            Request::UnfinishedFiles { .. } => {
                unreachable!("the server answers it with the core free")
            }
            Request::ListFiles { work } => {
                let state = factory.state()?;
                let work = state.work(&work).ok_or_else(|| unknown_work(&work))?;
                Reply::Files {
                    files: views::file_views(work),
                }
            }
            Request::ReadFile {
                work,
                path,
                step,
                visit,
            } => Reply::Content {
                content: factory.read_file(&work, &path, step.as_deref(), visit)?,
            },
            Request::ExportWork { work } => {
                factory
                    .state()?
                    .work(&work)
                    .ok_or_else(|| unknown_work(&work))?;
                let files = factory
                    .folder(&work)?
                    .into_iter()
                    .map(|file| ExportedFile {
                        path: file.path,
                        content: file.content,
                    })
                    .collect();
                Reply::Export { files }
            }
            Request::Answer {
                work,
                text,
                keep,
                attachments,
            } => {
                let keep = keep.map(|keep| match keep {
                    contracts::Keep::Project => Keep::Project,
                    contracts::Keep::All => Keep::All,
                });
                factory.answer(&work, &text, keep, entries(attachments))?;
                Reply::Done
            }
            Request::Consent {
                work,
                passed,
                remark,
                attachments,
            } => {
                factory.consent(&work, passed, remark.as_deref(), entries(attachments))?;
                Reply::Done
            }
            Request::Remark {
                work,
                text,
                attachments,
            } => {
                factory.remark(&work, &text, entries(attachments))?;
                Reply::Done
            }
            Request::Retry { work, rounds } => {
                factory.retry(&work, rounds)?;
                Reply::Done
            }
            Request::Back {
                work,
                to,
                remark,
                attachments,
            } => {
                factory.back(&work, &to, &remark, entries(attachments))?;
                Reply::Done
            }
            Request::Pass { work } => {
                factory.pass(&work)?;
                Reply::Done
            }
            Request::End { work } => {
                factory.end(&work)?;
                (self.stop_session)(&work);
                Reply::Done
            }
            Request::ChangeFlow { work, flow, at } => {
                factory.change_flow(&work, &flow, at.as_deref())?;
                Reply::Done
            }
            Request::Pending { project } => Reply::Pending {
                decisions: factory
                    .state()?
                    .works
                    .iter()
                    .filter(|work| {
                        project
                            .as_ref()
                            .is_none_or(|project| &work.project == project)
                    })
                    .filter_map(views::pending)
                    .collect(),
            },
            Request::ListFlows { project, harness } => {
                let state = factory.state()?;
                if let Some(project) = &project {
                    workflow::known_project(&state, project)?;
                }
                // the cost is counted for the harness named, or else the active harness of the project
                let harness = harness.or_else(|| {
                    project
                        .as_ref()
                        .and_then(|project| state.projects.get(project))
                        .and_then(|project| project.data.harness.clone())
                });
                let flows = views::flow_views(&state, project.as_deref(), harness.as_deref());
                Reply::Flows {
                    project,
                    harness,
                    flows,
                }
            }
            Request::AddHarness { text } => Reply::HarnessAdded {
                harness: factory.add_harness(&text)?,
            },
            Request::ListHarnesses => {
                let state = factory.state()?;
                Reply::Harnesses {
                    harnesses: views::harness_descriptions(&state)
                        .iter()
                        .map(|harness| views::harness_view(&state, harness))
                        .collect(),
                }
            }
            Request::ShowHarness { harness } => {
                let state = factory.state()?;
                let described = views::harness_descriptions(&state);
                let Some(described) = described.iter().find(|known| known.name == harness) else {
                    return Err(Refusal::Problems(vec![workflow::Problem {
                        code: "unknown-harness",
                        field: Some("harness"),
                        description: format!("no harness `{harness}`"),
                    }]));
                };
                Reply::Harness(Box::new(views::harness_view(&state, described)))
            }
            Request::NameHarnessProgram { .. } | Request::ShowHarnessProgram { .. } => {
                return Err(Refusal::Problems(vec![workflow::Problem {
                    code: "wrong-channel",
                    field: None,
                    description:
                        "the location of a harness program belongs to the executor of its machine"
                            .into(),
                }]));
            }
        })
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn unknown_work(work: &str) -> Refusal {
    Refusal::Problems(vec![workflow::Problem {
        code: "unknown-work",
        field: Some("work"),
        description: format!("no work `{work}`"),
    }])
}

pub fn failure(refusal: Refusal) -> Failure {
    match refusal {
        Refusal::Problems(problems) => Failure {
            code: if problems.len() == 1 {
                problems[0].code.to_string()
            } else {
                "refused".into()
            },
            description: problems
                .iter()
                .map(|problem| problem.description.as_str())
                .collect::<Vec<_>>()
                .join("; "),
            retry_safe: false,
            problems: problems
                .into_iter()
                .map(|problem| FieldProblem {
                    code: problem.code.into(),
                    field: problem.field.map(str::to_string),
                    description: problem.description,
                })
                .collect(),
        },
        Refusal::Store(error) => Failure {
            code: "store-failed".into(),
            description: error,
            retry_safe: false,
            problems: Vec::new(),
        },
    }
}

fn entries(files: Vec<SentFile>) -> Vec<FileEntry> {
    files
        .into_iter()
        .map(|file| FileEntry {
            path: file.path,
            content: file.content,
        })
        .collect()
}

fn repository(setting: contracts::RepositorySetting) -> ProjectRepository {
    ProjectRepository {
        name: setting.name,
        address: setting.address,
        base: setting.base,
    }
}

fn change(
    factory: &Factory<GitStore>,
    project: &str,
    change: ProjectChange,
) -> Result<Reply, Refusal> {
    factory.change_project(project, change)?;
    Ok(Reply::Done)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn a_task_that_got_no_thread_is_handed_out_again() {
        let root = std::env::temp_dir().join(format!("factory-engine-core-{}", std::process::id()));
        let store = workspace::Store::open(&root).unwrap();
        let none = || Arc::new(|_: &str| None);
        let mut core = Core::new(store, Arc::new(|_| {}), none(), none());
        for request in [
            Request::AddProject {
                project: "bookshop".into(),
                repositories: vec![contracts::RepositorySetting {
                    name: "api".into(),
                    address: "github:owner/api".into(),
                    base: "main".into(),
                }],
                forbidden: Vec::new(),
            },
            Request::AddFlow {
                project: None,
                text: "flow quick\nrounds 1\nsession Build class=standard\n".into(),
            },
            Request::FileWork {
                project: "bookshop".into(),
                flow: Some("quick".into()),
                harness: Some("stand-in".into()),
                earlier: None,
                repositories: Vec::new(),
                request: "Add price alerts.".into(),
                attachments: Vec::new(),
            },
        ] {
            let response = core.handle(request);
            assert!(matches!(response, Response::Ok(_)), "{response:?}");
        }
        let handed_out = |core: &mut Core| matches!(core.next_task(), Some(Task::Step(_)));
        assert!(handed_out(&mut core));
        assert!(!handed_out(&mut core), "the step of w1 is in flight");
        assert_eq!(core.next_wake(), None);

        core.hand_back("w1");
        assert!(
            core.next_wake().is_some(),
            "the engine looks again by itself"
        );
        let Some(Task::Step(request)) = core.next_task() else {
            panic!("the step of w1 is in flight still");
        };
        assert_eq!(core.next_wake(), None);

        // the owner ends the work with its next poll due, and the cleanup gets no thread
        let after = Duration::ZERO;
        core.finish(&request, Ok(StepEnd::NotYet { after }));
        core.handle(Request::End { work: "w1".into() });
        assert!(matches!(core.next_task(), Some(Task::CleanUp { .. })));
        let refused = Instant::now();
        core.hand_back("w1");
        assert!(
            core.next_wake() >= Some(refused + LOOK_AGAIN),
            "the engine looks again after a while, not at once"
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
