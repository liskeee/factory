mod drain;
mod locks;
mod operation;
mod programs;
mod readiness;
mod session;

use std::fs::{self, File};
use std::io;
use std::net::Shutdown;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use contracts::{
    BringReport, EndRefused, EndRefusedEnd, EndReport, Failure, HeldReport, Instance, MACHINE,
    Order, PrepareReport, PushReport, SessionReport, UNRESOLVED_EXECUTION, UnfinishedReport,
    receive_order, send_message,
};
use drain::Drain;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
// the status of an end the executor could not confirm, which its service never restarts
const UNCONFIRMED: i32 = 10;
// The path of a socket holds 107 bytes, and the longest below the state directory is that of the mediator of a push.
// shortcut: a work past `w99999` may find no room, lower the limit once a store comes near that many
const STATE_PATH_LIMIT: usize =
    107 - "/works/w99999/".len() - operation::RUNTIME.len() - "/mediator.sock".len();

pub struct Options {
    pub channel: PathBuf,
    pub control: PathBuf,
    pub state: PathBuf,
    pub harness: Option<PathBuf>,
    pub scenes: Option<PathBuf>,
    // the stand-in harness of the tests may shorten the silence limit; no real harness can
    pub stand_in_silence: Duration,
    // past which every isolated Git is ended by force: a session may leave a clone in which Git waits for good, and so
    // does a push whose answer ends whole, but inside its report. Fixed; it stands here only so a test can shorten it.
    pub git_limit: Duration,
    pub owner_home: Option<PathBuf>,
    pub roles: PathBuf,
}

impl Options {
    fn of(instance: &Instance) -> Result<Options, String> {
        let state = instance.state()?;
        let bytes = state.as_os_str().len();
        if bytes > STATE_PATH_LIMIT {
            return Err(format!(
                "the state directory {} has a path of {bytes} bytes, and only up to {STATE_PATH_LIMIT} leave room for the sockets of its works",
                state.display()
            ));
        }
        let path = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
        Ok(Options {
            channel: instance.executor_channel_path()?,
            control: instance.executor_control_channel_path()?,
            state,
            harness: path("FACTORY_STAND_IN_HARNESS").map(PathBuf::from),
            scenes: path("FACTORY_STAND_IN_SCENES").map(PathBuf::from),
            stand_in_silence: match std::env::var("FACTORY_STAND_IN_SILENCE_SECONDS") {
                Ok(seconds) => Duration::from_secs(seconds.parse().map_err(|_| {
                    format!("FACTORY_STAND_IN_SILENCE_SECONDS is `{seconds}`, which is no number of seconds")
                })?),
                Err(_) => sessions::SILENCE,
            },
            git_limit: sessions::SILENCE,
            // without HOME an order for a harness with a login says so; one that names no place is refused at once
            owner_home: std::env::var_os("HOME")
                .map(|_| instance.home())
                .transpose()?,
            roles: std::env::current_exe().map_err(|error| error.to_string())?,
        })
    }
}

fn main() -> ExitCode {
    let arguments: Vec<_> = std::env::args_os().collect();
    if let Some(code) = sandbox::run_role(&arguments) {
        return code;
    }
    if let Some(argument) = arguments.get(1) {
        let argument = contracts::escaped(&argument.to_string_lossy());
        contracts::log(&format!(
            "factory-executor: unexpected `{argument}`: the program takes no argument"
        ));
        return ExitCode::from(2);
    }
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            contracts::log(&format!("factory-executor: {error}"));
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let instance = Instance::from_env()?;
    let options = Options::of(&instance)?;
    // no other user of the machine reads what the works leave there; a directory that is there keeps its mode
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&options.state)
        .map_err(|error| error.to_string())?;
    let lock = File::create(instance.executor_lock()?).map_err(|error| error.to_string())?;
    take(&lock, &options.state)?;
    // it starts its helpers from its own file, and would mix two versions
    contracts::refuse_replaced().map_err(|error| error.to_string())?;
    // no session runs yet, so a lock in there was left by one that ended with the executor before this one
    let _ = sandbox::remove_tree(&options.state.join(session::LOGIN_DIRECTORY));
    // before a program can reach the executor, so that the signal never ends one that serves
    let end_asked = contracts::end_signal().map_err(|error| error.to_string())?;
    let drain = Arc::new(Drain::new(&options.state));
    let signalled = Arc::clone(&drain);
    std::thread::spawn(move || {
        end_asked();
        signalled.signal();
    });
    let drained = Arc::clone(&drain);
    std::thread::spawn(move || {
        drained.wait();
        std::process::exit(0);
    });
    let options = Arc::new(options);
    let control = contracts::bind_private(&options.control).map_err(|error| error.to_string())?;
    let (of_control, drain_of_control) = (Arc::clone(&options), Arc::clone(&drain));
    // the control channel is served beside the engine's
    std::thread::spawn(move || {
        let serve = programs::serve;
        listen(
            &control,
            of_control,
            drain_of_control,
            "control channel",
            serve,
        );
    });
    let listener = contracts::bind_private(&options.channel).map_err(|error| error.to_string())?;
    listen(&listener, options, drain, "engine", serve)
}

fn take(lock: &File, state: &Path) -> Result<(), String> {
    let state = state.display();
    match contracts::take_lock(lock) {
        Ok(true) => Ok(()),
        Ok(false) => Err(format!("another executor owns the state at {state}")),
        Err(error) => Err(format!(
            "the lock of the state at {state} cannot be taken: {error}"
        )),
    }
}

