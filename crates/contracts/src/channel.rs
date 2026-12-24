use std::env;
use std::fmt;
use std::fs::{self, DirBuilder};
use std::io::{self, BufRead, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde::Serialize;
use serde::de::DeserializeOwned;

pub const MESSAGE_LIMIT: u64 = 1 << 30;

#[derive(Debug)]
pub enum ChannelError {
    Io(io::Error),
    Closed,
    TooLarge,
    Invalid(serde_json::Error),
}

impl fmt::Display for ChannelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChannelError::Io(error) => write!(f, "{error}"),
            ChannelError::Closed => write!(f, "the peer closed the channel"),
            ChannelError::TooLarge => write!(f, "a message is larger than {MESSAGE_LIMIT} bytes"),
            ChannelError::Invalid(error) => write!(f, "invalid message: {error}"),
        }
    }
}

pub fn channel_path() -> Result<PathBuf, String> {
    Ok(runtime_directory()?.join("engine.sock"))
}

pub fn executor_channel_path() -> Result<PathBuf, String> {
    Ok(runtime_directory()?.join("executor.sock"))
}

pub fn executor_control_channel_path() -> Result<PathBuf, String> {
    Ok(runtime_directory()?.join("executor-control.sock"))
}

// The token of the hosting login that `gh` keeps on this machine, asked at every use and kept nowhere. The executor
// starts `gh` itself, under its launch guard, and gives the answer to `login_token`.
pub fn hosting_token(host: &str) -> Result<String, String> {
    login_token(
        Command::new("gh")
            .args(["auth", "token", "--hostname", host])
            .stdin(Stdio::null())
            .output(),
    )
}

// The token in the answer of `gh auth token`.
pub fn login_token(output: io::Result<Output>) -> Result<String, String> {
    let cause = match output {
        Err(error) if error.kind() == io::ErrorKind::TimedOut => format!("`gh` gave {error}"),
        Err(error) => format!("`gh` cannot be started: {error}"),
        Ok(output) if !output.status.success() => format!(
            "`gh auth token` said: {}",
            crate::escaped(String::from_utf8_lossy(&output.stderr).trim())
        ),
        Ok(output) => {
            let token = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let plain = token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
            if !token.is_empty() && plain {
                return Ok(token);
            }
            "`gh auth token` gave no token of letters, digits and underscores".into()
        }
    };
    Err(format!(
        "the hosting login of `gh` on this machine does not work: {cause}"
    ))
}

fn instance_directory() -> String {
    match env::var("FACTORY_INSTANCE") {
        Ok(instance) if !instance.is_empty() => format!("factory-{instance}"),
        _ => "factory".to_string(),
    }
}

fn runtime_directory() -> Result<PathBuf, String> {
    let runtime = env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .ok_or("XDG_RUNTIME_DIR is not set, so the private local channel has no place")?;
    Ok(PathBuf::from(runtime).join(instance_directory()))
}

pub fn bind_private(channel: &Path) -> io::Result<UnixListener> {
    let directory = channel
        .parent()
        .ok_or_else(|| io::Error::other("the channel has no directory"))?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)?;
    if channel.exists() {
        fs::remove_file(channel)?;
    }
    UnixListener::bind(channel)
}

pub fn verify_peer(stream: &UnixStream) -> io::Result<()> {
    let peer = rustix::net::sockopt::socket_peercred(stream)?;
    refuse_another_user(peer.uid.as_raw(), rustix::process::getuid().as_raw())
}

fn refuse_another_user(peer: u32, own: u32) -> io::Result<()> {
    if peer == own {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("the peer on the local channel runs as user {peer}, not as user {own}"),
        ))
    }
}

// Writes a line of the log of a program, which is its standard error. A line that cannot be written, as on a full disk
// or a closed terminal, is dropped: `eprintln` would panic there and end the thread, and with it the step, the order or
// the client it serves.
pub fn log(line: &str) {
    let _ = writeln!(io::stderr(), "{line}");
}

pub fn write_message(writer: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    writer.write_all(&line)?;
    writer.flush()
}

pub fn read_message<T: DeserializeOwned>(reader: &mut impl BufRead) -> Result<T, ChannelError> {
    let mut line = Vec::new();
    let read = reader
        .take(MESSAGE_LIMIT + 1)
        .read_until(b'\n', &mut line)
        .map_err(ChannelError::Io)?;
    if read == 0 {
        return Err(ChannelError::Closed);
    }
    if read as u64 > MESSAGE_LIMIT {
        return Err(ChannelError::TooLarge);
    }
    serde_json::from_slice(&line).map_err(ChannelError::Invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_peer_of_the_same_user_passes() {
        let (one, other) = UnixStream::pair().unwrap();
        verify_peer(&one).unwrap();
        verify_peer(&other).unwrap();
    }

    #[test]
    fn a_peer_of_another_user_is_refused() {
        let refused = refuse_another_user(0, 1000).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn only_a_plain_token_of_gh_is_taken_and_every_failure_names_the_login() {
        use std::os::unix::process::ExitStatusExt;
        let answered = |code: i32, stdout: &str, stderr: &str| {
            login_token(Ok(Output {
                status: std::process::ExitStatus::from_raw(code << 8),
                stdout: stdout.into(),
                stderr: stderr.into(),
            }))
        };
        assert_eq!(answered(0, "gho_abc123\n", "").unwrap(), "gho_abc123");
        let failures = [
            login_token(Err(io::Error::from(io::ErrorKind::NotFound))),
            answered(1, "", "no oauth token found for github.com\n"),
            answered(0, "gho_a\nb", ""),
            answered(0, "", ""),
        ];
        for failure in failures {
            let said = failure.unwrap_err();
            assert!(
                said.starts_with("the hosting login of `gh` on this machine does not work: "),
                "{said}"
            );
        }
        assert!(
            answered(1, "", "no oauth token found for github.com")
                .unwrap_err()
                .contains("no oauth token found")
        );
        // one that ran to its time limit did start
        let ran = io::Error::new(io::ErrorKind::TimedOut, "no answer within 60 s");
        let said = login_token(Err(ran)).unwrap_err();
        assert!(
            said.ends_with(": `gh` gave no answer within 60 s"),
            "{said}"
        );
    }
}
