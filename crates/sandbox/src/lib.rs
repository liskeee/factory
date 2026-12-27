mod bubblewrap;
mod environment;
mod filter;
mod mediator;
mod relay;
mod tree;

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Output, Stdio};
use std::sync::{Arc, OnceLock, mpsc};
use std::thread;
use std::time::Duration;

use rustix::process::{Pid, Signal};

pub use bubblewrap::{
    Isolated, Killer, Ran, available, run, run_until, start, start_on_terminal, start_piped,
};
pub use environment::{PROXY, SESSION_HOME, session_environment};
pub use mediator::{HostNetworks, permitted, refused_address};
pub use tree::{entries, mend_tree, remove_tree};

pub const BUBBLEWRAP: &str = "/usr/bin/bwrap";
pub const ROLES_PROGRAM: &str = "/factory/bin/factory-executor";
pub const MEDIATOR_SOCKET: &str = "/factory/run/mediator.sock";
pub const MEDIATOR_LOG: &str = "mediator.log";
// the files that the configuration of ssh on this machine includes
const SSH_INCLUDED: &str = "/etc/ssh/ssh_config.d";

#[derive(Clone, Debug)]
pub struct Grant {
    pub host: PathBuf,
    pub inside: PathBuf,
    pub writable: bool,
}

impl Grant {
    pub fn read_only(host: impl Into<PathBuf>, inside: impl Into<PathBuf>) -> Grant {
        Grant {
            host: host.into(),
            inside: inside.into(),
            writable: false,
        }
    }

    pub fn writable(host: impl Into<PathBuf>, inside: impl Into<PathBuf>) -> Grant {
        Grant {
            host: host.into(),
            inside: inside.into(),
            writable: true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Mediation {
    pub roles: PathBuf,
    pub runtime: PathBuf,
    pub refused: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Execution {
    pub program: PathBuf,
    pub arguments: Vec<String>,
    pub directory: PathBuf,
    pub grants: Vec<Grant>,
    // read-only files handed in from the memory of the caller, so no file of the machine holds them
    pub files: Vec<(String, PathBuf)>,
    pub environment: Vec<(String, String)>,
    pub home: Option<PathBuf>,
    pub mediation: Option<Mediation>,
    // directories inside the execution that go ahead of the system ones in PATH
    pub path: Vec<PathBuf>,
    // the Git name and address its commits carry, written into a read-only .gitconfig
    pub identity: Option<(String, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    Signal(i32),
}

impl fmt::Display for Exit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Exit::Code(status) => write!(formatter, "exit status {status}"),
            Exit::Signal(signal) => write!(formatter, "signal {signal}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Mediator,
}

impl fmt::Display for Role {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Role::Mediator => formatter.write_str("network mediator"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unresolved {
    pub namespace: u64,
}

impl fmt::Display for Unresolved {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "unresolved execution: processes of pid namespace {} are still alive",
            self.namespace
        )
    }
}

impl std::error::Error for Unresolved {}

// A role of the execution that was not ready when it was to start, so the execution never started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotReady {
    pub role: Role,
    pub said: String,
}

impl fmt::Display for NotReady {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.said)
    }
}

impl std::error::Error for NotReady {}

pub fn not_ready(error: &io::Error) -> Option<Role> {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<NotReady>())
        .map(|not_ready| not_ready.role)
}

pub fn unresolved(error: &io::Error) -> Option<Unresolved> {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<Unresolved>())
        .copied()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ended {
    pub exit: Exit,
    pub lost: Option<Role>,
}

pub fn run_role(arguments: &[OsString]) -> Option<ExitCode> {
    let words: Vec<String> = arguments
        .iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    let [_, flag, role, rest @ ..] = words.as_slice() else {
        return None;
    };
    if flag != "--role" {
        return None;
    }
    let outcome = match (role.as_str(), rest) {
        ("mediator", [_, parent, refused @ ..]) => {
            // as it was given: the state directory that holds the socket may have a name that is not UTF-8
            mediator::serve(Path::new(&arguments[3]), parent, refused.to_vec())
        }
        ("session-entry", [program, arguments @ ..]) => {
            return Some(relay::session_entry(program, arguments));
        }
        ("ssh-proxy", [host, port]) => relay::ssh_proxy(host, port),
        _ => return None,
    };
    Some(match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            log(&format!("factory-executor {role}: {error}"));
            ExitCode::FAILURE
        }
    })
}

// As `contracts::log`, on which this library does not depend: a line that cannot be written is dropped. `eprintln`
// would panic there, and the mediator would answer no request and a role end with another status.
fn log(line: &str) {
    let _ = writeln!(io::stderr(), "{line}");
}

// Runs a program of the machine to its end, outside the isolation. It starts under the launch guard, so it inherits
// no pipe of an execution that is being launched, one of which carries the token of the hosting.
pub fn run_unisolated(command: &mut Command) -> io::Result<Output> {
    start_unisolated(command)?.wait_with_output()
}

// The same for a program that is ended by force where it runs past the limit.
pub fn run_unisolated_within(command: &mut Command, limit: Duration) -> io::Result<Output> {
    let child = start_unisolated(command)?;
    let program = bubblewrap::pidfd(child.id() as i32)?;
    let (says, heard) = mpsc::channel();
    thread::spawn(move || says.send(child.wait_with_output()));
    heard.recv_timeout(limit).unwrap_or_else(|_| {
        bubblewrap::signal(&program)?;
        let told = format!("no answer within {} s", limit.as_secs());
        Err(io::Error::new(io::ErrorKind::TimedOut, told))
    })
}

