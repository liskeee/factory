use std::any::Any;
use std::io;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use contracts::{
    Bytes, CLIENT, Failure, FileView, Instance, Reply, Request, Response, SentRequest,
    receive_request, send_message,
};
use workflow::{Factory, Machine, Problem, Refusal, UnfinishedFiles};
use workspace::{Backup, Fault, Sha256};

use crate::core::{Core, Task, checksum, commanded, failure, now};
use crate::executor::lock;
use crate::restore;
use crate::store::GitStore;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

// how long an engine that ended still waits for a client to take the answer it was given
const ANSWERS: Duration = Duration::from_secs(10);

pub struct Options {
    // the name of the instance in the branch of every work, `main` for the default one
    pub instance: String,
    pub workspace: PathBuf,
    // where the executor of this machine keeps the files of each work
    pub works: PathBuf,
    // what a backup holds beside the store
    pub configuration: PathBuf,
    pub channel: PathBuf,
}

impl Options {
    pub fn of(instance: &Instance) -> Result<Options, String> {
        Ok(Options {
            instance: instance.name().into(),
            workspace: instance.store()?,
            works: instance.state()?.join("works"),
            configuration: instance.configuration()?,
            channel: instance.channel_path()?,
        })
    }
}

struct Shared {
    options: Options,
    core: Mutex<Core>,
    work_arrived: Condvar,
    answered: Condvar,
    // how the engine ended: at a stop, or with a thread that died
    over: OnceLock<Result<(), String>>,
    unfinished_files: UnfinishedFiles,
}

#[derive(Clone)]
pub struct Engine(Arc<Shared>);

impl Engine {
    // asks the engine to stop in its ordinary way: it starts nothing more and ends once what runs has ended
    pub fn stop(&self) {
        lock(&self.0.core).stopping = true;
        self.0.work_arrived.notify_all();
    }

    // Waits for the end of the engine, after which the program is to end. It takes no command any more, so that the
    // exit cuts no record.
    pub fn wait(&self) -> Result<(), String> {
        let over = self.0.over.wait().clone();
        let core = lock(&self.0.core);
        let quiet = self
            .0
            .answered
            .wait_timeout_while(core, ANSWERS, |core| core.answering > 0);
        std::mem::forget(quiet);
        over
    }
}

pub fn start(options: Options, machine: impl Machine + 'static) -> io::Result<Engine> {
    // before the store is opened, since that would make an empty one beside the marker of a restore that was cut short
    restore::marker(&options.workspace)?;
    let store = workspace::Store::open(&options.workspace)?;
    let head = store.head()?;
    let factory = Factory::new(GitStore(store));
    contracts::refuse_replaced()?;
    // once more behind the lock of the store, as a restore may have put this one here meanwhile
    if let Some(marker) = restore::marker(&options.workspace)? {
        restore::take_over(marker, &head, &options, &factory)?;
    }
    let core = Core::new(
        options.instance.clone(),
        factory,
        machine.stopper(),
        machine.running_total(),
        machine.budget(),
    )?;
    let listener = contracts::bind_private(&options.channel)?;
    let shared = Arc::new(Shared {
        options,
        core: Mutex::new(core),
        work_arrived: Condvar::new(),
        answered: Condvar::new(),
        over: OnceLock::new(),
        unfinished_files: machine.unfinished_files(),
    });
    depend_on(&shared, "starts the steps", |shared| {
        dispatch(shared, &Arc::new(machine));
    })?;
    depend_on(&shared, "takes the clients", move |shared| {
        let shared = Arc::clone(shared);
        contracts::serve_each(
            &listener,
            move |stream| serve(&shared, stream),
            failed_connection,
        )
    })?;
    Ok(Engine(shared))
}

// Starts a thread without which the engine can do nothing: the engine is over as it ends, and has failed where it died.
fn depend_on(
    shared: &Arc<Shared>,
    does: &'static str,
    run: impl FnOnce(&Arc<Shared>) + Send + 'static,
) -> io::Result<()> {
    let shared = Arc::clone(shared);
    thread::Builder::new().spawn(move || {
        let ended = catch_unwind(AssertUnwindSafe(|| run(&shared)));
        let died = |death| format!("the thread that {does} died: {}", said(death));
        // the first end is the one that counts
        let _ = shared.over.set(ended.map_err(died));
    })?;
    Ok(())
}

fn failed_connection(error: &io::Error) {
    contracts::log(&format!(
        "factory-engine: a client connection failed: {error}"
    ));
}

