mod arguments;
mod client;
mod install;
mod interrupt;
mod output;
mod receipts;
mod restore;

use std::fs;
use std::io::{self, BufReader, Write};
use std::num::NonZeroU32;
use std::os::unix::net::UnixStream;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use contracts::{
    CLIENT, ChannelError, ClassEntry, EngineView, ExecutorView, Failure, FieldProblem, Instance,
    Keep, Reply, RepositoryChoice, RepositorySetting, Request, RequestRefusal, Response, SentFile,
    Service, StatusView, receive_message,
};

use arguments::Arguments;
use interrupt::Interrupt;

const HELP: &str = "factory - the native Software Factory

Entry points:
  factory install --from <directory>        set up this machine from a local build
  factory status                            the engine, the executor, the store and the last backup
  factory check                             the readiness of this machine
  factory pending                           decisions waiting for the owner

  factory project add|repository|order|forbid|toolchains|host-tools|harness|flow|show ...
  factory flow add|default|show|list ...    flows of the library and of a project
  factory skill add|list ...                skills of the library and of a project
  factory instructions set <project> <repository> <file>
  factory answers add|list|remove ...       standing answers
  factory harness add|program|list|show|class|limit|resume ...

  factory work file <project> <request>     file a work
  factory work list|show|files|read|export ...
  factory answer <work> <text>              answer a question or decline a flow proposal
  factory consent <work> pass|fail          end a consent step
  factory work remark <work> <text>         send a remark to a work
  factory work retry|back|pass|end <work>   answer a stop, or end a work
  factory work flow|repository|harness <work> ...

  factory engine start|stop|status|interrupt|autostart
  factory executor start|stop|status|resume|autostart
  factory suspend | factory resume
  factory backup <path> | factory restore <file>
  factory update <component>... --from <directory>
  factory receipt show|list                 commands sent and their outcome

Every command takes --json. The commands that move a work take --wait.
";

enum Plan {
    Send {
        request: Request,
        done: String,
        wait_for: Option<String>,
    },
    Export {
        work: String,
        directory: String,
    },
    // starts the `engine` or the `executor`
    Start {
        program: &'static str,
    },
    // stops one of the two
    Stop {
        program: &'static str,
        wait: bool,
    },
    Interrupt,
    // of the engine, of the executor or of both
    ShowStatus {
        of_engine: bool,
        of_executor: bool,
    },
    ResumeExecutor,
    Install {
        build: String,
    },
    Update {
        components: Vec<&'static str>,
        build: String,
    },
    Restore {
        file: String,
    },
    // of the `engine` or the `executor` at login
    Autostart {
        program: &'static str,
        on: bool,
    },
    ShowReceipt {
        identity: String,
    },
    ListReceipts,
}

// Why a command sent nothing: the owner wrote it wrong, or this program could not carry it out.
enum Fault {
    Usage(String),
    Failed(RequestRefusal),
}

impl From<String> for Fault {
    fn from(usage: String) -> Fault {
        Fault::Usage(usage)
    }
}

impl From<&str> for Fault {
    fn from(usage: &str) -> Fault {
        Fault::Usage(usage.into())
    }
}

impl From<Failure> for Fault {
    fn from(failure: Failure) -> Fault {
        Fault::Failed(failure.into())
    }
}

impl From<RequestRefusal> for Fault {
    fn from(refusal: RequestRefusal) -> Fault {
        Fault::Failed(refusal)
    }
}

fn main() -> ExitCode {
    // an argument that is not UTF-8 is one no command takes; `--json` beside it is read all the same
    let mut words = Vec::new();
    let mut not_utf8 = None;
    for argument in std::env::args_os().skip(1) {
        match argument.into_string() {
            Ok(word) => words.push(word),
            Err(argument) => {
                not_utf8.get_or_insert(argument);
            }
        }
    }
    let mut arguments = Arguments::new(words);
    let json = arguments.flag("--json");
    // that of a command that changes the store, once it has left this program
    let mut identity = None;
    let done = match (Instance::from_env(), not_utf8) {
        (Err(refused), _) => Err(client::local(refused).into()),
        (_, Some(argument)) => Err(Fault::Usage(format!(
            "the argument `{}` is not UTF-8",
            argument.to_string_lossy()
        ))),
        _ if arguments.is_empty() => output::write(HELP.as_bytes())
            .map(|_| ExitCode::SUCCESS)
            .map_err(Fault::from),
        (Ok(instance), _) => {
            plan(&mut arguments).and_then(|plan| Ok(run(&instance, plan, &mut identity, json)?))
        }
    };
    match done {
        Ok(code) => code,
        Err(Fault::Usage(usage)) => {
            // a failure that cannot be written, to either stream, is told by the status alone
            if json {
                let failure = Failure {
                    code: "usage".into(),
                    description: usage,
                    retry_safe: false,
                    problems: Vec::new(),
                };
                let _ = output::json(&Response::Refused(failure.into()), None);
            } else {
                let _ = write!(io::stderr(), "factory: {usage}\n\n{HELP}");
            }
            ExitCode::from(2)
        }
        Err(Fault::Failed(failure)) => {
            let status = if failure.code == "wait-interrupted" {
                130
            } else {
                1
            };
            if json {
                let _ = output::json(&Response::Refused(failure), identity.as_deref());
            } else {
                let _ = writeln!(
                    io::stderr(),
                    "factory: refused ({}): {}",
                    failure.code,
                    failure.description
                );
                for problem in &failure.problems {
                    let field = problem.field.as_deref().unwrap_or("-");
                    let _ = writeln!(
                        io::stderr(),
                        "  {field}: {} ({})",
                        problem.description,
                        problem.code
                    );
                }
            }
            ExitCode::from(status)
        }
    }
}

fn send(request: Request, done: String) -> Plan {
    Plan::Send {
        request,
        done,
        wait_for: None,
    }
}

