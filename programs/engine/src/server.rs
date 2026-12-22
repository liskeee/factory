use std::io::{self, BufReader};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use contracts::{
    Failure, FileView, Greeting, Hello, ProtocolRange, Reply, Request, Response, read_message,
    write_message,
};
use workflow::{Machine, Problem, Refusal, UnfinishedFiles};

use crate::core::{Core, Task, failure};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub struct Options {
    pub workspace: PathBuf,
    pub channel: PathBuf,
}

impl Options {
    pub fn from_env() -> Result<Options, String> {
        let data = match std::env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()) {
            Some(data) => PathBuf::from(data),
            None => PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?)
                .join(".local/share"),
        };
        let directory = match std::env::var("FACTORY_INSTANCE") {
            Ok(instance) if !instance.is_empty() => format!("factory-{instance}"),
            _ => "factory".to_string(),
        };
        Ok(Options {
            workspace: data.join(directory).join("workspace"),
            channel: contracts::channel_path()?,
        })
    }
}

struct Shared {
    core: Mutex<Core>,
    work_arrived: Condvar,
    unfinished_files: UnfinishedFiles,
}

pub struct Engine {
    accepting: JoinHandle<()>,
}

impl Engine {
    pub fn wait(self) {
        let _ = self.accepting.join();
    }
}

pub fn start(options: Options, machine: impl Machine + 'static) -> io::Result<Engine> {
    let store = workspace::Store::open(&options.workspace)?;
    let shared = Arc::new(Shared {
        core: Mutex::new(Core::new(
            store,
            machine.stopper(),
            machine.running_total(),
            machine.budget(),
        )),
        work_arrived: Condvar::new(),
        unfinished_files: machine.unfinished_files(),
    });
    let listener = contracts::bind_private(&options.channel)?;
    let walker = Arc::clone(&shared);
    thread::spawn(move || walk(&walker, machine));
    let accepting = thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let shared = Arc::clone(&shared);
            thread::spawn(move || {
                if let Err(error) = serve(&shared, stream) {
                    eprintln!("factory-engine: a client connection failed: {error}");
                }
            });
        }
    });
    Ok(Engine { accepting })
}

fn walk(shared: &Shared, mut machine: impl Machine) {
    loop {
        let task = {
            let mut core = shared
                .core
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            loop {
                if let Some(task) = core.next_task() {
                    break task;
                }
                core = match core.next_wake() {
                    Some(at) => {
                        let timeout = at.saturating_duration_since(Instant::now());
                        shared
                            .work_arrived
                            .wait_timeout(core, timeout)
                            .map_or_else(|poisoned| poisoned.into_inner().0, |(core, _)| core)
                    }
                    None => shared
                        .work_arrived
                        .wait(core)
                        .unwrap_or_else(|poisoned| poisoned.into_inner()),
                };
            }
        };
        match task {
            Task::Step(request) => {
                let core = || {
                    shared
                        .core
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                };
                let end = machine.run_step((*request).clone(), &mut |starts| {
                    core().record_start(&request, starts)
                });
                core().finish(&request, end);
            }
            Task::CleanUp {
                work,
                repositories,
                cancelled,
            } => {
                let left = machine.end_work(&work, &repositories, cancelled);
                shared
                    .core
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .cleaned(&work, left);
            }
        }
    }
}

fn serve(shared: &Shared, stream: UnixStream) -> io::Result<()> {
    contracts::verify_peer(&stream)?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;
    let hello: Hello =
        read_message(&mut reader).map_err(|error| io::Error::other(error.to_string()))?;
    let Some(protocol) = ProtocolRange::supported().select(&hello.protocol) else {
        let refusal = Failure {
            code: "protocol-incompatible".into(),
            description: format!(
                "factory-engine {VERSION} speaks protocol {}..{}, {} {} asked for {}..{}",
                contracts::PROTOCOL_MIN,
                contracts::PROTOCOL_MAX,
                hello.component,
                hello.version,
                hello.protocol.min,
                hello.protocol.max
            ),
            retry_safe: true,
            problems: Vec::new(),
        };
        return write_message(&mut writer, &Greeting::Refused(refusal));
    };
    write_message(
        &mut writer,
        &Greeting::Welcome {
            engine_version: VERSION.into(),
            protocol,
        },
    )?;
    let response = match read_message::<Request>(&mut reader) {
        Ok(Request::UnfinishedFiles { work, path }) => {
            match unfinished_files(shared, &work, path.as_deref()) {
                Ok(reply) => Response::Ok(reply),
                Err(failure) => Response::Refused(failure),
            }
        }
        Ok(request) => {
            let mut core = shared
                .core
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let response = core.handle(request);
            shared.work_arrived.notify_all();
            response
        }
        Err(error) => Response::Refused(Failure {
            code: "invalid-request".into(),
            description: error.to_string(),
            retry_safe: true,
            problems: Vec::new(),
        }),
    };
    write_message(&mut writer, &response)
}

// The executor is asked with the core free, so one that does not answer holds no other command.
fn unfinished_files(shared: &Shared, work: &str, path: Option<&str>) -> Result<Reply, Failure> {
    let refused = |code: &'static str, field, description| {
        failure(Refusal::Problems(vec![Problem {
            code,
            field: Some(field),
            description,
        }]))
    };
    let failed = |code: &str, retry_safe, description| Failure {
        code: code.into(),
        description,
        retry_safe,
        problems: Vec::new(),
    };
    let none = || {
        let description = format!("work `{work}` has no files of an unfinished step");
        refused("no-unfinished-step", "work", description)
    };
    let left = shared
        .core
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .unfinished_step(work)
        .map_err(failure)?;
    let (step, visit) = left.ok_or_else(none)?;
    let (files, content) = (shared.unfinished_files)(work, path)
        .map_err(|description| failed("executor-unreachable", true, description))?
        .map_err(|description| failed("executor-failed", false, description))?;
    if files.is_empty() {
        return Err(none());
    }
    let Some(path) = path else {
        let changed_by = format!("unfinished {step} visit {visit}");
        return Ok(Reply::Files {
            files: files
                .into_iter()
                .map(|path| FileView {
                    path,
                    changed_by: changed_by.clone(),
                })
                .collect(),
        });
    };
    let content = content.ok_or_else(|| {
        let description = format!("the unfinished {step} of `{work}` left no file `{path}`");
        refused("unknown-file", "path", description)
    })?;
    Ok(Reply::Content { content })
}
