use std::fmt;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use sandbox::{Ended, Exit, Role};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capability {
    ModelChoice,
    LiveQuestion,
    Remark,
    TokenUsage,
    LimitState,
    EndReason,
    SkillDiscovery,
}

impl Capability {
    // the word by which a step of a flow requires it
    pub fn id(self) -> &'static str {
        match self {
            Capability::ModelChoice => "model-choice",
            Capability::LiveQuestion => "live-question",
            Capability::Remark => "remark",
            Capability::TokenUsage => "token-usage",
            Capability::LimitState => "limit-state",
            Capability::EndReason => "end-reason",
            Capability::SkillDiscovery => "skill-discovery",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveQuestion {
    pub question: String,
    pub recommendation: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Observation {
    // The turn goes on and nothing else came for the time of `PROGRESS`, so the running total may have changed.
    // A harness that tells no total within a turn gives none of these.
    Working,
    TurnEnded,
    // one call of the question tool: every question of it
    Question(Vec<LiveQuestion>),
    // a call of the question tool the adapter cannot read, as the owner is told it
    Unreadable(String),
    Exited(Exit),
    RoleLost(Role),
    // the harness sent no event at all for the silence limit
    Silent,
    // the harness refused the login the session began with, and the machine holds another by now
    LoginReplaced,
    // somebody asked the `Killer` of the session for its end
    StopAsked,
}

// The silence limit of part 2: fixed, set by no flow; a harness struct carries it only so a test can shorten it.
pub const SILENCE: Duration = Duration::from_secs(30 * 60);
// The least time of part 12 between two messages of the running total.
pub const PROGRESS: Duration = Duration::from_secs(10);
// The limit of part 12 for one answer of the start of a Codex or ACP harness, carried in the same way.
pub const HANDSHAKE: Duration = Duration::from_secs(60);
// How long an ACP harness writes no line, once its last subagent has ended, before it is prompted; carried in the same way.
pub const REST: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limit {
    pub window: String,
    pub used_percent: u32,
    pub resets_at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub tokens: Option<u64>,
    pub context_at_start: Option<u64>,
    pub model: Option<String>,
    // the version the harness gave of itself, where the adapter read one
    pub harness_version: Option<String>,
    pub seconds: u64,
    pub limits: Vec<Limit>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverLimit {
    pub file: String,
    pub limit: u64,
}

impl fmt::Display for OverLimit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "the session wrote {} over the limit of {} bytes",
            self.file, self.limit
        )
    }
}

impl std::error::Error for OverLimit {}

pub fn over_limit(error: &io::Error) -> Option<&OverLimit> {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<OverLimit>())
}

// Why a harness cut its session, where the work waits for the harness and the step uses no fresh start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    // its limit is spent; `resets_at` in seconds since the Unix epoch, where the harness gave it
    Limit { resets_at: Option<u64> },
    // it has no working login on this machine
    Login,
}

// The sign of a harness that it cut its session. The reason is the whole sentence the owner reads. A part of it may be
// the harness's own words, so it is shown only escaped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cut {
    pub reason: String,
    pub cause: Cause,
}

impl fmt::Display for Cut {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.reason)
    }
}

impl std::error::Error for Cut {}

pub fn cut(error: &io::Error) -> Option<&Cut> {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<Cut>())
}

// A version as a harness prints it: short, and nothing a log or a view must escape.
pub fn plain_version(version: &str) -> bool {
    !version.is_empty() && version.len() <= 64 && version.chars().all(|c| c.is_ascii_graphic())
}

pub(crate) fn exceeded(file: &str, limit: u64) -> io::Error {
    io::Error::other(OverLimit {
        file: file.to_string(),
        limit,
    })
}

pub(crate) fn limited(reason: String, resets_at: Option<u64>) -> io::Error {
    io::Error::other(Cut {
        reason,
        cause: Cause::Limit { resets_at },
    })
}

// With what the harness said of its login, where it said anything. The reason is that of the hold too, so it names the
// machine and what the owner is to do.
pub(crate) fn no_login(title: &str, said: Option<&str>) -> io::Error {
    let said = said.map_or(String::new(), |said| {
        format!("{}; ", said.trim_end_matches('.'))
    });
    io::Error::other(Cut {
        reason: format!(
            "{title} has no working login on this machine: {said}log in with {title} itself"
        ),
        cause: Cause::Login,
    })
}

pub trait HarnessSession {
    fn observe(&mut self) -> io::Result<Observation>;
    fn remark(&mut self, text: &str) -> io::Result<()>;
    fn stop(&mut self) -> io::Result<Observation>;
    fn usage(&mut self) -> Usage;
    fn killer(&self) -> sandbox::Killer;
    // The log of the harness that a reason may quote: the file of its error output, where the adapter keeps one. The
    // terminal output of Claude Code is no such log, since it never leaves the executor. Ask for it once, after the
    // harness has ended: it waits until the file holds the last of that output.
    fn log_file(&mut self) -> Option<PathBuf> {
        None
    }
    // what the harness said of the last turn that ended, where it ended in an error and the adapter reads that
    fn turn_error(&self) -> Option<&str> {
        None
    }
}

pub(crate) fn ended(ended: Ended) -> Observation {
    match ended.lost {
        Some(role) => Observation::RoleLost(role),
        None => Observation::Exited(ended.exit),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_end_by_a_signal_keeps_the_number_of_the_signal() {
        let end = |exit, lost| ended(Ended { exit, lost });
        assert_eq!(
            end(Exit::Signal(9), None),
            Observation::Exited(Exit::Signal(9))
        );
        assert_eq!(end(Exit::Code(9), None), Observation::Exited(Exit::Code(9)));
        assert_eq!(
            end(Exit::Signal(9), Some(Role::Mediator)),
            Observation::RoleLost(Role::Mediator),
            "a session the executor killed for a lost role was not killed from outside"
        );
    }

    #[test]
    fn a_login_that_does_not_work_is_told_with_the_machine_and_what_the_owner_is_to_do() {
        for (said, reason) in [
            (
                None,
                "Fake has no working login on this machine: log in with Fake itself",
            ),
            (
                Some("It expired. Sign in again."),
                "Fake has no working login on this machine: It expired. Sign in again; log in with Fake itself",
            ),
        ] {
            let sign = Cut {
                reason: reason.into(),
                cause: Cause::Login,
            };
            assert_eq!(cut(&no_login("Fake", said)), Some(&sign));
        }
    }
}