// One thread has an order or a readiness check from its connection to its report: an isolated execution dies with the
// thread that started it.
fn listen(
    listener: &UnixListener,
    options: Arc<Options>,
    drain: Arc<Drain>,
    peer: &'static str,
    serve: fn(&Options, &Drain, UnixStream) -> io::Result<()>,
) -> ! {
    contracts::serve_each(
        listener,
        move |stream| serve(&options, &drain, stream),
        move |error| failed_connection(peer, error),
    )
}

fn failed_connection(peer: &str, error: &io::Error) {
    contracts::log(&format!(
        "factory-executor: a connection of the {peer} failed: {error}"
    ));
}

// The connection of an order, closed as the thread of the order ends, also by a panic. The watch of a session holds the
// socket open too, and the engine would wait for good for a report that never comes.
struct Closing(UnixStream);

impl Drop for Closing {
    fn drop(&mut self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

// what the executor says of itself on both of its sockets
const COMPONENT: &str = "factory-executor";

fn serve(options: &Options, drain: &Drain, stream: UnixStream) -> io::Result<()> {
    let _closing = Closing(stream.try_clone()?);
    let own = MACHINE.hello(COMPONENT, VERSION);
    // from the welcome, which tells the engine whether new work is taken, until the report is written
    // shortcut: a drain waits for good for an engine that was welcomed and hangs before its order, limit the time for the
    // order once an owner meets a drain with no session that does not end
    let mut in_hand = None;
    let mut refuses = None;
    let opened = contracts::greet_for_work(stream, "factory-engine", &MACHINE, &own, || {
        in_hand = Some(drain.take());
        refuses = drain.refuses_work();
        refuses.map(str::to_string)
    })?;
    let Some((mut reader, mut writer)) = opened else {
        return Ok(());
    };
    match receive_order(&mut reader) {
        Ok(Some(order)) if refuses.is_some() && order.is_new_work() => Err(io::Error::other(
            "it ordered new work after a welcome that refused it",
        )),
        Ok(Some(order)) => {
            if let (Order::RunSession(order), Some(in_hand)) = (&order, &in_hand) {
                let engine = rustix::net::sockopt::socket_peercred(&writer)?.pid;
                in_hand.runs(&order.work, &order.step, &order.harness, engine);
                in_hand.wait_for_place(|| session::given_up(&writer));
            }
            carry_out(options, order, writer)
        }
        // an engine whose work was refused, or whose store did not record the start, orders nothing
        Ok(None) => Ok(()),
        Err((kind, failure)) => {
            // the engine may still write, and would then not read a refusal that the socket cannot hold
            let _ = writer.shutdown(Shutdown::Read);
            refuse(kind.as_deref(), failure, &mut writer)
        }
    }
}

// Answers an order that cannot be read in the form of its own report, which is all that its sender reads. One of no kind
// that this program knows gets that of a session.
fn refuse(kind: Option<&str>, failure: Failure, writer: &mut UnixStream) -> io::Result<()> {
    match kind {
        Some("prepare-work") => send_message(writer, PrepareReport::Refused { failure }),
        Some("push-branch") => send_message(writer, PushReport::Refused { failure }),
        Some("bring-commits") => send_message(writer, BringReport::Refused { failure }),
        Some("end-work") => {
            let end = EndRefusedEnd::Refused;
            send_message(writer, EndReport::Refused(EndRefused { end, failure }))
        }
        Some("read-unfinished") => send_message(writer, UnfinishedReport::Refused { failure }),
        Some("list-works") => send_message(writer, HeldReport::Refused { failure }),
        _ => send_message(writer, SessionReport::Refused { failure }),
    }
}

fn carry_out(options: &Options, order: Order, mut writer: UnixStream) -> io::Result<()> {
    // the engine orders the cleanup or a fresh start of a work while a session it gave up may still be ending
    let hold = |work: &str| locks::lock(&options.state.join(format!("works/{work}")));
    // held past the report, so that no order of the work begins between an end that is not confirmed and the exit
    let (_work, _other);
    let (written, refused) = match order {
        Order::RunSession(order) => {
            _work = hold(&order.work);
            let report = session::run(options, &order, &session::EngineWatch::start(&writer)?);
            let refused = match &report {
                SessionReport::Refused { failure } => Some(failure.clone()),
                _ => None,
            };
            (send_message(&mut writer, report), refused)
        }
        Order::PrepareWork(order) => {
            _work = hold(&order.work);
            let engine = session::EngineWatch::start(&writer)?;
            if engine.gave_up() {
                return Err(io::Error::other(
                    "the engine gave up an order before it began",
                ));
            }
            let report = operation::prepare(options, &order, &engine);
            let refused = match &report {
                PrepareReport::Refused { failure } => Some(failure.clone()),
                _ => None,
            };
            (send_message(&mut writer, report), refused)
        }
        Order::PushBranch(order) => {
            _work = hold(&order.work);
            let report = operation::push(options, &order);
            let refused = match &report {
                PushReport::Refused { failure } => Some(failure.clone()),
                _ => None,
            };
            (send_message(&mut writer, report), refused)
        }
        Order::EndWork(order) => {
            _work = hold(&order.work);
            let report = operation::end(options, &order);
            (send_message(&mut writer, report), None)
        }
        Order::BringCommits(order) => {
            let report = match operation::both_works(&order) {
                Ok([lower, higher]) => {
                    _work = hold(lower);
                    _other = hold(higher);
                    // the cleanup of one of them may be done, and what the order makes would stay for good
                    if session::given_up(&writer) {
                        return Err(io::Error::other(
                            "the engine gave up an order before it began",
                        ));
                    }
                    operation::bring(options, &order)
                }
                Err(failure) => BringReport::Refused { failure },
            };
            let refused = match &report {
                BringReport::Refused { failure } => Some(failure.clone()),
                _ => None,
            };
            (send_message(&mut writer, report), refused)
        }
        // it only reads, and the owner reads also while a session of the work runs
        Order::ReadUnfinished(order) => {
            return send_message(&mut writer, operation::unfinished(options, &order));
        }
        Order::ListWorks(_) => return send_message(&mut writer, operation::list(options)),
    };
    if let Some(status) = status_after(written, refused) {
        // the sessions of the other works end with the executor, as in a crash
        std::process::exit(status);
    }
    Ok(())
}

// The status with which the executor ends after an order, if it ends. An end that could not be confirmed counts also
// when its report reaches no engine, as where the engine is gone.
fn status_after(written: io::Result<()>, refused: Option<Failure>) -> Option<i32> {
    if let Err(error) = written {
        failed_connection("engine", &error);
    }
    let failure = refused.filter(|failure| failure.code == UNRESOLVED_EXECUTION)?;
    contracts::log(&format!(
        "factory-executor: an execution could not be confirmed as ended; the executor takes no more work: {}",
        failure.description
    ));
    Some(UNCONFIRMED)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::fs::OpenOptionsExt;
    use std::process::Command;
    use std::sync::mpsc;
    use std::thread;

    use contracts::{RunSession, write_message};
    use rustix::fs::{CWD, FileType, Mode, OFlags};

    use super::*;

    // an executor on a state directory of its own, with the program of the stand-in harness and nothing else named
    pub fn options(name: &str) -> Options {
        let state = std::env::temp_dir().join(format!("executor-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&state);
        Options {
            channel: PathBuf::new(),
            control: PathBuf::new(),
            state,
            harness: Some("/usr/bin/true".into()),
            scenes: None,
            stand_in_silence: Duration::ZERO,
            git_limit: sessions::SILENCE,
            owner_home: None,
            roles: PathBuf::new(),
        }
    }

    // the directory of w1 as the filing that every order of these tests is of made it
    pub fn directory_of_w1(options: &Options) -> PathBuf {
        let work = options.state.join("works/w1");
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("filed"), "1").unwrap();
        work
    }

    pub fn session_order(repositories: serde_json::Value) -> RunSession {
        serde_json::from_value(serde_json::json!({
            "order": "run-session", "work": "w1", "filed_at": 1, "step": "Build", "visit": 1,
            "sessions": [1],
            "harness": session::STAND_IN, "configuration": null,
            "skill": null, "skills": [], "request": "", "start": {"start": "first"},
            "branch": "factory/main/w1", "toolchains": [], "reason": null, "answered": [],
            "repositories": repositories,
            "folder": [], "standing_answers": "", "instructions": [], "earlier": [],
        }))
        .unwrap()
    }

    // the orders that start an isolated execution: the preparation of a session, a push and a session of w1, and one that
    // brings it a commit
    fn isolated_orders() -> [serde_json::Value; 4] {
        let session = Order::RunSession(session_order(serde_json::json!([])));
        [
            serde_json::json!({"order": "prepare-work", "work": "w1", "filed_at": 1,
                "harness": session::STAND_IN,
                "configuration": null, "toolchains": [], "host_tools": [],
                "repositories": [{"name": "api", "address": "github:owner/api", "base": "main"}]}),
            serde_json::json!({"order": "push-branch", "work": "w1", "filed_at": 1,
                "repository": "api", "commit": "0".repeat(40), "slug": "owner/api", "branch": "factory/main/w1"}),
            serde_json::to_value(session).unwrap(),
            bringing("w1", "w2"),
        ]
    }

    // the order that brings a commit of one work to another
    fn bringing(work: &str, from: &str) -> serde_json::Value {
        serde_json::json!({"order": "bring-commits", "work": work, "filed_at": 1,
            "branch": format!("factory/main/{work}"), "from": from, "from_filed_at": 1,
            "repositories": [{"repository": "web", "start": null, "commit": "0".repeat(40)}]})
    }

    // the mirror of github:owner/api with one commit and no remote, which the executor takes as it is
    pub fn mirror(options: &Options) -> PathBuf {
        let mirror = options.state.join("mirrors/github/owner/api.git");
        fs::create_dir_all(&mirror).unwrap();
        fs::write(mirror.join("notes.md"), "base\n").unwrap();
        for command in [
            "git init --quiet --initial-branch=main",
            "git add --all",
            "git commit --quiet --message base",
        ] {
            shell(&mirror, command);
        }
        mirror
    }

    // what a shell command of the test in the directory prints, with an identity for its Git
    pub fn shell(directory: &Path, command: &str) -> String {
        let mut shell = Command::new("sh");
        shell.args(["-ec", command]).current_dir(directory).envs([
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_AUTHOR_NAME", "test"),
            ("GIT_AUTHOR_EMAIL", "test@localhost"),
            ("GIT_COMMITTER_NAME", "test"),
            ("GIT_COMMITTER_EMAIL", "test@localhost"),
        ]);
        let ran = sandbox::run_unisolated(&mut shell).unwrap();
        let told = String::from_utf8_lossy(&ran.stderr);
        assert!(ran.status.success(), "{command}: {told}");
        String::from_utf8(ran.stdout).unwrap()
    }

    // a program in the directory, with which the PATH of a child process of the test begins
    pub fn program(directory: &Path, name: &str, script: &str) {
        fs::write(directory.join("script"), script).unwrap();
        // `install` writes the program, so no other test of this process holds it open while it is started
        let mut install = Command::new("install");
        install.args(["-m", "755", "script", name]);
        assert!(install.current_dir(directory).status().unwrap().success());
    }

    // Runs a test of this program once more, in a process that has the directory as its own, the programs in it first
    // on the PATH and an identity for its Git, and gives what it logged.
    pub fn once_more(directory: &Path, test: &str) -> String {
        let identity = "[user]\nname = test\nemail = test@localhost\n";
        fs::write(directory.join("gitconfig"), identity).unwrap();
        let ran = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test])
            .current_dir(directory)
            .env("FACTORY_TEST_ONCE_MORE", "")
            .env("GIT_CONFIG_GLOBAL", directory.join("gitconfig"))
            .env("PATH", format!("{}:/usr/bin:/bin", directory.display()))
            .output()
            .unwrap();
        let told = String::from_utf8_lossy(&ran.stdout);
        assert!(told.contains("test result: ok. 1 passed"), "{told}");
        String::from_utf8_lossy(&ran.stderr).into_owned()
    }

    // Makes every Git in the repository stand at the configuration it reads.
    pub fn hold_git(repository: &Path) -> impl FnOnce() -> (File, Vec<u8>) + use<> {
        hold_readers(repository.join(".git/config"))
    }

    // Makes everyone who reads the file stand there, since it is a pipe from now on. The call this gives waits for the
    // first of them, puts the file back for those after it, and gives the end of the pipe at which that one waits, with
    // the content it waits for.
    fn hold_readers(file: PathBuf) -> impl FnOnce() -> (File, Vec<u8>) {
        let content = fs::read(&file).unwrap();
        fs::remove_file(&file).unwrap();
        let mode = Mode::RUSR | Mode::WUSR;
        rustix::fs::mknodat(CWD, &file, FileType::Fifo, mode, 0).unwrap();
        move || {
            let mut writes = File::options();
            // with NONBLOCK the pipe opens only where someone reads it
            writes
                .write(true)
                .custom_flags(OFlags::NONBLOCK.bits() as i32);
            let pipe = (0..500).find_map(|_| {
                thread::sleep(Duration::from_millis(20));
                writes.open(&file).ok()
            });
            fs::remove_file(&file).unwrap();
            fs::write(&file, &content).unwrap();
            (pipe.expect("nobody read the file"), content)
        }
    }

    // Holds the next Git in the mirror. The call this gives waits for that Git, has another order ask for the mirror
    // and lets Git go on. It tells whether that order entered beside Git, and gives the channel on which the order says
    // that it entered.
    pub fn hold_next_git(mirror: &Path) -> impl FnOnce() -> (bool, mpsc::Receiver<()>) {
        let (mirror, held) = (mirror.to_path_buf(), hold_git(mirror));
        move || {
            let (mut pipe, content) = held();
            let (says, entered) = mpsc::channel();
            thread::spawn(move || {
                let _held = locks::lock(&mirror);
                says.send(())
            });
            let beside_git = entered.recv_timeout(Duration::from_millis(200)).is_ok();
            pipe.write_all(&content).unwrap();
            (beside_git, entered)
        }
    }

    // Runs a test of this program once more, on this machine as the arguments of bubblewrap change it and with the
    // directory alone on the PATH, and gives what the test printed.
    pub fn on_a_machine(directory: &Path, arguments: &[&str], test: &str) -> String {
        let ran = Command::new(sandbox::BUBBLEWRAP)
            .current_dir(directory)
            .args(["--dev-bind", "/", "/"])
            .args(arguments)
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", "--show-output", test])
            .env("FACTORY_TEST_MACHINE", "")
            .env("GIT_DIR", "/nowhere")
            .env("PATH", directory)
            .output()
            .unwrap();
        String::from_utf8_lossy(&ran.stdout).into_owned()
    }

    #[test]
    fn a_lock_that_the_system_refuses_is_told_as_what_it_is() {
        // the descriptor of a path alone takes no lock
        let mut options = File::options();
        let options = options.read(true).custom_flags(OFlags::PATH.bits() as i32);
        let state = Path::new("/");
        assert_eq!(
            take(&options.open(state).unwrap(), state).unwrap_err(),
            "the lock of the state at / cannot be taken: Bad file descriptor (os error 9)"
        );
    }

    #[test]
    fn an_order_waits_for_the_one_before_it_on_its_work_and_for_none_of_another_work() {
        let options = Arc::new(options("orders"));
        let (says, heard) = mpsc::channel();
        let orders = |work: &'static str| {
            // a preparation with no repository and a push of one that handed nothing over ask the hosting nothing
            for order in [
                serde_json::json!({"order": "prepare-work", "work": work, "filed_at": 1,
                    "harness": session::STAND_IN,
                    "configuration": null, "repositories": [], "toolchains": [], "host_tools": []}),
                serde_json::json!({"order": "push-branch", "work": work, "filed_at": 1,
                    "repository": "api", "commit": "", "slug": "", "branch": ""}),
                serde_json::json!({"order": "end-work", "work": work, "filed_at": 1}),
            ] {
                let order = serde_json::from_value(order).unwrap();
                let (options, says) = (Arc::clone(&options), says.clone());
                thread::spawn(move || {
                    let (_engine, connection) = UnixStream::pair().unwrap();
                    let _ = carry_out(&options, order, connection);
                    says.send(work)
                });
            }
        };
        // an order of w1 is being carried out, as that of a session which the engine gave up and which still ends
        let first = locks::lock(&options.state.join("works/w1"));
        orders("w1");
        orders("w2");
        let next = || heard.recv_timeout(Duration::from_secs(10));
        assert_eq!([next(), next(), next()], [Ok("w2"); 3]);
        assert!(heard.recv_timeout(Duration::from_millis(200)).is_err());
        drop(first);
        assert_eq!([next(), next(), next()], [Ok("w1"); 3]);
        // no directory was made on a machine that has no commit identity
        let _ = fs::remove_dir_all(&options.state);
    }

