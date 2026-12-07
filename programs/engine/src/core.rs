use std::collections::{BTreeMap, VecDeque};

use contracts::{
    ExportedFile, Failure, FieldProblem, Reply, Request, Response, StandingAnswerView,
};
use domain::WorkRepository;
use workflow::{Factory, Filing, Keep, Refusal, StepEnd, StepRepository, StepRequest};

use crate::store::GitStore;
use crate::views;

// What the walker does next: a step of a work, or the built-in cleanup of a work that ended.
pub enum Task {
    Step(Box<StepRequest>),
    CleanUp {
        work: String,
        repositories: Vec<StepRepository>,
    },
}

pub struct Core {
    factory: Factory<GitStore>,
    waiting: BTreeMap<String, String>,
    // shortcut: the works whose cleanup is owed are kept in memory, so a restart of the engine drops them; the cleanup becomes an event of the store with the slice that records what it left.
    ended: VecDeque<String>,
}

impl Core {
    pub fn new(store: workspace::Store) -> Core {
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
            ended: VecDeque::new(),
        }
    }

    pub fn record_start(&self, request: &StepRequest) -> Result<(), String> {
        self.factory
            .record_start(request)
            .map_err(|refusal| failure(refusal).description)
    }

    pub fn handle(&mut self, request: Request) -> Response {
        match self.reply(request) {
            Ok(reply) => Response::Ok(reply),
            Err(refusal) => Response::Refused(failure(refusal)),
        }
    }

    pub fn next_task(&mut self) -> Option<Task> {
        while let Some(work) = self.ended.pop_front() {
            if let Ok(state) = self.factory.state()
                && let Some(work) = state.work(&work)
            {
                return Some(Task::CleanUp {
                    work: work.id.clone(),
                    repositories: work
                        .repositories
                        .iter()
                        .map(|repository| StepRepository {
                            name: repository.name.clone(),
                            writable: repository.writable,
                            commit: work.commits.get(&repository.name).cloned(),
                        })
                        .collect(),
                });
            }
        }
        let skip: Vec<String> = self.waiting.keys().cloned().collect();
        match self.factory.next_request(&skip) {
            Ok(request) => request.map(|request| Task::Step(Box::new(request))),
            Err(refusal) => {
                eprintln!(
                    "factory-engine: cannot prepare a step: {}",
                    failure(refusal).description
                );
                None
            }
        }
    }

    pub fn finish(&mut self, request: &StepRequest, end: Result<StepEnd, String>) {
        // shortcut: the session of a work the owner ended runs to its end and its result is dropped here; the engine stops such a session with the slice that ends a running work.
        if self.has_ended(&request.work) {
            return;
        }
        let handed = end.and_then(|end| {
            match end {
                StepEnd::Handed(outcome) => self.factory.hand_over(request, outcome),
                StepEnd::Unfinished { reason, known } => {
                    self.factory.record_unfinished(request, &reason, known)
                }
                StepEnd::Stopped(reason) => self.factory.stop_step(request, reason),
            }
            .map_err(|refusal| failure(refusal).description)
        });
        match handed {
            Err(reason) => {
                self.waiting.insert(request.work.clone(), reason);
            }
            Ok(()) => self.owe_cleanup(&request.work),
        }
    }

    fn has_ended(&self, work: &str) -> bool {
        self.factory
            .state()
            .is_ok_and(|state| state.work(work).is_some_and(|work| work.status.is_ended()))
    }

    // A work ends at a step the walker ran, at a consent, at a `pass` or at an `end`.
    fn owe_cleanup(&mut self, work: &str) {
        if self.has_ended(work) {
            self.ended.push_back(work.to_string());
        }
    }

    fn reply(&mut self, request: Request) -> Result<Reply, Refusal> {
        let factory = &self.factory;
        Ok(match request {
            Request::AddProject {
                project,
                repositories,
                forbidden,
            } => {
                factory.add_project(&project, repositories, forbidden)?;
                Reply::Done
            }
            Request::AddFlow { project, text } => Reply::FlowAdded {
                flow: factory.add_flow(project.as_deref(), &text)?,
            },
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
            } => {
                let repositories = repositories
                    .into_iter()
                    .map(|choice| WorkRepository {
                        name: choice.name,
                        writable: choice.writable,
                    })
                    .collect();
                let work = factory.file_work(Filing {
                    project,
                    flow,
                    harness,
                    earlier,
                    repositories,
                    request,
                })?;
                Reply::WorkFiled { work }
            }
            Request::ShowWork { work } => {
                let state = factory.state()?;
                let work = state.work(&work).ok_or_else(|| unknown_work(&work))?;
                Reply::Work(Box::new(views::work_view(work, &self.waiting)))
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
            Request::Answer { work, text, keep } => {
                let keep = keep.map(|keep| match keep {
                    contracts::Keep::Project => Keep::Project,
                    contracts::Keep::All => Keep::All,
                });
                factory.answer(&work, &text, keep)?;
                Reply::Done
            }
            Request::Consent {
                work,
                passed,
                remark,
            } => {
                factory.consent(&work, passed, remark.as_deref())?;
                self.owe_cleanup(&work);
                Reply::Done
            }
            Request::Retry { work, rounds } => {
                factory.retry(&work, rounds)?;
                Reply::Done
            }
            Request::Back { work, to, remark } => {
                factory.back(&work, &to, &remark)?;
                Reply::Done
            }
            Request::Pass { work } => {
                factory.pass(&work)?;
                self.owe_cleanup(&work);
                Reply::Done
            }
            Request::End { work } => {
                factory.end(&work)?;
                self.owe_cleanup(&work);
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
        })
    }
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
