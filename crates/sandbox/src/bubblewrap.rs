use std::ffi::OsString;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustix::fs::OFlags;
use rustix::io::FdFlags;
use rustix::pipe::PipeFlags;
use rustix::process::{Pid, PidfdFlags, Signal, WaitId, WaitIdOptions};
use rustix::pty::OpenptFlags;
use rustix::termios::Winsize;

use crate::environment::{self, SESSION_HOME};
use crate::{
    BUBBLEWRAP, Ended, Execution, Exit, MEDIATOR_LOG, MEDIATOR_SOCKET, Mediation, NotReady,
    ROLES_PROGRAM, Role, Unresolved, filter, unresolved,
};

const SYSTEM_READ_ONLY: [&str; 4] = [
    "/etc/ld.so.cache",
    "/etc/ssl",
    "/etc/ca-certificates",
    "/etc/alternatives",
];
const SYSTEM_LINKS: [(&str, &str); 4] = [
    ("usr/bin", "/bin"),
    ("usr/sbin", "/sbin"),
    ("usr/lib", "/lib"),
    ("usr/lib64", "/lib64"),
];
const READY_ATTEMPTS: u32 = 250;
const CONFIRM_ATTEMPTS: u32 = 250;
const REAP_ATTEMPTS: u32 = 50;
const POLL: Duration = Duration::from_millis(20);
// the time that bubblewrap has to report a session it started
const REPORT: Duration = Duration::from_secs(60);
// the most that each output of an execution may hold where it is read whole, as for the error output of a harness
const OUTPUT_LIMIT: usize = 50_000_000;

static SPAWNING: Mutex<()> = Mutex::new(());

pub(crate) fn spawning() -> MutexGuard<'static, ()> {
    SPAWNING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn available() -> bool {
    Path::new(BUBBLEWRAP).is_file()
}

// ends the execution from any thread; an execution that already ended is left as it is
#[derive(Clone)]
pub struct Killer {
    // the init of the namespace and bubblewrap
    processes: Arc<[OwnedFd; 2]>,
    asked: Arc<AtomicBool>,
}

impl Killer {
    // Asks the one that supervises the execution to end it, which learns of it by `Isolated::stop_asked`.
    pub fn ask(&self) {
        self.asked.store(true, Ordering::SeqCst);
    }

    // Every process of the namespace ends with its init, and bubblewrap outside ends by itself once it reaped the init.
    // Where a process cannot go away it would wait for good, so it is ended too after a second, and the confirmation of
    // the end tells.
    pub fn kill(&self) -> io::Result<()> {
        let [init, bubblewrap] = &*self.processes;
        signal(init)?;
        let ended = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        for _ in 0..REAP_ATTEMPTS {
            let bubblewrap = WaitId::PidFd(bubblewrap.as_fd());
            if !matches!(rustix::process::waitid(bubblewrap, ended), Ok(None)) {
                return Ok(());
            }
            thread::sleep(POLL);
        }
        signal(bubblewrap)
    }
}