fn plan(arguments: &mut Arguments) -> Result<Plan, Fault> {
    let group = arguments.word("a command")?;
    let plan = match group.as_str() {
        "project" => project_plan(arguments)?,
        "flow" => {
            let action = arguments.word("add, default, show or list")?;
            match action.as_str() {
                "add" => {
                    let project = arguments.option("--project");
                    let text = read_text(&arguments.word("a flow file")?)?;
                    send(Request::AddFlow { project, text }, String::new())
                }
                "default" => send(
                    Request::SetOwnerDefaultFlow {
                        flow: arguments.word("a flow")?,
                    },
                    "set the default flow".into(),
                ),
                "show" => {
                    let project = arguments.option("--project");
                    let flow = arguments.word("a flow")?;
                    send(Request::ShowFlow { flow, project }, String::new())
                }
                "list" => {
                    let project = arguments.option("--project");
                    let harness = arguments.option("--harness");
                    send(Request::ListFlows { project, harness }, String::new())
                }
                other => return Err(format!("unknown action `flow {other}`").into()),
            }
        }
        "harness" => {
            let action = arguments.word("add, program, list, show, class, limit or resume")?;
            match action.as_str() {
                "program" => {
                    let harness = arguments.word("a harness")?;
                    let path = absolute(&arguments.word("the location of its program")?)?;
                    let done = format!("set the program of {harness} to {path}");
                    send(Request::NameHarnessProgram { harness, path }, done)
                }
                "add" => {
                    let text = read_text(&arguments.word("a harness configuration file")?)?;
                    send(Request::AddHarness { text }, String::new())
                }
                "list" => send(Request::ListHarnesses, String::new()),
                "show" => send(
                    Request::ShowHarness {
                        harness: arguments.word("a harness")?,
                    },
                    String::new(),
                ),
                "class" => {
                    let default = arguments.flag("--default");
                    let effort = arguments.option("--effort");
                    if default && effort.is_some() {
                        return Err("--effort does not go with --default".into());
                    }
                    let harness = arguments.word("a harness")?;
                    let class = arguments.word("a class")?;
                    let (entry, done) = if default {
                        let done = format!("returned class {class} of {harness} to its default");
                        (None, done)
                    } else {
                        let model = arguments.word("a model or --default")?;
                        let done = format!("set class {class} of {harness}");
                        (Some(ClassEntry { model, effort }), done)
                    };
                    let request = Request::SetHarnessClass {
                        harness,
                        class,
                        entry,
                    };
                    send(request, done)
                }
                "limit" => {
                    let default = arguments.flag("--default");
                    let harness = arguments.word("a harness")?;
                    let (limit, done) = if default {
                        let done =
                            format!("returned the session limit of {harness} to its default");
                        (None, done)
                    } else {
                        let limit: NonZeroU32 = arguments
                            .word("a number of sessions or --default")?
                            .parse()
                            .map_err(|_| "the session limit is a whole number from 1")?;
                        let done = format!("set the session limit of {harness} to {limit}");
                        (Some(limit), done)
                    };
                    send(Request::SetHarnessLimit { harness, limit }, done)
                }
                "resume" => {
                    let harness = arguments.word("a harness")?;
                    let done = format!("resumed {harness}");
                    send(Request::ResumeHarness { harness }, done)
                }
                other => return Err(format!("unknown action `harness {other}`").into()),
            }
        }
        "skill" => {
            let action = arguments.word("add or list")?;
            let project = arguments.option("--project");
            match action.as_str() {
                "add" => {
                    let directory = arguments.word("a skill directory")?;
                    // named after the path as the owner wrote it, links kept; one that ends in no name, as `.` does, is resolved
                    let named = match Path::new(&directory).file_name() {
                        Some(_) => PathBuf::from(&directory),
                        None => fs::canonicalize(&directory)
                            .map_err(|error| unreadable(&directory, error))?,
                    };
                    let skill = named
                        .file_name()
                        .and_then(|name| name.to_str())
                        .map(str::to_string)
                        .ok_or_else(|| format!("{directory} names no skill"))?;
                    let mut files = Vec::new();
                    skill_files(Path::new(&directory), "", &mut files)?;
                    send(
                        Request::AddSkill {
                            project,
                            skill,
                            files,
                        },
                        String::new(),
                    )
                }
                "list" => send(Request::ListSkills { project }, String::new()),
                other => return Err(format!("unknown action `skill {other}`").into()),
            }
        }
        "instructions" => {
            arguments.expect("set")?;
            let project = arguments.word("a project")?;
            let repository = arguments.word("a repository")?;
            let text = read_text(&arguments.word("an instructions file")?)?;
            let done = format!("set the instructions of {project}/{repository}");
            send(
                Request::SetInstructions {
                    project,
                    repository,
                    text,
                },
                done,
            )
        }
        "answers" => {
            let action = arguments.word("add, list or remove")?;
            match action.as_str() {
                "add" => {
                    let project = arguments.option("--project");
                    let text = arguments.word("a text")?;
                    send(Request::AddStandingAnswer { project, text }, String::new())
                }
                "list" => {
                    let project = arguments.option("--project");
                    send(Request::ListStandingAnswers { project }, String::new())
                }
                "remove" => {
                    let id = arguments.number("a standing answer id")?;
                    let done = format!("removed standing answer {id}");
                    send(Request::RemoveStandingAnswer { id }, done)
                }
                other => return Err(format!("unknown action `answers {other}`").into()),
            }
        }
        "work" => work_plan(arguments)?,
        "engine" => {
            let action = arguments.word("start, stop, status, interrupt or autostart")?;
            match action.as_str() {
                "start" => Plan::Start { program: "engine" },
                "stop" => Plan::Stop {
                    program: "engine",
                    wait: arguments.flag("--wait"),
                },
                "status" => Plan::ShowStatus {
                    of_engine: true,
                    of_executor: false,
                },
                "interrupt" => Plan::Interrupt,
                "autostart" => autostart_plan(arguments, "engine")?,
                other => return Err(format!("unknown action `engine {other}`").into()),
            }
        }
        "executor" => {
            let action = arguments.word("start, stop, status, resume or autostart")?;
            match action.as_str() {
                "start" => Plan::Start {
                    program: "executor",
                },
                "stop" => Plan::Stop {
                    program: "executor",
                    wait: arguments.flag("--wait"),
                },
                "status" => Plan::ShowStatus {
                    of_engine: false,
                    of_executor: true,
                },
                "resume" => Plan::ResumeExecutor,
                "autostart" => autostart_plan(arguments, "executor")?,
                other => return Err(format!("unknown action `executor {other}`").into()),
            }
        }
        "install" => Plan::Install {
            build: arguments.option("--from").ok_or("install needs --from")?,
        },
        "update" => {
            let build = arguments.option("--from").ok_or("update needs --from")?;
            let what = "cli, engine or executor";
            let mut components = Vec::new();
            for word in std::iter::once(arguments.word(what)?).chain(arguments.words()) {
                let known = install::COMPONENTS.into_iter().find(|known| *known == word);
                let component = known.ok_or_else(|| format!("expected {what}, found `{word}`"))?;
                if components.contains(&component) {
                    return Err(format!("update names {component} twice").into());
                }
                components.push(component);
            }
            Plan::Update { components, build }
        }
        "status" => Plan::ShowStatus {
            of_engine: true,
            of_executor: true,
        },
        "backup" => {
            let path = absolute(&arguments.word("a path")?)?;
            send(Request::Backup { path }, String::new())
        }
        "restore" => Plan::Restore {
            file: arguments.word("a backup file")?,
        },
        "receipt" => {
            let action = arguments.word("show or list")?;
            match action.as_str() {
                "show" => {
                    let identity = arguments.word("a command identity")?;
                    if !contracts::is_identity(&identity) {
                        return Err(format!(
                            "`{identity}` is no command identity, which has 32 lowercase hexadecimal digits"
                        )
                        .into());
                    }
                    Plan::ShowReceipt { identity }
                }
                "list" => Plan::ListReceipts,
                other => return Err(format!("unknown action `receipt {other}`").into()),
            }
        }
        "check" => send(Request::CheckReadiness, String::new()),
        "suspend" => send(Request::Suspend, "suspended factory work".into()),
        "resume" => send(Request::Resume, "resumed factory work".into()),
        "pending" => {
            let project = arguments.option("--project");
            send(Request::Pending { project }, String::new())
        }
        "answer" => {
            let wait = arguments.flag("--wait");
            let keep = match arguments.option("--keep").as_deref() {
                None => None,
                Some("project") => Some(Keep::Project),
                Some("all") => Some(Keep::All),
                Some(other) => {
                    return Err(format!("--keep takes project or all, not `{other}`").into());
                }
            };
            let attachments = attachments(arguments)?;
            let work = arguments.word("a work")?;
            let text = arguments.word("an answer")?;
            Plan::Send {
                done: format!("answered {work}"),
                wait_for: wait.then(|| work.clone()),
                request: Request::Answer {
                    work,
                    text,
                    keep,
                    attachments,
                },
            }
        }
        "consent" => {
            let wait = arguments.flag("--wait");
            let remark = arguments.option("--remark");
            let attachments = attachments(arguments)?;
            if remark.is_none() && !attachments.is_empty() {
                return Err("--attach goes with --remark".into());
            }
            let strike = arguments.all("--strike").into_iter().map(|word| {
                word.parse()
                    .map_err(|_| format!("--strike takes the number of an entry, not `{word}`"))
            });
            let strike = strike.collect::<Result<Vec<u32>, _>>()?;
            let work = arguments.word("a work")?;
            let passed = match arguments.word("pass or fail")?.as_str() {
                "pass" => true,
                "fail" => false,
                other => return Err(format!("consent takes pass or fail, not `{other}`").into()),
            };
            if !passed && !strike.is_empty() {
                return Err("--strike goes with pass".into());
            }
            let verdict = if passed { "passed" } else { "did not pass" };
            Plan::Send {
                done: format!("{verdict} the consent of {work}"),
                wait_for: wait.then(|| work.clone()),
                request: Request::Consent {
                    work,
                    passed,
                    remark,
                    attachments,
                    strike: (!strike.is_empty()).then_some(strike),
                },
            }
        }
        other => return Err(format!("unknown command `{other}`").into()),
    };
    arguments.finish()?;
    Ok(plan)
}

