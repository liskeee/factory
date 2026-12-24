use std::any::Any;
use std::io::{self, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::panic::{AssertUnwindSafe, catch_unwind};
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
use crate::executor::lock;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub struct Options {
    // the name of the instance in the branch of every work, `main` for the default one
    pub instance: String,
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
        // shortcut: any value of FACTORY_INSTANCE is taken; the check of its form comes with the lifecycle of instances
        let instance = std::env::var("FACTORY_INSTANCE")
            .ok()
            .filter(|instance| !instance.is_empty());
        let directory = match &instance {
            Some(instance) => format!("factory-{instance}"),
            None => "factory".to_string(),
        };
        Ok(Options {
            instance: instance.unwrap_or_else(|| "main".into()),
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
    let core = Core::new(
        options.instance,
        store,
        machine.stopper(),
        machine.running_total(),
        machine.budget(),
    )?;
    let shared = Arc::new(Shared {
        core: Mutex::new(core),
        work_arrived: Condvar::new(),
        unfinished_files: machine.unfinished_files(),
    });
    let listener = contracts::bind_private(&options.channel)?;
    let dispatcher = Arc::clone(&shared);
    thread::spawn(move || dispatch(&dispatcher, &Arc::new(machine)));
    let accepting = thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let shared = Arc::clone(&shared);
            // `thread::spawn` would panic where the system refuses a thread, and end this one for every client
            let served = thread::Builder::new().spawn(move || {
                if let Err(error) = serve(&shared, stream) {
                    failed_connection(&error);
                }
            });
            if let Err(error) = served {
                failed_connection(&error);
            }
        }
    });
    Ok(Engine { accepting })
}

fn failed_connection(error: &io::Error) {
    // `eprintln` would panic on a full log, and end the thread that takes every client
    let _ = writeln!(
        io::stderr(),
        "factory-engine: a client connection failed: {error}"
    );
}

// Starts every task that can start now on a thread of its own. It looks again at each request of a client but the
// polled view, at the end of each task, when a work comes back to its step or to the record of its cleanup, when the
// limit of a harness passes and a while after a look that failed.
fn dispatch(shared: &Arc<Shared>, machine: &Arc<impl Machine + 'static>) {
    let mut core = lock(&shared.core);
    loop {
        while let Some(task) = core.next_task() {
            let work = match &task {
                Task::Step(request) => &request.work,
                Task::CleanUp { work, .. } => work,
            }
            .clone();
            let (shared, machine) = (Arc::clone(shared), Arc::clone(machine));
            let started =
                thread::Builder::new().spawn(move || carry_out(&shared, machine.as_ref(), task));
            // `thread::spawn` panics where the system refuses a thread, and would end this one for every work
            if let Err(error) = started {
                eprintln!("factory-engine: no thread for a task of {work}: {error}");
                core.hand_back(&work);
                break;
            }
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
}

// A task whose thread dies is handed on as one that failed, so its work is in flight no longer.
fn carry_out(shared: &Shared, machine: &impl Machine, task: Task) {
    match task {
        Task::Step(request) => {
            let end = catch_unwind(AssertUnwindSafe(|| {
                machine.run_step((*request).clone(), &mut |starts| {
                    lock(&shared.core).record_start(&request, starts)
                })
            }))
            .unwrap_or_else(|death| Err(format!("the thread of the step died: {}", said(death))));
            lock(&shared.core).finish(&request, end);
        }
        Task::CleanUp {
            work,
            repositories,
            cancelled,
        } => {
            let left = catch_unwind(AssertUnwindSafe(|| {
                machine.end_work(&work, &repositories, cancelled)
            }))
            .unwrap_or_else(|death| vec![format!("the cleanup did not finish: {}", said(death))]);
            lock(&shared.core).cleaned(&work, left);
        }
    }
    shared.work_arrived.notify_all();
}

// what a thread said as it died, which reaches the owner's terminal
fn said(death: Box<dyn Any + Send>) -> String {
    let said = death
        .downcast_ref::<&str>()
        .map(|said| said.to_string())
        .or_else(|| death.downcast_ref::<String>().cloned());
    contracts::escaped(&said.unwrap_or_else(|| "it gave no reason".into()))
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
            // a waiting command asks for this view every 20 ms, and a view makes no work ready
            let polled = matches!(request, Request::ShowWork { .. });
            let response = lock(&shared.core).handle(request);
            if !polled {
                shared.work_arrived.notify_all();
            }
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
    let left = lock(&shared.core).unfinished_step(work).map_err(failure)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_dead_thread_said_reaches_the_owner_escaped() {
        let (forged, shown) = (
            "no page\u{1b}[2J\nstatus: ended",
            "no page\\u{1b}[2J\\u{a}status: ended",
        );
        // a panic carries a text with no arguments as `&str` and any other as `String`
        assert_eq!(said(Box::new(forged)), shown);
        assert_eq!(said(Box::new(forged.to_string())), shown);
        assert_eq!(said(Box::new(7)), "it gave no reason");
    }
}
