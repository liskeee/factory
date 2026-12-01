use std::collections::BTreeMap;

use contracts::{
    ExportedFile, Failure, FieldProblem, Reply, Request, Response, StandingAnswerView,
};
use domain::WorkRepository;
use workflow::{Factory, Filing, Keep, Refusal, StepEnd, StepRequest, Visit};

use crate::store::GitStore;
use crate::views;

pub struct Core {
    factory: Factory<GitStore>,
    waiting: BTreeMap<String, String>,
}

impl Core {
    pub fn new(store: workspace::Store) -> Core {
        Core {
            factory: Factory::new(GitStore(store)),
            waiting: BTreeMap::new(),
        }
    }

    pub fn handle(&self, request: Request) -> Response {
        match self.reply(request) {
            Ok(reply) => Response::Ok(reply),
            Err(refusal) => Response::Refused(failure(refusal)),
        }
    }

    pub fn next_request(&self) -> Option<StepRequest> {
        let skip: Vec<String> = self.waiting.keys().cloned().collect();
        match self.factory.next_request(&skip) {
            Ok(request) => request,
            Err(refusal) => {
                eprintln!(
                    "factory-engine: cannot prepare a step: {}",
                    failure(refusal).description
                );
                None
            }
        }
    }

    pub fn finish(&mut self, request: &StepRequest, visit: Result<Visit, String>) -> bool {
        let handed = visit.and_then(|visit| {
            match visit.end {
                StepEnd::Handed(outcome) => self.factory.hand_over(request, outcome),
                StepEnd::Unfinished { reason, .. } => {
                    self.factory
                        .record_unfinished(request, &reason, visit.fresh_starts)
                }
            }
            .map_err(|refusal| failure(refusal).description)
        });
        if let Err(reason) = handed {
            self.waiting.insert(request.work.clone(), reason);
            return false;
        }
        self.factory.state().is_ok_and(|state| {
            state
                .work(&request.work)
                .is_some_and(|work| work.status == domain::Status::Ended)
        })
    }

    fn reply(&self, request: Request) -> Result<Reply, Refusal> {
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
                round,
            } => Reply::Content {
                content: factory.read_file(&work, &path, step.as_deref(), round)?,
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
                Reply::Done
            }
            Request::Retry { work } => {
                factory.retry(&work)?;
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
