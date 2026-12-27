use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::ChildStdin;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use sandbox::{Execution, Grant, Isolated};

use crate::harness::{Capability, HarnessSession, Observation, Usage, ended, limited, no_login};

const TURN_ENDED: &str = "turn-ended";
// a line `tokens <n>` gives the running total of the session; with none its usage is unknown
const TOKENS: &str = "tokens ";
// a line `limited <n>` says that the limit is spent, with its reset in seconds since the Unix epoch; `limited` alone
// names none
const LIMITED: &str = "limited";
// a line `no-login <sentence>` says that the login does not work, with what the harness says of it
const NO_LOGIN: &str = "no-login ";
const HARNESS: &str = "/factory/harness/stand-in";
const SCENES: &str = "/factory/scenes";
const STOPPING: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(20);

pub const STAND_IN_CAPABILITIES: &[Capability] = &[Capability::Remark];

pub struct StandInHarness {
    pub program: PathBuf,
    pub scenes: Option<PathBuf>,
    pub silence: Duration,
}

pub struct StandInSession {
    isolated: Isolated,
    stdin: Option<ChildStdin>,
    lines: Receiver<io::Result<String>>,
    started: Instant,
    silence: Duration,
    tokens: Option<u64>,
}

impl StandInSession {
    pub fn start(
        harness: &StandInHarness,
        first_message: &str,
        mut execution: Execution,
    ) -> io::Result<StandInSession> {
        execution
            .grants
            .push(Grant::read_only(&harness.program, HARNESS));
        if let Some(scenes) = &harness.scenes {
            execution.grants.push(Grant::writable(scenes, SCENES));
            execution
                .environment
                .push(("STAND_IN_SCENES".into(), SCENES.into()));
        }
        execution.program = HARNESS.into();
        execution.arguments = vec![first_message.to_string()];
        let mut isolated = sandbox::start(&execution)?;
        let stdin = isolated.take_stdin();
        let stdout = isolated
            .take_stdout()
            .ok_or_else(|| io::Error::other("the stand-in harness has no output"))?;
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if sender.send(line).is_err() {
                    return;
                }
            }
        });
        Ok(StandInSession {
            isolated,
            stdin,
            lines,
            started: Instant::now(),
            silence: harness.silence,
            tokens: None,
        })
    }
}

impl HarnessSession for StandInSession {
    fn observe(&mut self) -> io::Result<Observation> {
        let mut heard = Instant::now();
        loop {
            let line = self.lines.recv_timeout(POLL);
            if line.is_ok() {
                heard = Instant::now();
            }
            match line {
                Ok(Ok(line)) if line.trim_end() == TURN_ENDED => {
                    return Ok(Observation::TurnEnded);
                }
                Ok(Ok(line)) => {
                    let line = line.trim_end();
                    if let Some(tokens) = line.strip_prefix(TOKENS) {
                        self.tokens = tokens.parse().ok();
                    }
                    if let Some(said) = line.strip_prefix(NO_LOGIN) {
                        return Err(no_login("the stand-in harness", Some(said)));
                    }
                    if let Some(reset) = line.strip_prefix(LIMITED) {
                        let reason = "the stand-in harness has reached its usage limit";
                        return Err(limited(reason.into(), reset.trim_start().parse().ok()));
                    }
                }
                Ok(Err(error)) => return Err(error),
                Err(RecvTimeoutError::Timeout) if heard.elapsed() > self.silence => {
                    return Ok(Observation::Silent);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => match self.isolated.try_wait()? {
                    Some(end) => return Ok(ended(end)),
                    // it closed its output and still runs
                    None => thread::sleep(POLL),
                },
            }
            if self.isolated.stop_asked() {
                return Ok(Observation::StopAsked);
            }
        }
    }

    fn remark(&mut self, text: &str) -> io::Result<()> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| io::Error::other("the session takes no more remarks"))?;
        writeln!(stdin, "{}", text.replace('\n', " "))?;
        stdin.flush()
    }

    fn stop(&mut self) -> io::Result<Observation> {
        drop(self.stdin.take());
        let deadline = Instant::now() + STOPPING;
        while Instant::now() < deadline {
            if let Some(end) = self.isolated.try_wait()? {
                return Ok(ended(end));
            }
            thread::sleep(POLL);
        }
        self.isolated.kill()?;
        Ok(ended(self.isolated.wait()?))
    }

    fn killer(&self) -> sandbox::Killer {
        self.isolated.killer()
    }

    fn usage(&mut self) -> Usage {
        Usage {
            seconds: self.started.elapsed().as_secs(),
            tokens: self.tokens,
            ..Usage::default()
        }
    }
}