    #[test]
    fn an_order_of_two_works_takes_the_lower_number_first_and_ends_beside_its_opposite_and_both_cleanups()
     {
        let options = Arc::new(options("two-works"));
        let place = |work| options.state.join(format!("works/{work}"));
        let (says, heard) = mpsc::channel();
        let ordered = |order: serde_json::Value| {
            let order = serde_json::from_value(order).unwrap();
            let (options, says) = (Arc::clone(&options), says.clone());
            thread::spawn(move || {
                let (_engine, connection) = UnixStream::pair().unwrap();
                says.send(carry_out(&options, order, connection).is_ok())
            });
        };
        let is_free = |work| {
            let asked = std::cell::Cell::new(false);
            locks::lock_unless(&place(work), || asked.replace(true)).is_some()
        };
        let next = || heard.recv_timeout(Duration::from_secs(10));
        let both = [("w9", "w10"), ("w10", "w9")];
        for (work, from) in both {
            let higher = locks::lock(&place("w10"));
            ordered(bringing(work, from));
            let taken = (0..500).any(|_| {
                thread::sleep(Duration::from_millis(20));
                !is_free("w9")
            });
            assert!(
                taken,
                "{work} waits for the higher number with the lower free"
            );
            // its opposite and the cleanups of both wait until it is over
            ordered(bringing(from, work));
            for work in [work, from] {
                ordered(serde_json::json!({"order": "end-work", "work": work, "filed_at": 1}));
            }
            assert!(heard.recv_timeout(Duration::from_millis(200)).is_err());
            drop(higher);
            assert_eq!([next(), next(), next(), next()], [Ok(true); 4]);
        }
        // one that would wait for itself, also by another name of its place, is refused before it waits
        for from in ["w9", "w9/", "./w9"] {
            ordered(bringing("w9", from));
            assert_eq!(next(), Ok(true), "{from}");
        }
        if !sandbox::available() {
            eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
            return;
        }
        // one that is carried out, and stands at the filing of the work that gives, holds both
        for (work, from) in both {
            fs::create_dir_all(place(from)).unwrap();
            let filed = place(from).join("filed");
            fs::write(&filed, "1").unwrap();
            let in_order = hold_readers(filed);
            ordered(bringing(work, from));
            let (mut pipe, content) = in_order();
            for work in [work, from] {
                ordered(serde_json::json!({"order": "end-work", "work": work, "filed_at": 1}));
            }
            assert!(heard.recv_timeout(Duration::from_millis(200)).is_err());
            assert_eq!(["w9", "w10"].map(is_free), [false; 2], "{work} and {from}");
            pipe.write_all(&content).unwrap();
            drop(pipe);
            assert_eq!([next(), next(), next()], [Ok(true); 3]);
        }
        let _ = fs::remove_dir_all(&options.state);
    }