fn autostart_plan(arguments: &mut Arguments, program: &'static str) -> Result<Plan, Fault> {
    let on = match arguments.word("on or off")?.as_str() {
        "on" => true,
        "off" => false,
        other => return Err(format!("autostart takes on or off, not `{other}`").into()),
    };
    Ok(Plan::Autostart { program, on })
}

// the path for a program that has another working directory
fn absolute(word: &str) -> Result<String, Failure> {
    let path = std::path::absolute(word).map_err(|error| error.to_string());
    let path = path.and_then(|path| {
        let path = path.into_os_string().into_string();
        path.map_err(|_| "its directory has a name that is not UTF-8".to_string())
    });
    path.map_err(|error| client::local(format!("`{word}`: {error}")))
}

// `<name>=<address>` of a repository, with the base branch `--base` gave for it
fn repository_setting(word: &str, base: String) -> Result<RepositorySetting, String> {
    let (name, address) = word
        .split_once('=')
        .ok_or_else(|| format!("`{word}` is no <name>=github:<owner>/<repository>"))?;
    Ok(RepositorySetting {
        name: name.into(),
        address: address.into(),
        base,
    })
}

fn project_plan(arguments: &mut Arguments) -> Result<Plan, Fault> {
    let action = arguments
        .word("add, repository, order, forbid, toolchains, host-tools, harness, flow or show")?;
    if action == "add" {
        let repositories = arguments.all("--repository");
        let bases = arguments.all("--base");
        if repositories.len() != bases.len() {
            return Err("project add takes one --base for each --repository".into());
        }
        let forbidden = arguments.all("--forbid");
        let project = arguments.word("a project")?;
        let repositories = repositories
            .iter()
            .zip(bases)
            .map(|(word, base)| repository_setting(word, base))
            .collect::<Result<_, _>>()?;
        let done = format!("added project {project}");
        return Ok(send(
            Request::AddProject {
                project,
                repositories,
                forbidden,
            },
            done,
        ));
    }
    let (request, done) = match action.as_str() {
        "repository" => {
            let base = arguments.option("--base");
            let project = arguments.word("a project")?;
            let word = arguments.word("<name>=github:<owner>/<repository>")?;
            let repository =
                repository_setting(&word, base.ok_or("project repository needs --base")?)?;
            let done = format!("set repository {} of {project}", repository.name);
            (
                Request::SetRepository {
                    project,
                    repository,
                },
                done,
            )
        }
        "order" => {
            let project = arguments.word("a project")?;
            let mut repositories = vec![arguments.word("a repository")?];
            repositories.extend(arguments.words());
            let done = format!("set the order of the repositories of {project}");
            (
                Request::SetRepositoryOrder {
                    project,
                    repositories,
                },
                done,
            )
        }
        "forbid" => {
            let project = arguments.word("a project")?;
            let forbidden = arguments.words();
            let done = format!("set the forbidden operations of {project}");
            (Request::SetForbidden { project, forbidden }, done)
        }
        "toolchains" => {
            let project = arguments.word("a project")?;
            let toolchains = arguments.words();
            let done = format!("set the toolchains of {project}");
            (
                Request::SetToolchains {
                    project,
                    toolchains,
                },
                done,
            )
        }
        "host-tools" => {
            let project = arguments.word("a project")?;
            let host_tools = arguments.words();
            let done = format!("set the host tools of {project}");
            (
                Request::SetHostTools {
                    project,
                    host_tools,
                },
                done,
            )
        }
        "harness" => {
            let checking_harness = arguments.option("--checking");
            let project = arguments.word("a project")?;
            let harness = arguments.word("a harness")?;
            let done = format!("set the harness of {project}");
            (
                Request::SetHarness {
                    project,
                    harness,
                    checking_harness,
                },
                done,
            )
        }
        "flow" => {
            let project = arguments.word("a project")?;
            let flow = arguments.word("a flow").ok();
            let done = format!("set the default flow of {project}");
            (Request::SetDefaultFlow { project, flow }, done)
        }
        "show" => {
            let project = arguments.word("a project")?;
            (Request::ShowProject { project }, String::new())
        }
        other => return Err(format!("unknown action `project {other}`").into()),
    };
    Ok(send(request, done))
}