// The same for the program, the arguments and the environment of the command, ended by force once it is given up and
// with this program too. It has a process namespace of its own, so whatever it started ends with it: the real mise
// gives each program it starts a process group of its own.
// shortcut: in the user namespace that comes with it nobody becomes root, so an install that calls `sudo` fails; run it
// in a control group of the service manager once an install needs that
pub fn run_unisolated_until(program: &Command, given_up: impl Fn() -> bool) -> io::Result<Output> {
    let mut command = Command::new(BUBBLEWRAP);
    command.args(["--dev-bind", "/", "/", "--proc", "/proc"]);
    command.args(["--unshare-pid", "--die-with-parent"]);
    // the files of root belong to nobody there, and ssh, which a Git may start, ends at one of these that is not root's
    if Path::new(SSH_INCLUDED).is_dir() {
        command.args(["--tmpfs", SSH_INCLUDED]);
    }
    command.arg("--").arg(program.get_program());
    command.args(program.get_args());
    for (name, value) in program.get_envs() {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    let started = Arc::new(OnceLock::new());
    let (says, heard) = mpsc::channel();
    let starts = Arc::clone(&started);
    // the thread that waits for the program starts it too, so none runs that nobody waits for
    thread::Builder::new().spawn(move || {
        let ran = start_unisolated(&mut command).and_then(|child| {
            let _ = starts.set(child.id());
            child.wait_with_output()
        });
        says.send(ran)
    })?;
    loop {
        if let Ok(ran) = heard.recv_timeout(Duration::from_millis(100)) {
            return ran;
        }
        if given_up()
            && let Some(bubblewrap) = started.get()
        {
            // The first process of the namespace, which bubblewrap waits for: it is gone once every other one is. Where
            // bubblewrap has not started it yet, the next look finds it.
            let children = format!("/proc/{bubblewrap}/task/{bubblewrap}/children");
            let children = fs::read_to_string(children).unwrap_or_default();
            let init = children.trim().parse().ok().and_then(Pid::from_raw);
            let _ = init.map(|init| rustix::process::kill_process(init, Signal::KILL));
        }
    }
}

fn start_unisolated(command: &mut Command) -> io::Result<Child> {
    // Git, which mise may start too, works in the repository of its directory and never in one that the environment
    // of the executor names: Git sets these for a hook and for `rebase --exec`, and the store's Git leaves the same out
    for variable in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_COMMON_DIR",
    ] {
        command.env_remove(variable);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let _spawning = bubblewrap::spawning();
    command.spawn()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_in_a_process_namespace_sees_no_file_of_ssh_that_ssh_refuses_there() {
        if !available() || !Path::new(SSH_INCLUDED).is_dir() {
            eprintln!("skipped: {BUBBLEWRAP} or {SSH_INCLUDED} is missing");
            return;
        }
        // ssh takes an included file from root and from the user alone, and root is nobody there
        let own = rustix::process::getuid().to_string();
        let mut find = Command::new("find");
        find.args([SSH_INCLUDED, "!", "-user", &own]);
        let found = run_unisolated_until(&find, || false).unwrap();
        assert!(found.status.success(), "{found:?}");
        assert_eq!(String::from_utf8_lossy(&found.stdout), "");
    }

    #[test]
    fn a_program_of_the_machine_starts_under_the_launch_guard_and_runs_without_it() {
        let root = std::env::temp_dir().join(format!("launch-guard-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        // it ends once the test lets it go, and by itself where the test failed before that
        let script =
            "touch runs; for i in $(seq 500); do [ -e go ] && exit; sleep 0.02; done; exit 1";
        let mut program = Command::new("/bin/sh");
        program.args(["-c", script]).current_dir(&root);

        let launching = bubblewrap::spawning();
        let program = thread::spawn(move || run_unisolated(&mut program).unwrap());
        thread::sleep(Duration::from_millis(100));
        assert!(
            !root.join("runs").exists(),
            "started beside a launch, whose pipes it may inherit"
        );
        drop(launching);
        while !root.join("runs").exists() && !program.is_finished() {
            thread::sleep(Duration::from_millis(10));
        }
        let (says, heard) = mpsc::channel();
        thread::spawn(move || {
            let _launching = bubblewrap::spawning();
            says.send(())
        });
        let launched = heard.recv_timeout(Duration::from_secs(5)).is_ok();
        fs::write(root.join("go"), "").unwrap();
        assert!(program.join().unwrap().status.success());
        assert!(launched, "a program that ran held every launch up");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_program_of_the_machine_that_runs_past_its_time_limit_is_ended_by_force() {
        let run = |script: &str, limit| {
            run_unisolated_within(Command::new("/bin/sh").args(["-c", script]), limit)
        };
        let ended = run("echo out; echo error >&2; exit 3", Duration::from_secs(60)).unwrap();
        assert_eq!(ended.status.code(), Some(3));
        assert_eq!(
            (ended.stdout, ended.stderr),
            (b"out\n".into(), b"error\n".into())
        );

        let pid = std::env::temp_dir().join(format!("time-limit-{}", std::process::id()));
        let endless = format!("echo $$ > {}; exec sleep 600", pid.display());
        let error = run(&endless, Duration::from_secs(1)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        let program = Path::new("/proc").join(fs::read_to_string(&pid).unwrap().trim());
        let gone = (0..500).any(|_| {
            thread::sleep(Duration::from_millis(10));
            !program.exists()
        });
        assert!(gone, "{} runs on", program.display());
        fs::remove_file(&pid).unwrap();
    }

    #[test]
    fn only_the_typed_error_counts_as_an_unresolved_execution() {
        let typed = io::Error::other(Unresolved { namespace: 7 });
        let text = io::Error::other(Unresolved { namespace: 7 }.to_string());
        assert_eq!(unresolved(&typed), Some(Unresolved { namespace: 7 }));
        assert_eq!(unresolved(&text), None);
    }
}