    #[test]
    fn an_order_of_two_works_that_the_engine_gave_up_before_its_turn_makes_nothing_after_the_cleanup()
     {
        let options = options("two-given-up");
        let (engine, connection) = UnixStream::pair().unwrap();
        let order = serde_json::from_value(bringing("w2", "w1")).unwrap();
        let cleanup = locks::lock(&options.state.join("works/w2"));
        let carried_out = thread::scope(|scope| {
            let brought = scope.spawn(|| carry_out(&options, order, connection));
            thread::sleep(Duration::from_millis(200));
            engine.shutdown(Shutdown::Write).unwrap();
            drop(cleanup);
            brought.join().unwrap()
        });
        let given_up = "the engine gave up an order before it began";
        assert_eq!(carried_out.unwrap_err().to_string(), given_up);
        assert!(!options.state.exists());
    }

    #[test]
    fn a_session_the_engine_gave_up_before_its_turn_makes_nothing_after_the_cleanup() {
        let options = options("given-up");
        let (engine, connection) = UnixStream::pair().unwrap();
        let order = Order::RunSession(session_order(serde_json::json!([])));
        // an engine is lost and the next one orders the cleanup, which may be done first where the order of the
        // session is long to read
        let cleanup = locks::lock(&options.state.join("works/w1"));
        let carried_out = thread::scope(|scope| {
            let session = scope.spawn(|| carry_out(&options, order, connection));
            // the session comes to the lock meanwhile, and waits there for its turn
            thread::sleep(Duration::from_millis(200));
            // closed at once, also where a child of another test holds this end for a moment between its fork and its exec
            engine.shutdown(std::net::Shutdown::Write).unwrap();
            drop(cleanup);
            session.join().unwrap()
        });
        assert!(!options.state.join("works/w1").exists());
        carried_out.unwrap();
        // an engine that lives and gave it up learns that no session of it is left
        assert_eq!(report_of(&mut BufReader::new(engine)), not_begun());
    }