fn work_plan(arguments: &mut Arguments) -> Result<Plan, Fault> {
    let action = arguments.word(
        "file, list, show, files, read, export, remark, retry, back, pass, end, flow, repository or harness",
    )?;
    Ok(match action.as_str() {
        "file" => {
            let wait = arguments.flag("--wait");
            let flow = arguments.option("--flow");
            let harness = arguments.option("--harness");
            let earlier = arguments.option("--earlier");
            let writable = arguments.all("--repository");
            let read_only = arguments.all("--read-only");
            let repositories = writable
                .into_iter()
                .map(|name| (name, true))
                .chain(read_only.into_iter().map(|name| (name, false)))
                .map(|(word, writable)| match word.split_once('=') {
                    Some((name, base)) => RepositoryChoice {
                        name: name.into(),
                        writable,
                        base: Some(base.into()),
                    },
                    None => RepositoryChoice {
                        name: word,
                        writable,
                        base: None,
                    },
                })
                .collect();
            let attachments = attachments(arguments)?;
            let project = arguments.word("a project")?;
            let request = arguments.word("a request")?;
            Plan::Send {
                request: Request::FileWork {
                    project,
                    flow,
                    harness,
                    earlier,
                    repositories,
                    request,
                    attachments,
                },
                done: String::new(),
                wait_for: wait.then(String::new),
            }
        }
        "list" => {
            let project = arguments.option("--project");
            let all = arguments.flag("--all");
            send(Request::ListWorks { project, all }, String::new())
        }
        "show" => send(
            Request::ShowWork {
                work: arguments.word("a work")?,
            },
            String::new(),
        ),
        "files" => {
            let unfinished = arguments.flag("--unfinished");
            let work = arguments.word("a work")?;
            let request = match unfinished {
                true => Request::UnfinishedFiles { work, path: None },
                false => Request::ListFiles { work },
            };
            send(request, String::new())
        }
        "read" => {
            let unfinished = arguments.flag("--unfinished");
            let step = arguments.option("--step");
            let visit = match arguments.option("--visit") {
                Some(visit) => Some(visit.parse().map_err(|_| "--visit takes a number")?),
                None => None,
            };
            if visit.is_some() && step.is_none() {
                return Err("--visit goes with --step".into());
            }
            if unfinished && step.is_some() {
                return Err("--unfinished does not go with --step".into());
            }
            let work = arguments.word("a work")?;
            let path = arguments.word("a path")?;
            let request = match unfinished {
                true => Request::UnfinishedFiles {
                    work,
                    path: Some(path),
                },
                false => Request::ReadFile {
                    work,
                    path,
                    step,
                    visit,
                },
            };
            send(request, String::new())
        }
        "remark" => {
            let attachments = attachments(arguments)?;
            let work = arguments.word("a work")?;
            let text = arguments.word("a remark")?;
            let done = format!("added a remark to {work}");
            let request = Request::Remark {
                work,
                text,
                attachments,
            };
            send(request, done)
        }
        "retry" => {
            let wait = arguments.flag("--wait");
            let rounds = match arguments.option("--rounds") {
                Some(rounds) => {
                    let rounds = rounds.parse::<NonZeroU32>();
                    Some(rounds.map_err(|_| "--rounds takes a whole number, 1 or more")?)
                }
                None => None,
            };
            let work = arguments.word("a work")?;
            Plan::Send {
                done: format!("retried {work}"),
                wait_for: wait.then(|| work.clone()),
                request: Request::Retry { work, rounds },
            }
        }
        "back" => {
            let wait = arguments.flag("--wait");
            let to = arguments.option("--to").ok_or("work back needs --to")?;
            let remark = arguments
                .option("--remark")
                .ok_or("work back needs --remark")?;
            let attachments = attachments(arguments)?;
            let work = arguments.word("a work")?;
            Plan::Send {
                done: format!("sent {work} back to {to}"),
                wait_for: wait.then(|| work.clone()),
                request: Request::Back {
                    work,
                    to,
                    remark,
                    attachments,
                },
            }
        }
        "pass" => {
            let wait = arguments.flag("--wait");
            let work = arguments.word("a work")?;
            Plan::Send {
                done: format!("passed the stopped step of {work}"),
                wait_for: wait.then(|| work.clone()),
                request: Request::Pass { work },
            }
        }
        "end" => {
            let wait = arguments.flag("--wait");
            let work = arguments.word("a work")?;
            Plan::Send {
                done: format!("ended {work}"),
                wait_for: wait.then(|| work.clone()),
                request: Request::End { work },
            }
        }
        "flow" => {
            let wait = arguments.flag("--wait");
            let at = arguments.option("--at");
            let work = arguments.word("a work")?;
            let flow = arguments.word("a flow")?;
            Plan::Send {
                done: format!("changed the flow of {work} to {flow}"),
                wait_for: wait.then(|| work.clone()),
                request: Request::ChangeFlow { work, flow, at },
            }
        }
        "repository" => {
            let writable = !arguments.flag("--read-only");
            let work = arguments.word("a work")?;
            let repository = arguments.word("a repository")?;
            let done = format!("gave {work} the repository {repository}");
            let request = Request::GiveRepository {
                work,
                repository,
                writable,
            };
            send(request, done)
        }
        "harness" => {
            let work = arguments.word("a work")?;
            let harness = arguments.word("a harness")?;
            let done = format!("changed the harness of {work} to {harness}");
            send(Request::ChangeHarness { work, harness }, done)
        }
        "export" => Plan::Export {
            work: arguments.word("a work")?,
            directory: arguments.word("a directory")?,
        },
        other => return Err(format!("unknown action `work {other}`").into()),
    })
}