// Starts every task that can start now on a thread of its own. It looks again at each request of a client but the
// polled view, at the end of each task, when a work comes back to its step or to a record that the store refused, when
// the limit of a harness passes and a while after a look that failed. It returns once an engine that stops has ended.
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
                contracts::log(&format!(
                    "factory-engine: no thread for a task of {work}: {error}"
                ));
                core.hand_back(&work);
                break;
            }
        }
        if core.has_ended() {
            return;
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
            filed_at,
            repositories,
            cancelled,
            before_restore,
        } => {
            let left = catch_unwind(AssertUnwindSafe(|| {
                machine.end_work(&work, filed_at, &repositories, cancelled, before_restore)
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
    let own = CLIENT.hello("factory-engine", VERSION);
    let opened = contracts::greet(stream, "factory", &CLIENT, &own)?;
    let Some((mut reader, mut writer)) = opened else {
        return Ok(());
    };
    let received = receive_request(&mut reader);
    lock(&shared.core).answering += 1;
    let request = received.as_ref().map(|sent| &sent.request);
    let stop = matches!(request, Ok(Request::StopEngine));
    // a waiting command asks for this view every 20 ms, and a view makes no work ready
    let polled = matches!(request, Ok(Request::ShowWork { .. }));
    let response = match received {
        Ok(SentRequest {
            request: Request::UnfinishedFiles { work, path },
            ..
        }) => match unfinished_files(shared, &work, path.as_deref()) {
            Ok(reply) => Response::Ok(reply),
            Err(failure) => Response::Refused(failure.into()),
        },
        Ok(mut sent) => {
            let mut response = match sent.identity.take() {
                Some(identity) => {
                    // with the core free, since a command may bring large files
                    let lines = checksum(&mut sent);
                    match sent.request {
                        Request::Backup { path } => back_up(shared, &identity, &lines, path),
                        request => lock(&shared.core).carry_out(&identity, &lines, request),
                    }
                }
                None => lock(&shared.core).handle(sent.request),
            };
            if !polled {
                shared.work_arrived.notify_all();
            }
            // with the core free too, since the store may have many files
            if let Response::Ok(Reply::Status { store_bytes, .. }) = &mut response {
                match workspace::size(&shared.options.workspace) {
                    Ok(bytes) => *store_bytes = Some(bytes),
                    Err(error) => {
                        let refusal = Refusal::Store(error.to_string());
                        response = Response::Refused(failure(refusal).into());
                    }
                }
            }
            response
        }
        Err(failure) => {
            // the sender may still write, and would then not read a refusal that the socket cannot hold
            let _ = writer.shutdown(Shutdown::Read);
            Response::Refused(failure.into())
        }
    };
    let written = send_message(&mut writer, response);
    lock(&shared.core).answering -= 1;
    shared.answered.notify_all();
    if stop {
        // the connection of a stop tells its client of the end of this program, so it stays until one of the two goes
        let _ = io::copy(&mut reader, &mut io::sink());
    }
    written
}

// Makes a backup with the core free, since a large store takes minutes. It holds the store up to the last record before
// that of its command, so a store that is restored from it has no command that never ends.
fn back_up(shared: &Shared, identity: &str, lines: &Sha256, path: String) -> Response {
    let options = &shared.options;
    let mut core = lock(&shared.core);
    let record = match core.last_record() {
        Ok(record) => record,
        Err(refusal) => return commanded(Err(refusal)),
    };
    let at = contracts::utc(now());
    let request = Request::Backup { path: path.clone() };
    let taken = core.carry_out(identity, lines, request);
    // refused, or answered with the receipt of the same command
    if taken != Response::Ok(Reply::Done) {
        return taken;
    }
    core.backups += 1;
    drop(core);
    let backup = Backup {
        path: Path::new(&path),
        store: &options.workspace,
        record,
        made: &at,
        instance: &options.instance,
        configuration: &options.configuration,
    };
    let made = catch_unwind(AssertUnwindSafe(|| backup.make())).unwrap_or_else(|death| {
        let died = format!("its thread died: {}", said(death));
        Err(Fault::Failed(died))
    });
    let made = made.map_err(|fault| {
        let (code, description) = match fault {
            Fault::Taken(told) => ("path-exists", told),
            Fault::Misplaced(told) => ("path-invalid", told),
            Fault::Failed(error) => {
                let error = contracts::escaped(&error);
                let told = format!("no backup was made at `{path}`: {error}");
                ("backup-failed", told)
            }
        };
        Problem {
            code,
            field: Some("path"),
            description,
        }
    });
    lock(&shared.core).end_backup(identity, path, at, made)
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
    let (step, visit, known) = left.ok_or_else(none)?;
    let left = (shared.unfinished_files)(work, known.filed_at, &known.sessions, path);
    let (files, content) = left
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
    Ok(Reply::Content {
        content: Bytes(content),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::LocalExecutor;

    // an engine on a store of its own, which meets no executor
    fn started(name: &str) -> (PathBuf, Engine) {
        let root =
            std::env::temp_dir().join(format!("factory-engine-{name}-{}", std::process::id()));
        let options = Options {
            instance: "main".into(),
            workspace: root.join("workspace"),
            works: root.join("works"),
            configuration: root.join("config"),
            channel: root.join("run/engine.sock"),
        };
        let channel = root.join("run/executor.sock");
        let machine = LocalExecutor::from_env(channel, root.join("state"), "main".into());
        let engine = start(options, machine.unwrap()).unwrap();
        (root, engine)
    }

    #[test]
    fn an_engine_ends_well_at_a_stop_and_with_a_failure_where_a_thread_it_needs_dies() {
        let (root, engine) = started("ends-well");
        engine.stop();
        assert_eq!(engine.wait(), Ok(()));
        std::fs::remove_dir_all(root).unwrap();

        let (root, engine) = started("ends-badly");
        depend_on(&engine.0, "starts the steps", |_| panic!("no page")).unwrap();
        let died = "the thread that starts the steps died: no page";
        assert_eq!(engine.wait(), Err(died.into()));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_engine_that_ended_waits_until_the_answers_on_their_way_are_sent() {
        let (root, engine) = started("answers");
        lock(&engine.0.core).answering = 1;
        engine.stop();
        assert_eq!(engine.0.over.wait(), &Ok(()));
        let (says, heard) = mpsc::channel();
        let waits = engine.clone();
        thread::spawn(move || says.send(waits.wait()));
        let early = heard.recv_timeout(Duration::from_millis(300));
        assert!(early.is_err(), "the exit cuts an answer");
        lock(&engine.0.core).answering = 0;
        engine.0.answered.notify_all();
        // well before the limit
        assert_eq!(heard.recv_timeout(ANSWERS / 2), Ok(Ok(())));
        std::fs::remove_dir_all(root).unwrap();
    }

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