    fn report_of(engine: &mut impl BufRead) -> SessionReport {
        contracts::receive_message(&MACHINE, engine).unwrap()
    }

    // the report of a session that was given up before it began
    fn not_begun() -> SessionReport {
        SessionReport::Unfinished {
            reason: contracts::GIVEN_UP.into(),
            known: true,
            cause: None,
            usage: contracts::SessionUsage::default(),
        }
    }

    #[test]
    fn a_session_given_up_while_another_engine_has_its_place_is_reported_and_not_begun() {
        let options = options("no-place");
        let drain = Drain::new(&options.state);
        // what an engine that is gone ordered still ends, and the engine of the socket is this process
        let left = drain.take();
        left.runs("w9", "Build", session::STAND_IN, rustix::process::Pid::INIT);
        let (mut engine, connection) = UnixStream::pair().unwrap();
        let hello = MACHINE.hello("factory-engine", VERSION);
        write_message(&mut engine, &hello).unwrap();
        let order = Order::RunSession(session_order(serde_json::json!([])));
        send_message(&mut engine, order).unwrap();
        let served = thread::scope(|scope| {
            let session = scope.spawn(|| serve(&options, &drain, connection));
            thread::sleep(Duration::from_millis(500));
            let held = !session.is_finished() && drain.view().sessions.unwrap().len() == 2;
            engine.shutdown(Shutdown::Write).unwrap();
            let over = (0..500).any(|_| {
                thread::sleep(Duration::from_millis(20));
                session.is_finished()
            });
            let sessions = drain.view().sessions.unwrap().len();
            // the thread ends also where the session still waits for the place
            drop(left);
            assert!(held, "the session is not held back");
            assert!(over, "the session waits on");
            assert_eq!(sessions, 1);
            session.join().unwrap()
        });
        served.unwrap();
        let mut engine = BufReader::new(engine);
        engine.read_line(&mut String::new()).unwrap();
        assert_eq!(report_of(&mut engine), not_begun());
        assert!(!options.state.join("works/w1").exists());
    }