// Every regular file under the directory of a skill, with its path inside it; links and special files stay behind,
// and so does the `.git` of a checkout, which the store cannot keep.
fn skill_files(directory: &Path, prefix: &str, files: &mut Vec<SentFile>) -> Result<(), Failure> {
    let failed = |error| unreadable(&directory.display().to_string(), error);
    let mut entries: Vec<_> = fs::read_dir(directory)
        .and_then(|entries| entries.collect::<Result<_, _>>())
        .map_err(failed)?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        let name = name.to_str().ok_or_else(|| {
            client::local(format!(
                "a file name in {} is not UTF-8",
                directory.display()
            ))
        })?;
        if name == ".git" {
            continue;
        }
        let path = match prefix {
            "" => name.to_string(),
            _ => format!("{prefix}/{name}"),
        };
        let kind = entry.file_type().map_err(failed)?;
        if kind.is_dir() {
            skill_files(&entry.path(), &path, files)?;
        } else if kind.is_file() {
            files.push(SentFile::new(path, read_file(&entry.path())?));
        }
    }
    Ok(())
}

// The content of a file that goes to the engine. One over the limit is not read.
fn read_file(file: &Path) -> Result<Vec<u8>, Failure> {
    let shown = file.display().to_string();
    let failed = |error| unreadable(&shown, error);
    if fs::metadata(file).map_err(failed)?.len() > contracts::FILE_LIMIT {
        return Err(client::local(format!(
            "{shown} holds more than the limit of {} bytes",
            contracts::FILE_LIMIT
        )));
    }
    fs::read(file).map_err(failed)
}

fn read_text(file: &str) -> Result<String, Failure> {
    fs::read_to_string(file).map_err(|error| unreadable(file, error))
}

fn unreadable(path: &str, error: std::io::Error) -> Failure {
    client::local(format!("{path}: {error}"))
}

// Each file of `--attach`, under the last component of its path.
fn attachments(arguments: &mut Arguments) -> Result<Vec<SentFile>, Fault> {
    let mut files: Vec<SentFile> = Vec::new();
    for path in arguments.all("--attach") {
        let name = Path::new(&path)
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| format!("`{path}` names no file"))?;
        if files.iter().any(|file| file.path == name) {
            return Err(format!("two attachments are named `{name}`").into());
        }
        files.push(SentFile::new(name.into(), read_file(Path::new(&path))?));
    }
    Ok(files)
}

fn run(
    instance: &Instance,
    plan: Plan,
    identity: &mut Option<String>,
    json: bool,
) -> Result<ExitCode, RequestRefusal> {
    match plan {
        Plan::Export { work, directory } => {
            let reply = client::send(instance, Request::ExportWork { work: work.clone() })?;
            let Reply::Export { files } = &reply else {
                return Err(client::unexpected(&reply).into());
            };
            for file in files {
                export(&directory, &file.path, &file.content)?;
            }
            let done = format!("exported {} files of {work} to {directory}", files.len());
            output::reply(reply, &done, json)?;
            Ok(ExitCode::SUCCESS)
        }
        Plan::Start { program } => {
            start(instance, program, json)?;
            Ok(ExitCode::SUCCESS)
        }
        Plan::Stop { program, wait } => {
            stop(instance, program, wait, json)?;
            Ok(ExitCode::SUCCESS)
        }
        Plan::Interrupt => {
            interrupt(instance, json)?;
            Ok(ExitCode::SUCCESS)
        }
        Plan::ShowStatus {
            of_engine,
            of_executor,
        } => {
            let mut status = match of_engine {
                true => engine(instance)?,
                false => without_the_engine(None),
            };
            if of_executor && let Reply::Status { executor: view, .. } = &mut status {
                *view = Some(executor(instance)?);
            }
            output::reply(status, "", json)?;
            Ok(ExitCode::SUCCESS)
        }
        Plan::ResumeExecutor => {
            let asked = client::exchange_if_it_runs(instance, Request::ResumeExecutor)?;
            let reply = match asked {
                Some((reply, _)) => reply,
                None => {
                    contracts::end_stop_intent(&instance.state().map_err(client::local)?)?;
                    let started = client::start(instance, "executor", Request::ShowExecutor);
                    started.map_err(|refusal| RequestRefusal {
                        description: format!(
                            "the stop of the owner has ended, but {}",
                            refusal.description
                        ),
                        ..refusal
                    })?;
                    Reply::Done
                }
            };
            output::reply(reply, "resumed the executor", json)?;
            Ok(ExitCode::SUCCESS)
        }
        Plan::Install { build } => {
            install::install(instance, &build)?;
            let done = format!("installed cli, engine and executor from {build}");
            output::reply(Reply::Done, &done, json)?;
            Ok(ExitCode::SUCCESS)
        }
        Plan::Update { components, build } => {
            install::update(instance, &components, &build)?;
            let done: Vec<_> = components
                .iter()
                .map(|component| format!("updated {component} from {build}"))
                .collect();
            output::reply(Reply::Done, &done.join("\n"), json)?;
            Ok(ExitCode::SUCCESS)
        }
        Plan::Restore { file } => {
            let mut done = format!("restored {file}");
            for replaced in restore::restore(instance, &file)? {
                done.push_str(&format!("\nthe replaced data is at {replaced}"));
            }
            output::reply(Reply::Done, &done, json)?;
            Ok(ExitCode::SUCCESS)
        }
        Plan::Autostart { program, on } => {
            install::autostart(instance, program, on)?;
            let turned = if on { "on" } else { "off" };
            let done = format!("turned the start of the {program} at login {turned}");
            output::reply(Reply::Done, &done, json)?;
            Ok(ExitCode::SUCCESS)
        }
        Plan::ShowReceipt { identity } => {
            output::reply(receipts::show(instance, &identity)?, "", json)?;
            Ok(ExitCode::SUCCESS)
        }
        Plan::ListReceipts => {
            let receipts = receipts::list(instance)?;
            let told = receipts.clone();
            if output::reply(Reply::Receipts { receipts }, "", json)? {
                receipts::forget_told(instance, &told);
            }
            Ok(ExitCode::SUCCESS)
        }
        Plan::Send {
            request,
            done,
            wait_for,
        } => {
            let ending = matches!(request, Request::End { .. });
            let moves = matches!(
                request,
                Request::FileWork { .. }
                    | Request::Answer { .. }
                    | Request::Consent { .. }
                    | Request::Retry { .. }
                    | Request::Back { .. }
                    | Request::Pass { .. }
                    | Request::End { .. }
                    | Request::ChangeFlow { .. }
            );
            let reply = client::exchange(instance, request, identity)?;
            // a stop has a plan of its own, so this is the suspension
            let (reply, done) = match reply {
                Reply::Stopping { sessions: 1 } => {
                    (Reply::Done, format!("{done}: 1 session finishes its step"))
                }
                Reply::Stopping { sessions } => (
                    Reply::Done,
                    format!("{done}: {sessions} sessions finish their steps"),
                ),
                reply => (reply, done),
            };
            let identity = identity.as_deref();
            let shown = identity.filter(|_| moves || json);
            let told = tell(instance, reply, &done, wait_for, ending, shown, json);
            // whatever fails from here on, the engine has carried the command out
            told.map_err(|refusal| RequestRefusal {
                state: identity.map(|_| "completed".into()),
                ..refusal
            })
        }
    }
}