pub struct Ran {
    pub ended: Ended,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

pub struct Isolated {
    child: Child,
    // its pidfd of the init also keeps the kernel from giving the number of the namespace to another execution
    killer: Killer,
    namespace: u64,
    watcher: Option<Watcher>,
    // an end that could not be confirmed is known too, so nobody waits for it a second time
    ended: Option<Result<Ended, Unresolved>>,
}

pub fn start(execution: &Execution) -> io::Result<Isolated> {
    launch(execution, REPORT, |command| {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
    })
}

pub fn start_piped(execution: &Execution) -> io::Result<Isolated> {
    launch(execution, REPORT, |command| {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
    })
}

pub fn start_on_terminal(
    execution: &Execution,
    rows: u16,
    columns: u16,
) -> io::Result<(Isolated, fs::File)> {
    let flags = OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC;
    let terminal = rustix::pty::openpt(flags)?;
    rustix::pty::grantpt(&terminal)?;
    rustix::pty::unlockpt(&terminal)?;
    let name = rustix::pty::ptsname(&terminal, Vec::new())?;
    let name = name
        .to_str()
        .map_err(|_| io::Error::other("the terminal has no readable name"))?;
    let session_end = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags((OFlags::NOCTTY | OFlags::CLOEXEC).bits() as i32)
        .open(name)?;
    rustix::termios::tcsetwinsize(
        &terminal,
        Winsize {
            ws_row: rows,
            ws_col: columns,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )?;
    let (input, output, errors) = (
        session_end.try_clone()?,
        session_end.try_clone()?,
        session_end,
    );
    let isolated = launch(execution, REPORT, |command| {
        command.stdin(input).stdout(output).stderr(errors);
    })?;
    Ok((isolated, fs::File::from(terminal)))
}

// Runs an execution to its end. One that runs past the limit is ended by force, and so is one that writes more than an
// output may hold: an error of the kind `TimedOut` and one of the kind `Other`, unless that end cannot be confirmed.
pub fn run(execution: &Execution, limit: Duration) -> io::Result<Ran> {
    run_until(execution, limit, || false)
}

// The same for an execution that is ended by force, with an error of the kind `Other`, also once it is given up.
pub fn run_until(
    execution: &Execution,
    limit: Duration,
    given_up: impl Fn() -> bool,
) -> io::Result<Ran> {
    let mut isolated = launch(execution, limit, |command| {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
    })?;
    let stdout = isolated
        .take_stdout()
        .ok_or_else(|| io::Error::other("the execution has no output"))?;
    let stderr = isolated
        .take_stderr()
        .ok_or_else(|| io::Error::other("the execution has no error output"))?;
    let killer = isolated.killer();
    let errors = thread::spawn(move || read_output(stderr, &killer));
    let (says, heard) = mpsc::channel();
    let killer = isolated.killer();
    thread::spawn(move || {
        let output = read_output(stdout, &killer);
        says.send((output, errors.join()))
    });
    // this thread launched the execution, which dies with it, so it is the one that waits; both outputs end with
    // bubblewrap and not before
    let begun = Instant::now();
    let (stdout, stderr) = loop {
        let over = match heard.recv_timeout(POLL) {
            Ok(outputs) => break outputs,
            Err(RecvTimeoutError::Timeout) => begun.elapsed() > limit,
            Err(RecvTimeoutError::Disconnected) => true,
        };
        if !over && !given_up() {
            continue;
        }
        isolated.kill()?;
        isolated.wait()?;
        let program = execution.program.display();
        return Err(match over {
            true => io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "{program} ran for {} s and was ended by force",
                    limit.as_secs()
                ),
            ),
            false => io::Error::other(format!("{program} was given up and ended by force")),
        });
    };
    let stderr = stderr.map_err(|_| io::Error::other("the error output reader failed"))??;
    let ended = isolated.wait()?;
    let ran = Ran {
        ended,
        stdout: stdout?,
        stderr,
    };
    if ran.stdout.len().max(ran.stderr.len()) > OUTPUT_LIMIT {
        return Err(io::Error::other(format!(
            "{} wrote an output over the limit of {OUTPUT_LIMIT} bytes and was ended by force",
            execution.program.display()
        )));
    }
    Ok(ran)
}

// Reads an output to its end, or to the first byte over the limit, where it ends the execution and so the other output
// too: what a session left in its clone may write with no end, and the memory it fills is that of every session.
fn read_output(output: impl Read, killer: &Killer) -> io::Result<Vec<u8>> {
    let mut content = Vec::new();
    let read = output
        .take(OUTPUT_LIMIT as u64 + 1)
        .read_to_end(&mut content)?;
    if read > OUTPUT_LIMIT {
        killer.kill()?;
    }
    Ok(content)
}

