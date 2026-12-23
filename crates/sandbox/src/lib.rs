mod bubblewrap;
mod environment;
mod mediator;
mod relay;

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Output, Stdio};

pub use bubblewrap::{
    Isolated, Killer, Ran, available, run, start, start_on_terminal, start_piped,
};
pub use environment::{PROXY, SESSION_HOME, session_environment};
pub use mediator::{HostNetworks, permitted, refused_address};

pub const BUBBLEWRAP: &str = "/usr/bin/bwrap";
pub const ROLES_PROGRAM: &str = "/factory/bin/factory-executor";
pub const MEDIATOR_SOCKET: &str = "/factory/run/mediator.sock";
pub const MEDIATOR_LOG: &str = "mediator.log";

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

pub fn run_role(arguments: &[String]) -> Option<ExitCode> {
    let [_, flag, role, rest @ ..] = arguments else {
        return None;
    };
    if flag != "--role" {
        return None;
    }
    let outcome = match (role.as_str(), rest) {
        ("mediator", [socket, parent, refused @ ..]) => {
            mediator::serve(Path::new(socket), parent, refused.to_vec())
        }
        ("session-entry", [program, arguments @ ..]) => {
            return Some(relay::session_entry(program, arguments));
        }
        ("ssh-proxy", [host, port]) => relay::ssh_proxy(host, port),
        _ => Err(io::Error::other(format!("unknown role {role}"))),
    };
    Some(match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("factory-executor {role}: {error}");
            ExitCode::FAILURE
        }
    })
}

pub fn run_unisolated(
    program: &str,
    arguments: &[&str],
    directory: &Path,
    environment: &[(&str, &str)],
) -> io::Result<Output> {
    let mut command = Command::new(program);
    // the program is Git, which works in the repository at `directory` and never in one that the environment of
    // the executor names: Git sets these for a hook and for `rebase --exec`, and the store's Git leaves the same out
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
        .args(arguments)
        .current_dir(directory)
        .envs(environment.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = {
        let _spawning = bubblewrap::spawning();
        command.spawn()?
    };
    child.wait_with_output()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_typed_error_counts_as_an_unresolved_execution() {
        let typed = io::Error::other(Unresolved { namespace: 7 });
        let text = io::Error::other(Unresolved { namespace: 7 }.to_string());
        assert_eq!(unresolved(&typed), Some(Unresolved { namespace: 7 }));
        assert_eq!(unresolved(&text), None);
    }
}
