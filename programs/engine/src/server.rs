use std::any::Any;
use std::io;
use std::iter::{repeat, successors};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use contracts::{
    Bytes, CLIENT, Failure, FileView, Instance, InterruptedSession, Reply, Request, Response,
    SentRequest, receive_request, send_message,
};
use domain::Cleanup;
use workflow::{Factory, Machine, Problem, Refusal, UnfinishedFiles};
use workspace::{Backup, Fault, Sha256};

use crate::core::{
    Core, FIRST_WAIT, Interrupted, LONGEST_WAIT, Task, checksum, commanded, failure, now,
};
use crate::executor::lock;
use crate::findings::{Look, looks};
use crate::restore;
use crate::store::GitStore;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

// how long an engine that ended still waits for a client to take the answer it was given
const ANSWERS: Duration = Duration::from_secs(10);
// how long an interrupt waits for the sessions to end: the ten seconds in which a harness is asked, and the six in which
// its end is forced and confirmed, fit into it
const INTERRUPT: Duration = Duration::from_secs(20);
// how often it asks again for the end of those that have not ended
const ASK_AGAIN: Duration = Duration::from_millis(100);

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
        lock(&self.0.core).stop();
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
    let no_restore = restore::keep_out(&options.workspace)?;
    // before the store is opened, since that would make an empty one beside the marker of a restore that was cut short
    restore::marker(&options.workspace)?;
    let store = workspace::Store::open(&options.workspace)?;
    // a restore looks for the lock of the store, which is held from here on
    drop(no_restore);
    let head = store.head()?;
    let factory = Factory::new(GitStore(store));
    contracts::refuse_replaced()?;
    // once more behind the lock of the store, as another engine may have taken the restore over meanwhile
    if let Some(marker) = restore::marker(&options.workspace)? {
        restore::take_over(marker, &head, &options, &factory)?;
    }
    let mut core = Core::new(
        options.instance.clone(),
        factory,
        machine.stopper(),
        machine.running_total(),
        machine.budget(),
        machine.stopping(),
    )?;
    let state = core.state();
    let state = state.map_err(|refusal| io::Error::other(failure(refusal).description))?;
    let looks = looks(&state);
    let unasked = looks.iter().flatten().flat_map(Look::not_asked);
    core.findings = unasked.collect();
    let listener = contracts::bind_private(&options.channel)?;
    let shared = Arc::new(Shared {
        options,
        core: Mutex::new(core),
        work_arrived: Condvar::new(),
        answered: Condvar::new(),
        over: OnceLock::new(),
        unfinished_files: machine.unfinished_files(),
    });
    let machine = Arc::new(machine);
    if let Some([executor, hosting]) = looks {
        // as a work waits for the executor, and as an operation for the hosting
        let waits = successors(Some(FIRST_WAIT), |last| Some(LONGEST_WAIT.min(*last * 2)));
        look_for_newer(&shared, &machine, executor, waits)?;
        look_for_newer(&shared, &machine, hosting, repeat(machine.interval()))?;
    }
    depend_on(&shared, "starts the steps", move |shared| {
        dispatch(shared, &machine);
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

// Starts a thread that asks whoever may hold something newer than the restored backup until all have answered, with the
// core free and with these waits between.
fn look_for_newer(
    shared: &Arc<Shared>,
    machine: &Arc<impl Machine + 'static>,
    mut look: Look,
    waits: impl Iterator<Item = Duration> + Send + 'static,
) -> io::Result<()> {
    let (shared, machine) = (Arc::clone(shared), Arc::clone(machine));
    thread::Builder::new().spawn(move || {
        let state = || lock(&shared.core).state();
        let tell = |asked, findings| {
            lock(&shared.core).findings.insert(asked, findings);
        };
        for wait in waits {
            if look.ask(machine.as_ref(), state, tell) || lock(&shared.core).stops() {
                return;
            }
            thread::sleep(wait);
        }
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
// the limit of a harness passes, behind each record that a parent was owed for its child works and a while after a look
// that failed. It returns once an engine that stops has ended.
fn dispatch(shared: &Arc<Shared>, machine: &Arc<impl Machine + 'static>) {
    let mut core = lock(&shared.core);
    loop {
        while let Some(task) = core.next_task() {
            let work = match &task {
                Task::Step(request) => &request.work,
                Task::Collect(collection) => &collection.work,
                Task::CleanUp { work, .. } | Task::RemoveFiles { work, .. } => work,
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
                machine.run_step((*request).clone(), &mut |learned| {
                    lock(&shared.core).record_start(&request, learned)
                })
            }))
            .unwrap_or_else(|death| Err(format!("the thread of the step died: {}", said(death))));
            lock(&shared.core).finish(&request, end);
        }
        Task::Collect(collection) => {
            let bring = || machine.bring_commits(&collection);
            let contained = catch_unwind(AssertUnwindSafe(bring))
                .unwrap_or_else(|death| Err(format!("its thread died: {}", said(death))));
            lock(&shared.core).collected(&collection, contained);
        }
        Task::CleanUp {
            work,
            filed_at,
            repositories,
            cancelled,
            before_restore,
        } => {
            let cleanup = catch_unwind(AssertUnwindSafe(|| {
                machine.end_work(&work, filed_at, &repositories, cancelled, before_restore)
            }))
            .unwrap_or_else(|death| {
                let died = format!("the cleanup did not finish: {}", said(death));
                // the executor may not have been asked yet
                Cleanup {
                    left: vec![died.clone()],
                    files_stayed: Some(died),
                }
            });
            lock(&shared.core).cleaned(&work, cleanup);
        }
        Task::RemoveFiles { work, filed_at } => {
            let remove = || machine.remove_files(&work, filed_at);
            let removed = catch_unwind(AssertUnwindSafe(remove))
                .unwrap_or_else(|death| Err(format!("its thread died: {}", said(death))));
            lock(&shared.core).files_removed(&work, removed);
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
        Ok(SentRequest {
            request: Request::InterruptSessions,
            ..
        }) => Response::Ok(interrupt(shared)),
        Ok(mut sent) => {
            let mut response = match sent.identity.take() {
                Some(identity) => {
                    // with the core free, since a command may bring large files
                    let lines = checksum(&mut sent);
                    // it is there wherever an identity is
                    let sent_at = sent.sent_at.unwrap_or_default();
                    match sent.request {
                        Request::Backup { path } => {
                            back_up(shared, &identity, &sent_at, &lines, path)
                        }
                        request => {
                            lock(&shared.core).carry_out(&identity, &sent_at, &lines, request)
                        }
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
fn back_up(
    shared: &Shared,
    identity: &str,
    sent_at: &str,
    lines: &Sha256,
    path: String,
) -> Response {
    let options = &shared.options;
    let mut core = lock(&shared.core);
    let record = match core.state() {
        Ok(state) => state.record,
        Err(refusal) => return commanded(Err(refusal)),
    };
    let at = contracts::utc(now());
    let request = Request::Backup { path: path.clone() };
    let taken = core.carry_out(identity, sent_at, lines, request);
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

// Waits with the core free, so the ends are recorded meanwhile and no other command is held. The machine is asked again
// and again, since it has no connection yet to stop for a step that was handed out a moment ago.
fn interrupt(shared: &Shared) -> Reply {
    let deadline = Instant::now() + INTERRUPT;
    let mut core = lock(&shared.core);
    let interrupted = core.interrupt();
    while core.stop_interrupted(&interrupted) && Instant::now() < deadline {
        core = shared
            .work_arrived
            .wait_timeout(core, ASK_AGAIN)
            .map_or_else(|poisoned| poisoned.into_inner().0, |(core, _)| core);
    }
    drop(core);
    let ended = |one: Interrupted| {
        Some(InterruptedSession {
            work: one.work,
            step: one.step?,
            ended: one.ended.get() == Some(&true),
        })
    };
    Reply::Interrupted {
        sessions: interrupted.into_iter().filter_map(ended).collect(),
    }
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
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc;

    use workflow::{Learned, StepEnd, StepRequest, Stopper};

    use super::*;
    use crate::LocalExecutor;

    // an engine on a store of its own, which meets no executor
    fn started(name: &str) -> (PathBuf, Engine) {
        let channel = PathBuf::from("/nonexistent/executor.sock");
        let service = contracts::Service::new("executor", PathBuf::from("/nonexistent"));
        let machine = LocalExecutor::from_env(channel, PathBuf::new(), service, "main".into());
        started_on(name, machine.unwrap())
    }

    fn started_on(name: &str, machine: impl Machine + 'static) -> (PathBuf, Engine) {
        let root = crate::tests::root(name);
        let options = Options {
            instance: "main".into(),
            workspace: root.join("workspace"),
            works: root.join("works"),
            configuration: root.join("config"),
            channel: root.join("run/engine.sock"),
        };
        let engine = start(options, machine).unwrap();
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
    fn an_interrupt_asks_again_for_a_step_that_had_nothing_to_stop_yet() {
        // a machine whose step has a connection to stop only where it is asked for the third time
        #[derive(Default)]
        struct Late(Arc<AtomicU32>);

        impl Machine for Late {
            fn run_step(
                &self,
                _: StepRequest,
                _: &mut dyn FnMut(&Learned) -> Result<StepRequest, String>,
            ) -> Result<StepEnd, String> {
                while self.0.load(Ordering::SeqCst) < 3 {
                    thread::sleep(Duration::from_millis(20));
                }
                Err("its preparation was given up".into())
            }

            fn stopper(&self) -> Stopper {
                let asked = Arc::clone(&self.0);
                Arc::new(move |_| {
                    asked.fetch_add(1, Ordering::SeqCst);
                })
            }
        }

        let (root, engine) = started_on("asks-again", Late::default());
        let shared = &engine.0;
        for request in [
            serde_json::json!({"command": "add-project", "project": "bookshop", "forbidden": [],
                "repositories": [{"name": "api", "address": "github:owner/api", "base": "main"}]}),
            serde_json::json!({"command": "add-flow",
                "text": "flow quick\nrounds 1\nsession Build class=standard\n"}),
            serde_json::json!({"command": "file-work", "project": "bookshop", "flow": "quick",
                "harness": "stand-in", "repositories": [],
                "request": "Add price alerts.", "attachments": []}),
        ] {
            let response = lock(&shared.core).handle(serde_json::from_value(request).unwrap());
            assert!(matches!(response, Response::Ok(_)), "{response:?}");
        }
        shared.work_arrived.notify_all();
        // the step is handed out, and begins no session
        while lock(&shared.core).interrupt().is_empty() {
            thread::sleep(Duration::from_millis(20));
        }
        let begun = Instant::now();
        let sessions = Vec::new();
        assert_eq!(interrupt(shared), Reply::Interrupted { sessions });
        assert!(begun.elapsed() < INTERRUPT / 2, "it asked once and waited");
        engine.stop();
        assert_eq!(engine.wait(), Ok(()));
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