// Prints the reply to a request, with the identity of its command where that is shown, and waits for the work that a
// command with `--wait` moves.
fn tell(
    instance: &Instance,
    mut reply: Reply,
    done: &str,
    wait_for: Option<String>,
    ending: bool,
    identity: Option<&str>,
    json: bool,
) -> Result<ExitCode, RequestRefusal> {
    let shown = match &mut reply {
        Reply::Harness {
            harness, program, ..
        } => vec![(&*harness, program)],
        // a line of the list shows no location
        Reply::Harnesses { harnesses } if json => harnesses
            .iter_mut()
            .map(|view| (&view.harness, &mut view.program))
            .collect(),
        _ => Vec::new(),
    };
    if !shown.is_empty() {
        let state = instance.state().map_err(client::local)?;
        for (harness, program) in shown {
            *program = contracts::harness_program(&state, harness);
        }
    }
    let Some(work) = wait_for else {
        output::reply_to(identity, reply, done, json)?;
        return Ok(ExitCode::SUCCESS);
    };
    let work = match &reply {
        Reply::WorkFiled { work } => work.clone(),
        _ => work,
    };
    let interrupt = Interrupt::block();
    if !json {
        output::reply_to(identity, reply, done, json)?;
    }
    wait(instance, &work, ending, &interrupt, identity, json)
}

// Starts the service of the engine or of the executor where its program does not run, and waits until that is ready.
fn start(instance: &Instance, program: &'static str, json: bool) -> Result<(), RequestRefusal> {
    let request = match program {
        "engine" => Request::ShowEngine,
        _ => Request::ShowExecutor,
    };
    let (state, by_owner) = match client::exchange_if_it_runs(instance, request.clone())? {
        Some((
            Reply::Status {
                engine: Some(engine),
                ..
            },
            _,
        )) => (Some(engine.state), false),
        Some((Reply::Executor { executor }, _)) => {
            (Some(executor.state), executor.stopped_by_owner)
        }
        Some((reply, _)) => return Err(client::unexpected(&reply).into()),
        None => (None, false),
    };
    let ends = match state.as_deref() {
        Some("stopping") => Some("engine-stopping"),
        Some("draining") => Some(contracts::EXECUTOR_DRAINING),
        _ => None,
    };
    if let Some(code) = ends {
        let ends = Failure {
            code: code.into(),
            description: match by_owner {
                // his word outlives the program, and one that is started after this end would take no work
                true => "the executor ends once its sessions have ended, since the owner stopped it: `factory executor resume` takes that stop back and ends no session".into(),
                false => format!(
                    "the {program} ends once its sessions have ended: `factory engine interrupt` ends them at once, and `factory {program} start` starts it again after that"
                ),
            },
            retry_safe: true,
            problems: Vec::new(),
        };
        return Err(ends.into());
    }
    let told = match state {
        Some(_) => format!("the {program} already runs"),
        None => {
            client::start(instance, program, request)?;
            format!("started the {program}")
        }
    };
    output::reply(Reply::Done, &told, json)?;
    Ok(())
}