impl Isolated {
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }

    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }

    pub fn mediator_id(&self) -> Option<u32> {
        self.watcher.as_ref().map(|watcher| watcher.id)
    }

    pub fn namespace(&self) -> u64 {
        self.namespace
    }

    pub fn kill(&self) -> io::Result<()> {
        self.killer.kill()
    }

    pub fn killer(&self) -> Killer {
        self.killer.clone()
    }

    // whether another thread asked for the end of the execution
    pub fn stop_asked(&self) -> bool {
        self.killer.asked.load(Ordering::SeqCst)
    }

    pub fn try_wait(&mut self) -> io::Result<Option<Ended>> {
        if self.ended.is_some() || self.child.try_wait()?.is_some() {
            return self.wait().map(Some);
        }
        Ok(None)
    }

    pub fn wait(&mut self) -> io::Result<Ended> {
        if let Some(ended) = self.ended {
            return ended.map_err(io::Error::other);
        }
        let status = self.child.wait()?;
        let confirmed = confirm_ended(self.namespace);
        let lost = self.watcher.as_mut().is_some_and(Watcher::stop);
        if let Err(error) = confirmed {
            self.ended = unresolved(&error).map(Err);
            return Err(error);
        }
        let ended = Ended {
            exit: exit_of(status),
            lost: lost.then_some(Role::Mediator),
        };
        self.ended = Some(Ok(ended));
        Ok(ended)
    }
}

impl Drop for Isolated {
    fn drop(&mut self) {
        if self.ended.is_none() {
            let _ = self.kill();
            let _ = self.wait();
        }
    }
}

fn launch(
    execution: &Execution,
    limit: Duration,
    stdio: impl FnOnce(&mut Command),
) -> io::Result<Isolated> {
    let mediator = execution
        .mediation
        .as_ref()
        .map(MediatorProcess::start)
        .transpose()?;
    let (info, block) = pipe()?;
    let (unblock, block_end) = (block.1, block.0);
    let mut child = {
        let _spawning = spawning();
        close_on_exec()?;
        let mut inherited = Vec::new();
        let arguments = arguments(execution, &info.1, &block_end, &mut inherited)?;
        let mut command = Command::new(BUBBLEWRAP);
        command.args(arguments).env_clear();
        stdio(&mut command);
        let spawned = command.spawn();
        drop(inherited);
        drop(block_end);
        drop(info.1);
        spawned?
    };
    let (says, heard) = mpsc::channel();
    thread::spawn(move || says.send(read_info(info.0)));
    let reported = heard.recv_timeout(limit).unwrap_or_else(|_| {
        let told = format!("bubblewrap started nothing within {} s", limit.as_secs());
        Err(io::Error::other(told))
    });
    let started = reported.and_then(|reported| {
        let Some((pid, namespace)) = reported else {
            return Err(io::Error::other("bubblewrap did not start the execution"));
        };
        let killer = Killer {
            processes: Arc::new([pidfd(pid)?, pidfd(child.id() as i32)?]),
            asked: Arc::default(),
        };
        let watcher = mediator
            .map(|mediator| mediator.watch(killer.clone()))
            .transpose()?;
        fs::File::from(unblock).write_all(b"1")?;
        Ok((killer, namespace, watcher))
    });
    match started {
        Ok((killer, namespace, watcher)) => Ok(Isolated {
            child,
            killer,
            namespace,
            watcher,
            ended: None,
        }),
        Err(error) => {
            let _ = child.kill();
            let status = child.wait()?;
            // what bubblewrap wrote names the cause; only what is there is read, since a process of the execution that
            // has not ended yet may hold the pipe open
            let mut told = Vec::new();
            if let Some(mut stderr) = child.stderr.take()
                && rustix::io::ioctl_fionbio(&stderr, true).is_ok()
            {
                let _ = stderr.read_to_end(&mut told);
            }
            let told = format!("{error} ({status}): {}", String::from_utf8_lossy(&told));
            Err(io::Error::other(told.trim_end_matches([':', ' ', '\n'])))
        }
    }
}

