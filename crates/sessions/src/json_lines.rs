use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::ChildStdin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use sandbox::{Execution, Exit, Isolated};
use serde_json::Value;

use crate::claude_code::drain;
use crate::harness::{Observation, OverLimit, cut, ended, exceeded};

const OUTPUT: &str = "the harness output";
const LINE: &str = "a line of the harness output";
const ERRORS: &str = "the harness error output";
const UNREADABLE: &str = "the harness output could not be read";
const CLOSED: &str = "the harness closed its output and kept running";
const FULL: &str = "the harness takes no more input";
const GONE: &str = "the session takes no more messages";
const STOPPING: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug)]
pub(crate) struct Caps {
    pub line: u64,
    pub output: u64,
    pub errors: u64,
    pub queued: usize,
    pub writes: usize,
    pub per_poll: usize,
}

pub(crate) const CAPS: Caps = Caps {
    line: 4_000_000,
    output: 400_000_000,
    errors: 50_000_000,
    queued: 4,
    writes: 64,
    per_poll: 1024,
};

enum Line {
    Read(Vec<u8>),
    Over(OverLimit),
    Unreadable,
}

#[derive(Clone)]
enum Broken {
    Over(OverLimit),
    Said(&'static str),
}

impl Broken {
    fn error(&self) -> io::Error {
        match self {
            Broken::Over(over) => io::Error::other(over.clone()),
            Broken::Said(reason) => io::Error::other(*reason),
        }
    }
}

fn read_lines(output: impl Read, lines: SyncSender<Line>, caps: Caps) {
    let mut reader = BufReader::new(output);
    let mut total = 0u64;
    loop {
        let mut line = Vec::new();
        let read = match reader
            .by_ref()
            .take(caps.line + 1)
            .read_until(b'\n', &mut line)
        {
            Ok(0) => return,
            Err(_) => {
                let _ = lines.send(Line::Unreadable);
                return;
            }
            Ok(read) => read as u64,
        };
        total += read;
        let over = if total > caps.output {
            Some(OverLimit {
                file: OUTPUT.into(),
                limit: caps.output,
            })
        } else if read > caps.line && line.last() != Some(&b'\n') {
            Some(OverLimit {
                file: LINE.into(),
                limit: caps.line,
            })
        } else {
            None
        };
        let sent = match over {
            Some(over) => {
                let _ = lines.send(Line::Over(over));
                return;
            }
            None => lines.send(Line::Read(line)),
        };
        if sent.is_err() {
            return;
        }
    }
}

fn write_lines(mut stdin: ChildStdin, lines: Receiver<Vec<u8>>) {
    for line in lines {
        if stdin.write_all(&line).and_then(|()| stdin.flush()).is_err() {
            return;
        }
    }
}

pub(crate) struct JsonLines {
    pub isolated: Isolated,
    writer: Option<SyncSender<Vec<u8>>>,
    lines: Receiver<Line>,
    errors_over: Arc<AtomicBool>,
    // the thread that writes the log gives its path out only as it ends, so that no one reads it without its last words
    log: Option<JoinHandle<PathBuf>>,
    failure: Option<Broken>,
    closed_since: Option<Instant>,
    heard: Instant,
    caps: Caps,
}

impl JsonLines {
    // `log` keeps the error output of the harness, written anew for every session
    pub fn start(execution: &Execution, log: PathBuf, caps: Caps) -> io::Result<JsonLines> {
        let file = File::create(&log)?;
        let mut isolated = sandbox::start_piped(execution)?;
        let (stdin, stdout, stderr) = match (
            isolated.take_stdin(),
            isolated.take_stdout(),
            isolated.take_stderr(),
        ) {
            (Some(stdin), Some(stdout), Some(stderr)) => (stdin, stdout, stderr),
            _ => return Err(io::Error::other("the harness has no standard streams")),
        };
        let (sender, lines) = mpsc::sync_channel(caps.queued);
        thread::spawn(move || read_lines(stdout, sender, caps));
        let (writer, written) = mpsc::sync_channel(caps.writes);
        thread::spawn(move || write_lines(stdin, written));
        let errors_over = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&errors_over);
        let log = thread::spawn(move || {
            drain(stderr, file, caps.errors, flag);
            log
        });
        Ok(JsonLines {
            isolated,
            writer: Some(writer),
            lines,
            errors_over,
            log: Some(log),
            failure: None,
            closed_since: None,
            heard: Instant::now(),
            caps,
        })
    }