// Asks the engine or the executor to stop and, with `wait`, waits until its program has exited. An object of JSON is
// written once, as the command returns. A second after a crash the service manager would start the program again, so it
// is told of the stop wherever the program is gone, and of that of the engine at once: nothing takes it back, and a
// second end signal changes nothing.
// shortcut: an executor that crashes as it drains, after a stop without `wait`, is started again and takes no work, as
// the word of the owner holds. Its service is told at its end alone, since `factory executor resume` can take back a
// drain and no end signal; tell it at once too when a resume can take back both.
fn stop(
    instance: &Instance,
    program: &'static str,
    wait: bool,
    json: bool,
) -> Result<(), RequestRefusal> {
    let of_engine = program == "engine";
    let request = match of_engine {
        true => Request::StopEngine,
        false => Request::StopExecutor,
    };
    let asked = match client::exchange_if_it_runs(instance, request.clone()) {
        Err(failure) if failure.code == "protocol-incompatible" => {
            if let Some(process) = client::process(instance, &request)? {
                return stop_service(instance, program, process, wait, json);
            }
            None
        }
        asked => asked?,
    };
    let service = instance.service(program).map_err(client::local)?;
    let starts_no_more = |state: &str| match service.is_installed() {
        true => service.stop().map_err(|said| {
            client::local(format!(
                "the {program} {state}, but its service may start it again: {said}"
            ))
        }),
        false => Ok(()),
    };
    let Some((reply, connection)) = asked else {
        if !of_engine {
            // the next one takes no work either
            contracts::keep_stop_intent(&instance.state().map_err(client::local)?)?;
        }
        starts_no_more("does not run")?;
        if wait && service.is_installed() {
            // one that still comes up answers nobody yet
            until_stopped(program, &service, &Interrupt::block())?;
        }
        let told = format!("the {program} is not running");
        output::reply(Reply::Done, &told, json)?;
        return Ok(());
    };
    let Reply::Stopping { sessions } = reply else {
        return Err(client::unexpected(&reply).into());
    };
    // The program has the stop, so from here on Ctrl-C ends the waiting alone. `systemctl` inherits the blocked signal, so
    // the service gets the stop too.
    // shortcut: Ctrl-C waits for the answer of the service manager, at most its limit of 30 s; end that wait too when a
    // manager is met that takes so long
    let interrupt = Interrupt::block();
    if of_engine {
        starts_no_more("stops once its sessions have ended")?;
    }
    if !(wait && json) {
        let told = match (of_engine, sessions) {
            (true, 1) => "the engine stops when 1 session has ended".into(),
            (true, _) => format!("the engine stops when {sessions} sessions have ended"),
            (false, 1) => "the executor drains: 1 session runs".into(),
            (false, _) => format!("the executor drains: {sessions} sessions run"),
        };
        output::reply(Reply::Done, &told, json)?;
    }
    if wait {
        until_closed(program, connection, &interrupt)?;
        if !of_engine {
            starts_no_more("does not run")?;
        }
        output::reply(Reply::Done, &format!("stopped the {program}"), json)?;
    }
    Ok(())
}

// The same for a program of another version, which takes no such request: its service ends it with the end signal.
fn stop_service(
    instance: &Instance,
    program: &'static str,
    process: i32,
    wait: bool,
    json: bool,
) -> Result<(), RequestRefusal> {
    let service = instance.service(program).map_err(client::local)?;
    if !service.runs_as(process).map_err(client::local)? {
        return Err(Failure {
            code: "protocol-incompatible".into(),
            description: format!(
                "the {program} that runs is of another version, and its service {} did not start it: `kill {process}` stops it in its ordinary way",
                instance.unit(program)
            ),
            retry_safe: true,
            problems: Vec::new(),
        }
        .into());
    }
    let (told, runs_on) = match program {
        "engine" => ("the engine stops when its sessions have ended", ""),
        _ => {
            // the signal leaves no word of the owner, and the engine would start the next one
            contracts::keep_stop_intent(&instance.state().map_err(client::local)?)?;
            (
                "the executor drains: it stops when its sessions have ended",
                "the stop of the owner holds, but the executor runs on: ",
            )
        }
    };
    let failed = |said| client::local(format!("{runs_on}{said}"));
    service.stop().map_err(failed)?;
    let interrupt = Interrupt::block();
    if !(wait && json) {
        output::reply(Reply::Done, told, json)?;
    }
    if wait {
        until_stopped(program, &service, &interrupt)?;
        output::reply(Reply::Done, &format!("stopped the {program}"), json)?;
    }
    Ok(())
}

// waits until a service that has its stop has ended
fn until_stopped(program: &str, service: &Service, interrupt: &Interrupt) -> Result<(), Failure> {
    let given_up = || interrupt.came_within(Duration::ZERO);
    match service.stop_and_wait(given_up).map_err(client::local)? {
        true => Ok(()),
        false => Err(stopped_waiting(program)),
    }
}

fn stopped_waiting(program: &str) -> Failure {
    Failure {
        code: "wait-interrupted".into(),
        description: format!(
            "stopped waiting; the command was accepted and the {program} stops once its sessions have ended"
        ),
        retry_safe: false,
        problems: Vec::new(),
    }
}

// Ends every session of the engine at once. Each session whose end is not confirmed fails the command.
fn interrupt(instance: &Instance, json: bool) -> Result<(), RequestRefusal> {
    let asked = client::exchange_if_it_runs(instance, Request::InterruptSessions)?;
    let (reply, none) = match asked {
        Some((reply, _)) => (reply, "no session runs"),
        None => {
            let sessions = Vec::new();
            (Reply::Interrupted { sessions }, "the engine is not running")
        }
    };
    let Reply::Interrupted { sessions } = &reply else {
        return Err(client::unexpected(&reply).into());
    };
    let unconfirmed = sessions.iter().filter(|session| !session.ended);
    let problems: Vec<_> = unconfirmed
        .map(|session| FieldProblem {
            code: "end-unconfirmed".into(),
            field: None,
            description: output::interrupted(session),
        })
        .collect();
    // an object of JSON is written once, and the failure is the one that counts
    if problems.is_empty() || !json {
        output::reply(reply, none, json)?;
    }
    let of = match problems.len() {
        0 => return Ok(()),
        1 => "1 session".into(),
        several => format!("{several} sessions"),
    };
    let unconfirmed = Failure {
        code: "end-unconfirmed".into(),
        description: format!("the end of {of} could not be confirmed"),
        // the steps may have started fresh meanwhile, and one more interrupt would end those sessions too
        retry_safe: false,
        problems,
    };
    Err(unconfirmed.into())
}

