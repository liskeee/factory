// The user services of this machine, which `systemctl` alone reaches.

use std::io;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

use crate::channel::output_within;
use crate::{Failure, escaped};

// how long `systemctl` has for its answer, longer than a service manager needs that has much to do
const LIMIT: Duration = Duration::from_secs(30);
// how long a program has for its first answer once somebody wants its service started
const READY: Duration = Duration::from_secs(60);
// how often its channel is tried meanwhile, and how often the service manager is asked
const TRY: Duration = Duration::from_millis(20);
const ASK: Duration = Duration::from_secs(1);

// Calls the `systemctl` of the `PATH` for the services of the user, and gives its own words where it fails.
pub fn systemctl(arguments: &[&str]) -> Result<(), String> {
    succeeded(arguments, called(arguments)?).map(|_| ())
}

// What the call wrote, or its own words where it failed.
fn succeeded(arguments: &[&str], output: Output) -> Result<Vec<u8>, String> {
    if output.status.success() {
        return Ok(output.stdout);
    }
    Err(format!(
        "{} ended with {} and said: {}",
        call(arguments),
        output.status,
        escaped(String::from_utf8_lossy(&output.stderr).trim())
    ))
}

fn call(arguments: &[&str]) -> String {
    format!("`systemctl --user {}`", arguments.join(" "))
}

// The same for a call whose status is its answer.
fn called(arguments: &[&str]) -> Result<Output, String> {
    let mut systemctl = Command::new("systemctl");
    output_within(LIMIT, systemctl.arg("--user").args(arguments)).map_err(|error| {
        match error.kind() {
            io::ErrorKind::TimedOut => format!("{} gave {error}", call(arguments)),
            _ => not_started(&error),
        }
    })
}

fn not_started(error: &io::Error) -> String {
    format!("`systemctl` cannot be started: {error}")
}

pub fn not_installed(component: &str) -> Failure {
    Failure {
        code: "not-installed".into(),
        description: format!(
            "the {component} is not installed: `factory install --from <directory>` installs the factory from a local build"
        ),
        retry_safe: false,
        problems: Vec::new(),
    }
}

// The service of the `engine` or of the `executor` of an instance.
#[derive(Clone)]
pub struct Service {
    program: &'static str,
    // the file that an installation writes, whose name is that of the unit
    file: PathBuf,
}

impl Service {
    pub fn new(program: &'static str, file: PathBuf) -> Service {
        Service { program, file }
    }

    pub fn is_installed(&self) -> bool {
        self.file.exists()
    }

    // lets the owner start one that failed, or that was started too often
    pub fn reset(&self) -> Result<(), Failure> {
        // one that did not fail may not be loaded, and there is nothing to reset, which has a status of its own
        self.called(&["reset-failed", &self.unit()]).map(|_| ())
    }

    // Starts the service of a program that does not run, and gives what `open` opens once the program answers there. One
    // that fails ends the wait at once, and so does what `given_up` gives.
    // A program may end before it answers, so a start is sent `again` after that time, and none while the service manager
    // counts the program as running. `last` is when this program last sent one. Of several threads one alone starts the
    // service at a time. One that systemd holds as failed ended badly too often, or so that the owner alone starts it
    // again. It gets no start, or with `failed_too` the first alone.
    pub fn start<T>(
        &self,
        last: &Mutex<Option<Instant>>,
        again: Duration,
        failed_too: bool,
        mut open: impl FnMut() -> Result<T, Failure>,
        given_up: impl Fn() -> Option<Failure>,
    ) -> Result<T, Failure> {
        let unit = self.unit();
        let begun = Instant::now();
        let mut turn = None;
        let mut asked: Option<Instant> = None;
        loop {
            let absent = match open() {
                Err(failure) if failure.code == self.code() => failure.description,
                opened => return opened,
            };
            if let Some(why) = given_up() {
                return Err(why);
            }
            if begun.elapsed() > READY {
                let (program, seconds) = (self.program, READY.as_secs());
                return Err(self.unreachable(format!(
                    "the {program} did not become ready within {seconds} s ({absent}): `journalctl --user -u {unit}` tells what its service does, and `factory {program} start` waits for it again"
                )));
            }
            if turn.is_none() {
                turn = match last.try_lock() {
                    Ok(last) => Some(last),
                    Err(TryLockError::Poisoned(last)) => Some(last.into_inner()),
                    Err(TryLockError::WouldBlock) => None,
                };
            }
            if let Some(last) = &mut turn
                && asked.is_none_or(|asked| asked.elapsed() >= ASK)
            {
                asked = Some(Instant::now());
                let state = self.called(&["is-failed", &unit])?.stdout;
                let state = state.trim_ascii();
                if state == b"failed" && !(failed_too && last.is_none()) {
                    let program = self.program;
                    return Err(self.unreachable(format!(
                        "the service {unit} has failed: `journalctl --user -u {unit}` tells why, and `factory {program} start` starts it again"
                    )));
                }
                // In these states the program runs, or systemd ends it, or starts it itself, 1 second after a crash. A
                // start that comes once the program has ended counts in the limit of the unit beside that of systemd.
                let busy = [&b"active"[..], b"activating", b"deactivating"].contains(&state);
                if !busy && last.is_none_or(|last| last.elapsed() >= again) {
                    systemctl(&["start", "--no-block", &unit]).map_err(|said| self.dead(&said))?;
                    **last = Some(Instant::now());
                }
            }
            thread::sleep(TRY);
        }
    }