    pub fn send(&mut self, message: &Value) -> io::Result<()> {
        let writer = self.writer.as_ref().ok_or_else(|| io::Error::other(GONE))?;
        let mut line = message.to_string().into_bytes();
        line.push(b'\n');
        match writer.try_send(line) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                Err(io::Error::other(FULL))
            }
        }
    }

    // What an error of the handshake comes to. A harness that was killed from outside or lost a role before it answered
    // its start has not refused it: `observe` tells that end, as it does in a session that has begun. The sign of a cut
    // wins over a kill, as it does there, and not over a lost role: a login may fail for the lost network alone. Nor has
    // one refused it that somebody asked to end.
    pub fn failed_start(&mut self, error: io::Error) -> io::Result<()> {
        if error.kind() == io::ErrorKind::Interrupted {
            return Ok(());
        }
        match self.isolated.try_wait()?.map(ended) {
            Some(Observation::RoleLost(_)) => Ok(()),
            Some(Observation::Exited(Exit::Signal(_))) if cut(&error).is_none() => Ok(()),
            _ => Err(error),
        }
    }

    // ends the wait for an answer of the start, for `failed_start`, where somebody asked for the end of the session
    pub fn still_starts(&self) -> io::Result<()> {
        match self.isolated.stop_asked() {
            true => Err(io::ErrorKind::Interrupted.into()),
            false => Ok(()),
        }
    }

    pub fn close_input(&mut self) {
        drop(self.writer.take());
    }

    pub fn log_file(&mut self) -> Option<PathBuf> {
        self.log.take()?.join().ok()
    }

    pub fn fail(&mut self, over: OverLimit) -> io::Error {
        let broken = Broken::Over(over);
        let error = broken.error();
        self.failure = Some(broken);
        error
    }

    pub fn check(&self) -> io::Result<()> {
        if let Some(failure) = &self.failure {
            return Err(failure.error());
        }
        if self.errors_over.load(Ordering::SeqCst) {
            return Err(exceeded(ERRORS, self.caps.errors));
        }
        Ok(())
    }

    pub fn per_poll(&self) -> usize {
        self.caps.per_poll
    }

    // how long the harness has written no line: the silence of part 2
    pub fn quiet(&self) -> Duration {
        self.heard.elapsed()
    }

    fn take(&mut self, line: Line) -> io::Result<Value> {
        self.heard = Instant::now();
        let broken = match line {
            Line::Read(line) => return Ok(serde_json::from_slice(&line).unwrap_or(Value::Null)),
            Line::Over(over) => Broken::Over(over),
            Line::Unreadable => Broken::Said(UNREADABLE),
        };
        let error = broken.error();
        self.failure = Some(broken);
        Err(error)
    }

    pub fn next(&mut self, wait: Duration) -> io::Result<Option<Value>> {
        // a reader that failed has no line to wait for: the wait is slept, so that a stop that polls on does not spin
        if let Err(failed) = self.check() {
            thread::sleep(wait);
            return Err(failed);
        }
        match self.lines.recv_timeout(wait) {
            Ok(line) => self.take(line).map(Some),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                let since = *self.closed_since.get_or_insert_with(Instant::now);
                if since.elapsed() > STOPPING && self.isolated.try_wait()?.is_none() {
                    self.failure = Some(Broken::Said(CLOSED));
                    return Err(io::Error::other(CLOSED));
                }
                thread::sleep(wait);
                Ok(None)
            }
        }
    }

    pub fn available(&mut self) -> io::Result<Option<Value>> {
        self.check()?;
        match self.lines.try_recv() {
            Ok(line) => self.take(line).map(Some),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => Ok(None),
        }
    }

    pub fn until(&mut self, deadline: Instant) -> io::Result<Option<Value>> {
        self.check()?;
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            return Ok(None);
        };
        match self.lines.recv_timeout(left) {
            Ok(line) => self.take(line).map(Some),
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => Ok(None),
        }
    }
}

impl Drop for JsonLines {
    fn drop(&mut self) {
        let _ = self.isolated.kill();
        let _ = self.isolated.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: Caps = Caps {
        line: 16,
        output: 40,
        errors: 64,
        queued: 16,
        writes: 2,
        per_poll: 4,
    };

    fn read_all(output: impl Read, caps: Caps) -> Vec<Result<Vec<u8>, OverLimit>> {
        let (sender, receiver) = mpsc::sync_channel(caps.queued);
        read_lines(output, sender, caps);
        receiver
            .into_iter()
            .map(|line| match line {
                Line::Read(line) => Ok(line),
                Line::Over(over) => Err(over),
                Line::Unreadable => Err(OverLimit {
                    file: UNREADABLE.into(),
                    limit: 0,
                }),
            })
            .collect()
    }

    #[test]
    fn lines_are_read_one_by_one() {
        let read = read_all(&b"{\"a\":1}\nnot json\n{\"b\":2}"[..], SMALL);
        let lines: Vec<Vec<u8>> = read.into_iter().map(Result::unwrap).collect();
        assert_eq!(
            lines,
            vec![
                b"{\"a\":1}\n".to_vec(),
                b"not json\n".to_vec(),
                b"{\"b\":2}".to_vec()
            ]
        );
    }

    struct Failing(bool);

    impl Read for Failing {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.0 {
                return Err(io::Error::other("gone"));
            }
            self.0 = true;
            buffer[..8].copy_from_slice(b"{\"a\":1}\n");
            Ok(8)
        }
    }

    #[test]
    fn a_read_error_reaches_the_session_after_the_lines_before_it() {
        let read = read_all(Failing(false), SMALL);
        assert_eq!(read[0].as_deref().unwrap(), b"{\"a\":1}\n");
        assert_eq!(read[1].clone().unwrap_err().file, UNREADABLE);
    }

    #[test]
    fn a_line_over_its_cap_ends_the_session() {
        let read = read_all(&b"{\"a\":1}\n{\"long\":\"0123456789\"}\n"[..], SMALL);
        let over = read.last().unwrap().clone().unwrap_err();
        assert_eq!((over.file.as_str(), over.limit), (LINE, SMALL.line));
        assert_eq!(read.len(), 2);
    }

    #[test]
    fn output_over_its_cap_ends_the_session() {
        let read = read_all(&b"{\"a\":12345}\n".repeat(5)[..], SMALL);
        let over = read.last().unwrap().clone().unwrap_err();
        assert_eq!((over.file.as_str(), over.limit), (OUTPUT, SMALL.output));
        assert_eq!(read.iter().filter(|message| message.is_ok()).count(), 3);
    }
}