    #[test]
    fn the_connection_of_an_order_ends_with_it_although_the_watch_of_its_session_holds_it_too() {
        let (mut engine, connection) = UnixStream::pair().unwrap();
        let hello = MACHINE.hello("factory-engine", VERSION);
        write_message(&mut engine, &hello).unwrap();
        // with no program of its harness on this machine the session is refused once its watch has begun
        let mut order = session_order(serde_json::json!([]));
        order.harness = session::CLAUDE_CODE.into();
        send_message(&mut engine, Order::RunSession(order)).unwrap();
        let options = options("order-over");
        serve(&options, &Drain::new(&options.state), connection).unwrap();
        let limit = Some(Duration::from_secs(10));
        engine.set_read_timeout(limit).unwrap();
        let mut told = String::new();
        engine.read_to_string(&mut told).unwrap();
        let refused = "no location of the program of claude-code is named on this machine";
        assert!(told.contains(refused), "{told}");
    }

    #[test]
    fn an_executor_that_takes_no_new_work_cleans_up_and_closes_on_an_engine_that_orders_more() {
        let options = options("refuses-work");
        let drain = Drain::new(&options.state);
        drain.signal();
        // the error that ended the connection, if any, and what the engine was told after the welcome
        let served = |order: Option<serde_json::Value>| {
            let (mut engine, connection) = UnixStream::pair().unwrap();
            let hello = MACHINE.hello("factory-engine", VERSION);
            write_message(&mut engine, &hello).unwrap();
            if let Some(order) = order {
                write_message(&mut engine, &order).unwrap();
            }
            engine.shutdown(Shutdown::Write).unwrap();
            let served = serve(&options, &drain, connection).err();
            let told = io::read_to_string(engine).unwrap();
            let (welcome, told) = told.split_once('\n').unwrap();
            assert!(welcome.contains(r#""refuses_work":"executor-draining""#));
            (served.map(|error| error.to_string()), told.to_string())
        };
        let refused = "it ordered new work after a welcome that refused it".to_string();
        for order in isolated_orders() {
            assert_eq!(served(Some(order)), (Some(refused.clone()), String::new()));
        }
        let cleanup = serde_json::json!({"order": "end-work", "work": "w1", "filed_at": 1});
        let removed = "{\"end\":\"removed\"}\n".to_string();
        assert_eq!(served(Some(cleanup)), (None, removed));
        let look = serde_json::json!({"order": "list-works"});
        let listed = "{\"held\":\"listed\",\"works\":[]}\n".to_string();
        assert_eq!(served(Some(look)), (None, listed));
        // an engine that has only new work orders nothing
        assert_eq!(served(None), (None, String::new()));
        drain.wait();
    }

    #[test]
    fn an_order_that_cannot_be_read_starts_nothing_and_is_refused_in_the_form_of_its_own_report() {
        let options = options("unread-order");
        let answer = |lines: &str| {
            let (engine, connection) = UnixStream::pair().unwrap();
            let limit = Some(Duration::from_secs(10));
            engine.set_read_timeout(limit).unwrap();
            engine.set_write_timeout(limit).unwrap();
            let (sent, told) = thread::scope(|scope| {
                scope.spawn(|| serve(&options, &Drain::new(&options.state), connection).unwrap());
                write_message(&mut &engine, &MACHINE.hello("factory-engine", VERSION)).unwrap();
                // as an engine, which reads once its write has ended or failed, and keeps its writing half open
                let sent = (&engine).write_all(lines.as_bytes());
                let told = BufReader::new(&engine).lines().map_while(Result::ok);
                let told: Vec<_> = told.collect();
                // a test that fails ends too
                let _ = engine.shutdown(Shutdown::Both);
                (sent, told)
            });
            let waited = sent.is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock);
            assert!(!waited, "the engine and the executor wait for each other");
            let [_, report] = &told[..] else {
                panic!("a welcome and a report were expected: {told:?}");
            };
            serde_json::from_str::<serde_json::Value>(report).unwrap()
        };
        for (order, report) in [
            ("prepare-work", "prepare"),
            ("push-branch", "push"),
            ("bring-commits", "bring"),
            ("end-work", "end"),
            ("read-unfinished", "unfinished"),
            ("list-works", "held"),
            ("run-session", "session"),
            ("drain", "session"),
        ] {
            let answer = answer(&format!(
                "{{\"order\":\"{order}\",\"work\":7,\"force\":1}}\n"
            ));
            assert_eq!(answer[report], "refused", "{order}: {answer}");
            let failure = &answer["failure"];
            assert_eq!(failure["code"], "invalid-order");
            let problems = failure["problems"].as_array().unwrap().iter();
            let mut fields: Vec<_> = problems.map(|problem| &problem["field"]).collect();
            // of an unknown kind nothing but the kind can be told
            let told = if order == "drain" {
                &["order"][..]
            } else {
                &["work", "force"]
            };
            fields.retain(|field| told.iter().any(|told| *field == told));
            assert_eq!(fields.len(), told.len(), "{order}: {answer}");
        }

        // a content that is not the one announced: the session is not begun
        let session = serde_json::to_value(session_order(serde_json::json!([]))).unwrap();
        let mut order = session;
        order["folder"] = serde_json::json!([{"path": "steps/plan.md", "bytes": 4}]);
        let refused = answer(&format!("{order}\n{{\"content\":\"cGxh\"}}\n"));
        assert_eq!(refused["session"], "refused");
        assert_eq!(refused["failure"]["problems"][0]["field"], "folder/0");

        // a refusal and a content that are both larger than what the socket holds
        order["folder"] = vec![serde_json::json!({}); 1000].into();
        let content = "A".repeat(4_000_000);
        let refused = answer(&format!("{order}\n{{\"content\":\"{content}\"}}\n"));
        let problems = refused["failure"]["problems"].as_array().unwrap();
        assert_eq!(problems.len(), 2000);
        assert!(!options.state.exists());
    }

    #[test]
    fn an_order_whose_thread_dies_closes_its_connection_and_frees_its_work() {
        let work = options("order-dead").state.join("works/w1");
        let (mut engine, connection) = UnixStream::pair().unwrap();
        let place = work.clone();
        // it dies with what the thread of a session holds
        let order = thread::spawn(move || {
            let _closing = Closing(connection.try_clone().unwrap());
            let _work = locks::lock(&place);
            let _watch = session::EngineWatch::start(&connection).unwrap();
            panic!("the thread of this order dies");
        });
        assert!(order.join().is_err());
        let limit = Some(Duration::from_secs(10));
        engine.set_read_timeout(limit).unwrap();
        assert_eq!(engine.read(&mut [0]).unwrap(), 0);
        drop(locks::lock(&work));
    }

    #[test]
    fn an_end_that_could_not_be_confirmed_counts_also_when_the_engine_cannot_be_told() {
        let refused = |code: &str| {
            Some(Failure {
                code: code.into(),
                description: String::new(),
                retry_safe: false,
                problems: Vec::new(),
            })
        };
        // the engine is gone
        let closed = || Err(io::Error::from(io::ErrorKind::BrokenPipe));
        for written in [|| Ok(()), closed] {
            assert_eq!(
                status_after(written(), refused(UNRESOLVED_EXECUTION)),
                Some(10)
            );
            assert_eq!(status_after(written(), refused("executor-failed")), None);
            assert_eq!(status_after(written(), None), None);
        }
    }

    #[test]
    fn an_end_that_could_not_be_confirmed_counts_also_when_the_log_is_full() {
        // the test above once more, in a process that cannot write its standard error
        let name =
            "tests::an_end_that_could_not_be_confirmed_counts_also_when_the_engine_cannot_be_told";
        let ran = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture", name])
            .stderr(File::options().write(true).open("/dev/full").unwrap())
            .output()
            .unwrap();
        let told = String::from_utf8_lossy(&ran.stdout);
        assert!(told.contains("test result: ok. 1 passed"), "{told}");
    }

    #[test]
    fn an_end_that_could_not_be_confirmed_counts_also_at_every_order_that_runs_a_git() {
        if let Ok(order) = std::env::var("FACTORY_TEST_UNCONFIRMED") {
            // this process takes the orphans of its executions and reaps none, so the init of each stays there
            let take_orphans = || {
                let own = Some(rustix::process::getpid());
                rustix::process::set_child_subreaper(own).unwrap();
            };
            match std::env::var_os("FACTORY_TEST_STOPPED_GIT") {
                None => take_orphans(),
                // only from the Git of the order on that reads this file, a pipe, and waits at it; its bubblewrap is
                // stopped there, so it runs past its limit, and nothing reaps the init that is then ended by force
                Some(file) => {
                    thread::spawn(move || {
                        let _pipe = File::options().write(true).open(file).unwrap();
                        take_orphans();
                        let own = std::process::id().to_string();
                        let mut stop = Command::new("pkill");
                        stop.args(["-STOP", "-x", "-P", &own, "bwrap"]);
                        assert!(stop.status().unwrap().success());
                    });
                }
            }
            let state = std::env::current_dir().unwrap();
            let options = Options {
                state,
                git_limit: Duration::from_secs(2),
                ..options("unconfirmed")
            };
            let (_engine, connection) = UnixStream::pair().unwrap();
            let order = serde_json::from_str(&order).unwrap();
            return carry_out(&options, order, connection).unwrap();
        }
        if !sandbox::available() {
            eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
            return;
        }
        let options = options("unconfirmed");
        directory_of_w1(&options);
        let state = options.state;
        fs::create_dir(state.join("works/w2")).unwrap();
        fs::write(state.join("works/w2/filed"), "1").unwrap();
        let pipe = |file: PathBuf| {
            let mode = Mode::RUSR | Mode::WUSR;
            rustix::fs::mknodat(CWD, &file, FileType::Fifo, mode, 0).unwrap();
            Some(file)
        };
        // each of the orders runs its first Git in one of these, without a network, and never gets past it
        let [mirror, handed_over, to_bring, clone] = [
            "mirrors/github/owner/api.git",
            "works/w1/verification/api.git",
            "works/w2/verification/web.git",
            "works/w1/repositories/web/.git",
        ]
        .map(|place| {
            let place = state.join(place);
            fs::create_dir_all(place.join("objects")).unwrap();
            fs::create_dir(place.join("refs")).unwrap();
            fs::write(place.join("HEAD"), "ref: refs/heads/main\n").unwrap();
            pipe(place.join("config"))
        });
        // the looks for a commit pass over this reference of w1, and the Git that brings the commit reads it
        let [receiving, giving] = ["w1", "w2"].map(|work| {
            let place = state.join("works").join(work).join("verification/lib.git");
            fs::create_dir_all(&place).unwrap();
            shell(&place, "git init --quiet --bare .");
            place
        });
        let commit = "git commit-tree -m base $(git mktree < /dev/null)";
        let commit = shell(&giving, commit).trim().to_string();
        let handed = receiving.join("refs/handed/factory/main");
        fs::create_dir_all(&handed).unwrap();
        let handed = pipe(handed.join("w1"));
        let identity = "[user]\nname = test\nemail = test@localhost\n";
        fs::write(state.join("gitconfig"), identity).unwrap();
        program(&state, "gh", "#!/bin/sh\necho token\n");
        let name =
            "tests::an_end_that_could_not_be_confirmed_counts_also_at_every_order_that_runs_a_git";
        let carried_out = |order: &serde_json::Value, stopped_git: Option<PathBuf>, at: &str| {
            // this test once more, in a process that ends as the executor does
            let ran = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture", name])
                .current_dir(&state)
                .env("FACTORY_TEST_UNCONFIRMED", order.to_string())
                .envs(stopped_git.map(|file| ("FACTORY_TEST_STOPPED_GIT", file)))
                .env("GIT_CONFIG_GLOBAL", state.join("gitconfig"))
                .env("PATH", format!("{}:/usr/bin:/bin", state.display()))
                .output()
                .unwrap();
            let told = String::from_utf8_lossy(&ran.stderr);
            assert_eq!(ran.status.code(), Some(10), "{order}: {told}");
            let unconfirmed = format!("work w1: {at}: unresolved execution: ");
            assert!(told.contains(&unconfirmed), "{order}: {told}");
            // beside a Git that may still run in it
            assert!(!told.contains("is made anew"), "{order}: {told}");
        };
        let [prepare, push, session, bring] = isolated_orders();
        let mut in_clone = session.clone();
        in_clone["repositories"] = serde_json::json!([{"name": "web", "writable": true,
            "address": "github:owner/api", "start": "0".repeat(40), "commit": null}]);
        let mut in_w2 = bring.clone();
        in_w2["repositories"] = serde_json::json!([{"repository": "lib", "commit": commit}]);
        // where nothing is confirmed from the start on, the order is refused for the execution of its gate
        let gate = "this machine runs no isolated execution";
        thread::scope(|scope| {
            for (order, stopped_git, at) in [
                (&prepare, None, gate),
                (&push, None, gate),
                (&session, None, gate),
                (&bring, None, gate),
                (&prepare, mirror, "cannot refresh the mirror of api"),
                (&push, handed_over, "cannot push api"),
                (&bring, to_bring, "cannot look for the commit of web in w2"),
                (&in_w2, handed, "cannot bring the commit of lib"),
                (&in_clone, clone, "repository web"),
            ] {
                let carried_out = &carried_out;
                scope.spawn(move || carried_out(order, stopped_git, at));
            }
        });
        fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn a_machine_that_is_not_ready_refuses_the_orders_of_an_isolated_execution_and_no_other() {
        if !sandbox::available() {
            eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
            return;
        }
        let options = options("old-git");
        // without a commit that was handed over a push ends before it starts anything
        let handed_over = directory_of_w1(&options).join("verification/api.git");
        fs::create_dir_all(&handed_over).unwrap();
        fs::write(handed_over.join("HEAD"), "").unwrap();
        if std::env::var_os("FACTORY_TEST_MACHINE").is_none() {
            // the Git of the operations is the old one, and the PATH holds none
            let git = "#!/bin/sh\n[ \"$*\" = --version ] && echo git version 2.30.0\n";
            program(&options.state, "old-git", git);
            let machine = ["--ro-bind", "old-git", repositories::GIT];
            let test = "tests::a_machine_that_is_not_ready_refuses_the_orders_of_an_isolated_execution_and_no_other";
            let told = on_a_machine(&options.state, &machine, test);
            assert!(told.contains("test result: ok. 1 passed"), "{told}");
            return fs::remove_dir_all(&options.state).unwrap();
        }
        let report = |order| {
            let (engine, connection) = UnixStream::pair().unwrap();
            let order = serde_json::from_value(order).unwrap();
            carry_out(&options, order, connection).unwrap();
            let mut report = String::new();
            BufReader::new(engine).read_line(&mut report).unwrap();
            report
        };
        let refused = r#":"refused","failure":{"code":"executor-failed","description":"this machine runs no isolated execution: git: 2.30.0 is older than the minimum 2.32.0; see factory check""#;
        for order in isolated_orders() {
            let report = report(order);
            assert!(report.contains(refused), "{report}");
        }
        // an order that lacks its harness or its commit names that, and not the machine
        let [mut prepare, mut push, mut session, _] = isolated_orders();
        prepare["harness"] = session::CLAUDE_CODE.into();
        session["harness"] = session::CLAUDE_CODE.into();
        push["repository"] = "web".into();
        let no_program = "\"no location of the program of claude-code is named on this machine";
        let no_commit = "\"nothing was pushed, since the recorded commit ";
        for (order, missing) in [
            (prepare, no_program),
            (session, no_program),
            (push, no_commit),
        ] {
            let report = report(order);
            assert!(report.contains(missing), "{report}");
        }
        let read = serde_json::json!({"order": "read-unfinished", "work": "w1", "filed_at": 1,
            "sessions": [], "path": null});
        let found = "{\"unfinished\":\"found\",\"files\":[]}\n";
        assert_eq!(report(read), found);
        let ended = report(serde_json::json!({"order": "end-work", "work": "w1", "filed_at": 1}));
        assert_eq!(ended, "{\"end\":\"removed\"}\n");
        assert!(!options.state.join("works/w1").exists());
        fs::remove_dir_all(&options.state).unwrap();
    }
}