// A program leaves the connection of a stop to its end, so this waits for that very program. An executor that is resumed
// before its end refuses the stop on it, and whatever else comes there is no end of the program either.
fn until_closed(
    program: &str,
    mut connection: BufReader<UnixStream>,
    interrupt: &Interrupt,
) -> Result<(), RequestRefusal> {
    let heard = interrupt.until_heard(&mut connection);
    if !heard.map_err(|error| client::local(format!("cannot wait for the {program}: {error}")))? {
        return Err(stopped_waiting(program).into());
    }
    match receive_message(&CLIENT, &mut connection) {
        Err(ChannelError::Closed | ChannelError::Io(_)) => Ok(()),
        Err(error) => Err(client::lost(&error, false, None)),
        Ok(Response::Refused(failure)) => Err(failure),
        Ok(Response::Ok(reply)) => Err(client::unexpected(&reply).into()),
    }
}

// What a program tells of itself. One that does not run and one of a version that this program cannot talk to tell
// nothing, and it is their state and that version.
type Told = Result<Reply, (&'static str, Option<String>)>;

fn told(instance: &Instance, request: Request) -> Result<Told, RequestRefusal> {
    match client::exchange_if_it_runs(instance, request.clone()) {
        Ok(Some((reply, _))) => Ok(Ok(reply)),
        Ok(None) => Ok(Err(("stopped", None))),
        Err(failure) if failure.code == "protocol-incompatible" => {
            let version = client::other_version(instance, &request).ok_or(failure)?;
            Ok(Err(("running", Some(version))))
        }
        Err(failure) => Err(failure),
    }
}

// the reply `status` with all that the engine knows
fn engine(instance: &Instance) -> Result<Reply, RequestRefusal> {
    match told(instance, Request::ShowEngine)? {
        Ok(status @ Reply::Status { .. }) => Ok(status),
        Ok(reply) => Err(client::unexpected(&reply).into()),
        Err((state, version)) => Ok(without_the_engine(Some(EngineView {
            state: state.into(),
            version,
        }))),
    }
}

// the same where no engine told anything
fn without_the_engine(engine: Option<EngineView>) -> Reply {
    Reply::Status {
        engine,
        executor: None,
        suspended: None,
        store_bytes: None,
        last_backup: None,
        findings: None,
    }
}

fn executor(instance: &Instance) -> Result<ExecutorView, RequestRefusal> {
    match told(instance, Request::ShowExecutor)? {
        Ok(Reply::Executor { executor }) => Ok(executor),
        Ok(reply) => Err(client::unexpected(&reply).into()),
        Err((state, version)) => Ok(ExecutorView {
            state: state.into(),
            // one that does not run runs none, and of one of another version nobody knows
            sessions: version.is_none().then(Vec::new),
            version,
            stopped_by_owner: contracts::stopped_by_owner(
                &instance.state().map_err(client::local)?,
            ),
        }),
    }
}

fn export(directory: &str, path: &str, content: &[u8]) -> Result<(), Failure> {
    let relative = Path::new(path);
    if !relative
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
    {
        return Err(client::local(format!("refused the path `{path}`")));
    }
    let target = Path::new(directory).join(relative);
    target
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| fs::write(&target, content))
        .map_err(|error| client::local(format!("{}: {error}", target.display())))
}

fn wait(
    instance: &Instance,
    work: &str,
    ending: bool,
    interrupt: &Interrupt,
    identity: Option<&str>,
    json: bool,
) -> Result<ExitCode, RequestRefusal> {
    loop {
        let shown = Request::ShowWork {
            work: work.to_string(),
        };
        // a stop of the engine is the word of the owner, and this command does not undo it
        let looked = client::look(instance, shown, interrupt);
        let Some(reply) = looked.map_err(|refusal| lost(work, &refusal))? else {
            break;
        };
        let Reply::Work {
            status, children, ..
        } = &reply
        else {
            return Err(client::unexpected(&reply).into());
        };
        // the first child work that needs the owner ends the waiting for a parent, and one that ended does not
        let waits = matches!(status, StatusView::WaitingForChildren { .. });
        let mut needs = children
            .iter()
            .flatten()
            .filter(|_| waits)
            .filter_map(|child| {
                let status = exit_status(&child.status, false)?;
                let line = output::status_line(&child.status);
                Some((status, format!("child {}: {line}\n", child.work)))
            })
            .filter(|(status, _)| (10..=12).contains(status));
        let ends = exit_status(status, ending).map(|status| (status, String::new()));
        if let Some((status, child)) = ends.or_else(|| needs.next()) {
            // the text has told the identity with the sentence of the command
            output::reply_to(identity.filter(|_| json), reply, "", json)?;
            // the one object of JSON has the child work among those of the parent
            if !json {
                output::write(child.as_bytes())?;
            }
            return Ok(ExitCode::from(status));
        }
        if interrupt.came_within(Duration::from_millis(20)) {
            break;
        }
    }
    let interrupted = Failure {
        code: "wait-interrupted".into(),
        description: format!(
            "stopped waiting; the command was accepted and {work} goes on: see factory work show {work}"
        ),
        retry_safe: false,
        problems: Vec::new(),
    };
    Err(interrupted.into())
}

fn exit_status(status: &StatusView, ending: bool) -> Option<u8> {
    Some(match status {
        StatusView::Running { .. }
        | StatusView::WaitingForBudget { .. }
        | StatusView::WaitingForPlace { .. }
        | StatusView::WaitingForLimit { .. }
        | StatusView::WaitingForChildren { .. } => return None,
        StatusView::WaitingAnswer { .. }
        | StatusView::WaitingConsent { .. }
        | StatusView::WaitingProposal { .. } => 10,
        StatusView::Stopped { .. } => 11,
        StatusView::WaitingForExecutor { .. }
        | StatusView::WaitingForHarness { .. }
        | StatusView::Suspended { .. } => 12,
        StatusView::Ended { cleaned: false, .. } if ending => return None,
        StatusView::Ended { outcome, .. } if outcome == "cancelled" && !ending => 13,
        StatusView::Ended { .. } => 0,
    })
}

// the failure of a look at the work, for whatever cause: the command itself was accepted
fn lost(work: &str, refusal: &RequestRefusal) -> Failure {
    Failure {
        code: "wait-lost".into(),
        description: format!(
            "lost the engine while waiting ({}); the command was accepted: see factory work show {work}",
            refusal.description
        ),
        retry_safe: false,
        problems: Vec::new(),
    }
}