    // Whether the service manager started this process as the program of the service.
    pub fn runs_as(&self, process: i32) -> Result<bool, String> {
        let arguments = ["show", "--property", "MainPID", "--value", &self.unit()];
        let shown = succeeded(&arguments, called(&arguments)?)?;
        // 0 where no process of the service runs
        Ok(shown.trim_ascii() == process.to_string().as_bytes())
    }

    // Has the service manager end the service with the end signal, which every version of its program takes as an
    // ordinary stop, and start it no more where it was about to.
    pub fn stop(&self) -> Result<(), String> {
        systemctl(&["stop", "--no-block", &self.unit()])
    }

    // The same, and gives true once the service has ended, however long its program waits for its sessions. Gives false
    // once the wait is `given_up`, and the stop goes on.
    pub fn stop_and_wait(&self, given_up: impl Fn() -> bool) -> Result<bool, String> {
        let arguments = ["stop", &self.unit()];
        let mut systemctl = Command::new("systemctl");
        systemctl.arg("--user").args(arguments);
        systemctl.stdin(Stdio::null()).stdout(Stdio::null());
        // in a group of its own, since Ctrl-C ends the waiting here and is no failure of the call
        let started = systemctl.stderr(Stdio::piped()).process_group(0).spawn();
        let mut waits = started.map_err(|error| not_started(&error))?;
        let lost = |error: io::Error| format!("{} was lost: {error}", call(&arguments));
        while waits.try_wait().map_err(lost)?.is_none() {
            if given_up() {
                let _ = waits.kill();
                let _ = waits.wait();
                return Ok(false);
            }
            thread::sleep(TRY);
        }
        succeeded(&arguments, waits.wait_with_output().map_err(lost)?).map(|_| true)
    }

    fn unit(&self) -> String {
        let name = self.file.file_name().unwrap_or_default();
        name.to_string_lossy().into_owned()
    }

    fn called(&self, arguments: &[&str]) -> Result<Output, Failure> {
        called(arguments).map_err(|said| self.dead(&said))
    }

    fn dead(&self, said: &str) -> Failure {
        let program = self.program;
        self.unreachable(format!(
            "the {program} does not run and cannot be started: {said}"
        ))
    }

    fn code(&self) -> String {
        format!("{}-unreachable", self.program)
    }

    fn unreachable(&self, description: String) -> Failure {
        Failure {
            code: self.code(),
            description,
            retry_safe: true,
            problems: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_started_program_that_refuses_the_greeting_ends_the_wait_at_once() {
        let service = Service::new("engine", "/nonexistent/factory-engine.service".into());
        let failure = |code: &str| Failure {
            code: code.into(),
            description: "another version".into(),
            retry_safe: false,
            problems: Vec::new(),
        };
        // the wait is given up before any call of `systemctl`, which would be that of the person who runs the test
        let given_up = || Some(failure("given-up"));
        for (met, told) in [
            ("protocol-incompatible", "protocol-incompatible"),
            ("engine-unreachable", "given-up"),
        ] {
            let open = || Err::<(), _>(failure(met));
            let refused = service.start(&Mutex::default(), Duration::ZERO, true, open, given_up);
            assert_eq!(refused.unwrap_err().code, told);
        }
    }
}
