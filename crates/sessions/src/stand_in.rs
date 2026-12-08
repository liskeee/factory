use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{ChildStdin, ChildStdout};
use std::time::Instant;

use sandbox::{Execution, Grant, Isolated};

use crate::harness::{Capability, HarnessSession, Observation, Usage, ended};

const TURN_ENDED: &str = "turn-ended";
const HARNESS: &str = "/factory/harness/stand-in";
const SCENES: &str = "/factory/scenes";

pub const STAND_IN_CAPABILITIES: &[Capability] = &[Capability::Remark];

pub struct StandInHarness {
    pub program: PathBuf,
    pub scenes: Option<PathBuf>,
}

pub struct StandInSession {
    isolated: Isolated,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    started: Instant,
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
        Ok(StandInSession {
            isolated,
            stdin,
            stdout: BufReader::new(stdout),
            started: Instant::now(),
        })
    }
}

impl HarnessSession for StandInSession {
    fn observe(&mut self) -> io::Result<Observation> {
        let mut line = String::new();
        loop {
            line.clear();
            if self.stdout.read_line(&mut line)? == 0 {
                return Ok(ended(self.isolated.wait()?));
            }
            if line.trim_end() == TURN_ENDED {
                return Ok(Observation::TurnEnded);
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
        Ok(ended(self.isolated.wait()?))
    }

    fn killer(&self) -> sandbox::Killer {
        self.isolated.killer()
    }

    fn usage(&mut self) -> Usage {
        Usage {
            seconds: self.started.elapsed().as_secs(),
            ..Usage::default()
        }
    }
}
