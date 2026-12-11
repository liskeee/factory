use std::env;
use std::fmt;
use std::fs::{self, DirBuilder};
use std::io::{self, BufRead, Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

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

pub fn hosting_credential_path(host: &str) -> Result<PathBuf, String> {
    let data = match env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()) {
        Some(data) => PathBuf::from(data),
        None => PathBuf::from(env::var_os("HOME").ok_or("HOME is not set")?).join(".local/share"),
    };
    Ok(data
        .join(instance_directory())
        .join("credentials/hosting")
        .join(host))
}

pub fn read_hosting_credential(path: &Path) -> Result<String, String> {
    let shown = path.display();
    let private = |path: &Path| {
        fs::symlink_metadata(path)
            .map(|metadata| metadata.permissions().mode() & 0o077 == 0)
            .unwrap_or(false)
    };
    let directory = path.parent().unwrap_or(Path::new("/"));
    if !path.exists() {
        return Err(format!("this machine has no hosting credential at {shown}"));
    }
    if !private(path) || !private(directory) {
        return Err(format!(
            "the hosting credential at {shown} or its directory is open to other users"
        ));
    }
    let mut text = String::new();
    fs::File::open(path)
        .and_then(|file| file.take(4096).read_to_string(&mut text))
        .map_err(|error| format!("cannot read the hosting credential at {shown}: {error}"))?;
    let token = text.trim();
    let plain = token
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    if token.is_empty() || !plain {
        return Err(format!(
            "the hosting credential at {shown} is not one token of letters, digits and underscores"
        ));
    }
    Ok(token.to_string())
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
}