fn pipe() -> io::Result<((OwnedFd, OwnedFd), (OwnedFd, OwnedFd))> {
    let info = rustix::pipe::pipe_with(PipeFlags::CLOEXEC)?;
    let block = rustix::pipe::pipe_with(PipeFlags::CLOEXEC)?;
    Ok((info, block))
}

// Marks every descriptor of the process but the first three, so that no program inherits it. The factory opens its own
// ones so, but it may have been started with others, by `flock` or by a shell that left one open. Bubblewrap would hand
// them on, and from one of a directory a program walks the whole machine.
fn close_on_exec() -> io::Result<()> {
    // SAFETY: the call touches no memory, and it closes nothing before a program is started
    match unsafe { libc::close_range(3, u32::MAX, libc::CLOSE_RANGE_CLOEXEC as i32) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

fn inherited(fd: &OwnedFd) -> io::Result<String> {
    rustix::io::fcntl_setfd(fd, FdFlags::empty())?;
    Ok(fd.as_raw_fd().to_string())
}

fn data(content: impl AsRef<[u8]>, inherited_fds: &mut Vec<OwnedFd>) -> io::Result<String> {
    let (reader, writer) = rustix::pipe::pipe_with(PipeFlags::CLOEXEC)?;
    fs::File::from(writer).write_all(content.as_ref())?;
    let number = inherited(&reader)?;
    inherited_fds.push(reader);
    Ok(number)
}

fn arguments(
    execution: &Execution,
    info: &OwnedFd,
    block: &OwnedFd,
    inherited_fds: &mut Vec<OwnedFd>,
) -> io::Result<Vec<OsString>> {
    let mut arguments: Vec<OsString> = Vec::new();
    let mut push = |items: &[&str]| arguments.extend(items.iter().map(OsString::from));
    push(&[
        "--unshare-all",
        "--die-with-parent",
        "--new-session",
        "--cap-drop",
        "ALL",
        "--clearenv",
    ]);
    push(&[
        "--info-fd",
        &inherited(info)?,
        "--block-fd",
        &inherited(block)?,
        "--seccomp",
        &data(filter::system_calls(), inherited_fds)?,
    ]);
    push(&["--ro-bind", "/usr", "/usr"]);
    for (target, link) in SYSTEM_LINKS {
        push(&["--symlink", target, link]);
    }
    for path in SYSTEM_READ_ONLY {
        push(&["--ro-bind-try", path, path]);
    }
    for (content, target) in [
        (environment::passwd(), "/etc/passwd"),
        (environment::group(), "/etc/group"),
        (environment::hosts().to_string(), "/etc/hosts"),
    ] {
        push(&["--ro-bind-data", &data(&content, inherited_fds)?, target]);
    }
    push(&["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]);
    let mut binds: Vec<(&str, PathBuf, PathBuf)> = Vec::new();
    match &execution.home {
        Some(home) => binds.push(("--bind", home.clone(), SESSION_HOME.into())),
        None => push(&["--tmpfs", SESSION_HOME]),
    }
    if let Some(mediation) = &execution.mediation {
        binds.push(("--ro-bind", mediation.roles.clone(), ROLES_PROGRAM.into()));
        binds.push((
            "--ro-bind",
            socket(&mediation.runtime),
            MEDIATOR_SOCKET.into(),
        ));
    }
    for grant in &execution.grants {
        if grant.host.symlink_metadata().is_err() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("the granted path {} does not exist", grant.host.display()),
            ));
        }
        let kind = if grant.writable {
            "--bind"
        } else {
            "--ro-bind"
        };
        binds.push((kind, grant.host.clone(), grant.inside.clone()));
    }
    for (kind, host, inside) in binds {
        arguments.extend([kind.into(), host.into_os_string(), inside.into_os_string()]);
    }
    for (content, inside) in &execution.files {
        arguments.extend([
            "--ro-bind-data".into(),
            data(content, inherited_fds)?.into(),
            inside.clone().into_os_string(),
        ]);
    }
    let mut push = |items: &[&str]| arguments.extend(items.iter().map(OsString::from));
    if execution.mediation.is_some() {
        let ssh = environment::ssh_configuration(ROLES_PROGRAM);
        let target = format!("{SESSION_HOME}/.ssh/config");
        push(&["--ro-bind-data", &data(&ssh, inherited_fds)?, &target]);
    }
    if let Some(identity) = &execution.identity {
        let target = format!("{SESSION_HOME}/.gitconfig");
        let content = environment::gitconfig(identity);
        push(&["--ro-bind-data", &data(&content, inherited_fds)?, &target]);
    }
    push(&["--remount-ro", "/"]);
    let fixed = environment::session_environment(&execution.path, execution.identity.as_ref());
    for (key, _) in &execution.environment {
        if fixed.iter().any(|(fixed_key, _)| fixed_key == key)
            || environment::IDENTITY_KEYS.contains(&key.as_str())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{key} belongs to the fixed session set"),
            ));
        }
    }
    let added = execution
        .environment
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()));
    let fixed = fixed.iter().map(|(key, value)| (*key, value.as_str()));
    for (key, value) in fixed.chain(added) {
        push(&["--setenv", key, value]);
    }
    let directory = if execution.directory.as_os_str().is_empty() {
        Path::new("/")
    } else {
        &execution.directory
    };
    arguments.extend(["--chdir".into(), directory.as_os_str().to_os_string()]);
    arguments.push("--".into());
    // An executor that ends during a launch leaves an idle child of bubblewrap for good, or an execution without a
    // mediator that runs on to its own end, with no network and no login: only this entry sees the end of the executor.
    // The unit of the installed one ends both with its control group (`KillMode=mixed`).
    // shortcut: an executor that was started by hand leaves them, have the entry of every execution wait for a living
    // executor once one is seen to do harm.
    if execution.mediation.is_some() {
        arguments.extend([ROLES_PROGRAM, "--role", "session-entry"].map(OsString::from));
    }
    arguments.push(execution.program.clone().into_os_string());
    arguments.extend(execution.arguments.iter().map(OsString::from));
    Ok(arguments)
}

