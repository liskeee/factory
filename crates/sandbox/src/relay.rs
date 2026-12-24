use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, ExitCode};
use std::thread;
use std::time::Duration;

use rustix::process::{Pid, Signal};

use crate::MEDIATOR_SOCKET;
use crate::environment::RELAY_ADDRESS;
use crate::mediator::read_header;

pub(crate) trait Duplex: Read + Write + Send + Sized + 'static {
    fn duplicate(&self) -> io::Result<Self>;
    fn close_write(&self);
}

impl Duplex for TcpStream {
    fn duplicate(&self) -> io::Result<Self> {
        self.try_clone()
    }

    fn close_write(&self) {
        let _ = self.shutdown(Shutdown::Write);
    }
}

impl Duplex for UnixStream {
    fn duplicate(&self) -> io::Result<Self> {
        self.try_clone()
    }

    fn close_write(&self) {
        let _ = self.shutdown(Shutdown::Write);
    }
}

pub(crate) fn bridge(mut left: impl Duplex, mut right: impl Duplex) {
    let (Ok(mut left_reader), Ok(mut right_writer)) = (left.duplicate(), right.duplicate()) else {
        return;
    };
    let forward = thread::spawn(move || {
        let _ = io::copy(&mut left_reader, &mut right_writer);
        right_writer.close_write();
    });
    let _ = io::copy(&mut right, &mut left);
    left.close_write();
    let _ = forward.join();
}

pub fn session_entry(program: &str, arguments: &[String]) -> ExitCode {
    let listener = match TcpListener::bind(RELAY_ADDRESS) {
        Ok(listener) => listener,
        Err(error) => {
            crate::log(&format!(
                "factory-executor session-entry: cannot listen on {RELAY_ADDRESS}: {error}"
            ));
            return ExitCode::from(125);
        }
    };
    thread::spawn(move || {
        for client in listener.incoming().flatten() {
            // `thread::spawn` would panic where the system refuses a thread, and end the only way out of the session
            let _ = thread::Builder::new().spawn(move || {
                if let Ok(mediator) = UnixStream::connect(MEDIATOR_SOCKET) {
                    bridge(client, mediator);
                }
            });
        }
    });
    // Bubblewrap binds the sandbox to the executor only some milliseconds after its start, and an executor that ended
    // before that leaves it running. The mediator is bound from its first moment, so in the first seconds its end
    // tells. The pause before the kill is for an executor that lives: it ends the session itself, and reports the
    // mediator as lost.
    thread::spawn(|| {
        for _ in 0..50 {
            let mediator = UnixStream::connect(MEDIATOR_SOCKET);
            thread::sleep(Duration::from_millis(100));
            if mediator.is_err_and(|error| error.kind() == io::ErrorKind::ConnectionRefused) {
                // kill(-1): every process of the namespace but its init, which ends after them; the program may start
                // after it, and the next one ends it
                let _ = rustix::process::kill_process_group(Pid::INIT, Signal::KILL);
            }
        }
    });
    match Command::new(program).args(arguments).status() {
        Ok(status) => {
            let code = match (status.code(), status.signal()) {
                (Some(code), _) => code,
                (None, Some(signal)) => 128 + signal,
                (None, None) => 128,
            };
            ExitCode::from(u8::try_from(code & 0xff).unwrap_or(u8::MAX))
        }
        Err(error) => {
            crate::log(&format!(
                "factory-executor session-entry: cannot start {program}: {error}"
            ));
            ExitCode::from(127)
        }
    }
}

pub fn ssh_proxy(host: &str, port: &str) -> io::Result<()> {
    let target = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let mut mediator = UnixStream::connect(MEDIATOR_SOCKET)?;
    write!(
        mediator,
        "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n"
    )?;
    let header = read_header(&mut mediator)?
        .ok_or_else(|| io::Error::other("the mediator closed the connection"))?;
    let status = header.lines().next().unwrap_or_default();
    if status.split(' ').nth(1) != Some("200") {
        return Err(io::Error::other(format!(
            "the mediator refused {target}: {status}"
        )));
    }
    let mut writer = mediator.try_clone()?;
    let forward = thread::spawn(move || {
        let _ = io::copy(&mut io::stdin().lock(), &mut writer);
        let _ = writer.shutdown(Shutdown::Write);
    });
    let mut stdout = io::stdout().lock();
    let mut chunk = [0u8; 16384];
    loop {
        let count = mediator.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        stdout.write_all(&chunk[..count])?;
        stdout.flush()?;
    }
    drop(forward);
    Ok(())
}