fn socket(runtime: &Path) -> PathBuf {
    runtime.join("mediator.sock")
}

fn read_info(reader: OwnedFd) -> io::Result<Option<(i32, u64)>> {
    let mut reader = fs::File::from(reader);
    let mut content = Vec::new();
    let mut chunk = [0u8; 512];
    while !content.contains(&b'}') {
        let count = reader.read(&mut chunk)?;
        if count == 0 {
            return Ok(None);
        }
        content.extend_from_slice(&chunk[..count]);
    }
    let text = String::from_utf8_lossy(&content);
    let pid = number(&text, "child-pid")
        .and_then(|pid| i32::try_from(pid).ok())
        .ok_or_else(|| io::Error::other(format!("bubblewrap reported no child: {text}")))?;
    let namespace = number(&text, "pid-namespace")
        .ok_or_else(|| io::Error::other(format!("bubblewrap reported no pid namespace: {text}")))?;
    Ok(Some((pid, namespace)))
}

fn number(text: &str, key: &str) -> Option<u64> {
    let quoted = format!("\"{key}\"");
    let after = &text[text.find(&quoted)? + quoted.len()..];
    let after = after.trim_start().strip_prefix(':')?.trim_start();
    let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

pub(crate) fn pidfd(pid: i32) -> io::Result<OwnedFd> {
    let pid = Pid::from_raw(pid).ok_or_else(|| io::Error::other("bubblewrap reported pid 0"))?;
    Ok(rustix::process::pidfd_open(pid, PidfdFlags::empty())?)
}

pub(crate) fn signal(pidfd: &OwnedFd) -> io::Result<()> {
    match rustix::process::pidfd_send_signal(pidfd, Signal::KILL) {
        Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn confirm_ended(namespace: u64) -> io::Result<()> {
    let link = PathBuf::from(format!("pid:[{namespace}]"));
    for _ in 0..CONFIRM_ATTEMPTS {
        if !namespace_has_processes(&link)? {
            return Ok(());
        }
        thread::sleep(POLL);
    }
    Err(io::Error::other(Unresolved { namespace }))
}

pub(crate) fn namespace_has_processes(link: &Path) -> io::Result<bool> {
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        let is_process = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.bytes().all(|byte| byte.is_ascii_digit()));
        if is_process && fs::read_link(entry.path().join("ns/pid")).is_ok_and(|ns| ns == link) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn exit_of(status: ExitStatus) -> Exit {
    match (status.code(), status.signal()) {
        (Some(code), _) if (129..=192).contains(&code) => Exit::Signal(code - 128),
        (Some(code), _) => Exit::Code(code),
        (None, Some(signal)) => Exit::Signal(signal),
        (None, None) => Exit::Signal(0),
    }
}

fn not_ready(said: String) -> io::Error {
    io::Error::other(NotReady {
        role: Role::Mediator,
        said,
    })
}

struct MediatorProcess {
    child: Option<Child>,
    pidfd: OwnedFd,
}

impl MediatorProcess {
    fn start(mediation: &Mediation) -> io::Result<MediatorProcess> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&mediation.runtime)?;
        let socket = socket(&mediation.runtime);
        match fs::remove_file(&socket) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(mediation.runtime.join(MEDIATOR_LOG))?;
        let child = {
            let _spawning = spawning();
            Command::new(&mediation.roles)
                .args(["--role", "mediator"])
                .arg(&socket)
                .arg(std::process::id().to_string())
                .args(&mediation.refused)
                .env_clear()
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(log)
                .spawn()?
        };
        let pidfd = pidfd(child.id() as i32)?;
        let mut process = MediatorProcess {
            child: Some(child),
            pidfd,
        };
        for _ in 0..READY_ATTEMPTS {
            if UnixStream::connect(&socket).is_ok() {
                return Ok(process);
            }
            if let Some(child) = process.child.as_mut()
                && let Some(status) = child.try_wait()?
            {
                return Err(not_ready(format!(
                    "the network mediator ended before it was ready: {status}"
                )));
            }
            thread::sleep(POLL);
        }
        Err(not_ready(
            "the network mediator did not become ready".into(),
        ))
    }

    fn watch(mut self, killer: Killer) -> io::Result<Watcher> {
        let pidfd = self.pidfd.try_clone()?;
        let Some(mut child) = self.child.take() else {
            return Err(io::Error::other("the network mediator has no process"));
        };
        let id = child.id();
        let ending = Arc::new(AtomicBool::new(false));
        let ended_by_executor = Arc::clone(&ending);
        let thread = thread::spawn(move || {
            let _ = child.wait();
            if ended_by_executor.load(Ordering::SeqCst) {
                return false;
            }
            let _ = killer.kill();
            true
        });
        Ok(Watcher {
            pidfd,
            id,
            ending,
            thread: Some(thread),
        })
    }
}

impl Drop for MediatorProcess {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct Watcher {
    pidfd: OwnedFd,
    id: u32,
    ending: Arc<AtomicBool>,
    thread: Option<JoinHandle<bool>>,
}

impl Watcher {
    fn stop(&mut self) -> bool {
        self.ending.store(true, Ordering::SeqCst);
        let _ = signal(&self.pidfd);
        self.thread
            .take()
            .map(|thread| thread.join().unwrap_or(true))
            .unwrap_or(false)
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kill_of_the_program_and_a_kill_of_the_sandbox_itself_both_read_as_the_signal() {
        // a raw status holds a signal in its low bits and an exit status in the byte above them
        let exit = |raw| exit_of(ExitStatus::from_raw(raw));
        assert_eq!(
            exit(137 << 8),
            Exit::Signal(9),
            "the entry of the session passes the kill of its program on as 128 + 9"
        );
        assert_eq!(exit(9), Exit::Signal(9), "the sandbox itself was killed");
        assert_eq!(exit(4 << 8), Exit::Code(4));
    }
}
