use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use contracts::{
    Bytes, FILE_LIMIT, FOLDER_LIMIT, Failure, GIVEN_UP, LimitWindow, RepositoryCommit, RunSession,
    SentFile, SessionCause, SessionReport, SessionStart, SessionUsage, send_message,
};
use repositories::{Handed, WorkClone};
use rustix::io::Errno;
use rustix::net::RecvFlags;
use sandbox::{
    Execution, Exit, Grant, Killer, Mediation, Role, SESSION_HOME, entries, mend_tree, remove_tree,
};
use sessions::{
    Acp, AcpConfiguration, AcpLaunch, AcpSession, Capability, ClaudeCode, ClaudeCodeSession,
    ClaudeLaunch, Codex, CodexLaunch, CodexSession, FirstMessage, HarnessSession, LiveQuestion,
    Observation, PROGRESS, REMINDER, SessionRepository, SkillDelivery, StandInHarness,
    StandInSession, Usage,
};

use crate::{Options, locks, readiness};

const SILENT: &str = "the session showed no sign of life for 30 minutes";
const LOGIN_REPLACED: &str = "the login of the harness on this machine was replaced while the session ran, and the one it began with was refused";
const STEPS: &str = "steps";
const FACTORY_FILES: &str = "factory";
const REQUEST: &str = "factory/request.md";
// of the files of a work, the one that holds the number of the last start of a session
pub const STARTED: &str = "started";
const RESULT_LIMIT: u64 = 1_000_000;
// of a path of steps, in bytes: it also bounds how deep they go, and the store takes any such path; a clone in which Git
// failed is cut to it too, since Git holds each level open and may as a rule hold no more than 1024 files
const PATH_LIMIT: usize = 1000;
const ASKED_QUESTION_CHARS: usize = 100_000;
const ASKED_RECOMMENDATION_CHARS: usize = 10_000;
// the end of the log of a harness that a reason quotes, and the last bytes of the file it is read from
const LOG_END_CHARS: usize = 300;
const LOG_END_BYTES: u64 = 4096;
const FOLDER: &str = "/factory/folder";
const INPUTS: &str = "/factory/inputs";
const RESULT_DIRECTORY: &str = "/factory/result";
const RESULT_FILE: &str = "/factory/result/result.json";
const REPOSITORIES: &str = "/factory/repositories";
const SKILLS: &str = "/factory/skills";
const TOOLCHAINS: &str = "/factory/toolchains";
const HARNESS_TOOLS: &str = "/factory/harness-tools";
const CACHE: &str = "/factory/cache";
// the caches of package managers that rest in the kept cache of the work
const CACHES: [(&str, &str); 4] = [
    ("COREPACK_HOME", "corepack"),
    ("npm_config_store_dir", "pnpm-store"),
    ("npm_config_cache", "npm"),
    ("CARGO_HOME", "cargo"),
];
// in the state directory: where the sessions of Claude Code renew their one login, one after another
pub const LOGIN_DIRECTORY: &str = "login/claude-code";
pub const STAND_IN: &str = "stand-in";
pub const CLAUDE_CODE: &str = "claude-code";
pub const CODEX: &str = "codex";

struct Layout {
    folder: PathBuf,
    inputs: PathBuf,
    result: PathBuf,
    result_file: PathBuf,
    repositories: PathBuf,
    home: PathBuf,
    cache: PathBuf,
    runtime: PathBuf,
    login: PathBuf,
    skills: PathBuf,
}

struct HeldClone {
    name: String,
    writable: bool,
    merged: bool,
    start: String,
    clone: WorkClone,
}

// The watch of a session and of a preparation. The engine closes its writing half of the connection of a session to stop
// it, as when the owner ends the work or interrupts its session, and waits for the report; a gone engine closes both.
// The connection also carries the running total of the session.
#[derive(Clone, Default)]
pub struct EngineWatch {
    held: Arc<Mutex<Held>>,
    // the connection of the order and the running total last sent on it, with its time
    progress: Option<Arc<Mutex<ToEngine>>>,
}

#[derive(Default)]
struct Held {
    gave_up: bool,
    // the session that runs
    session: Option<Killer>,
}

impl Held {
    // the thread of the session learns of it, asks the harness to end and forces the end where that is needed
    fn stop_given_up(&self) {
        if let (true, Some(killer)) = (self.gave_up, &self.session) {
            killer.ask();
        }
    }
}

// a running total sent to the engine, and when
type Sent = (u64, Instant);
type ToEngine = (UnixStream, Option<Sent>);

// Whether the engine closed its half of the connection of an order, on which it sends nothing after the contents of the
// order.
pub fn given_up(connection: &UnixStream) -> bool {
    let read = rustix::net::recv(connection, &mut [0; 1][..], RecvFlags::DONTWAIT);
    !matches!(read, Err(Errno::AGAIN))
}

impl EngineWatch {
    // Started with the lock of the work held. An order given up before that is known as such at once, and is not begun:
    // the cleanup of its work may be done already, and what a session makes would stay for good.
    pub fn start(connection: &UnixStream) -> io::Result<EngineWatch> {
        let watch = EngineWatch {
            held: Arc::new(Mutex::new(Held {
                gave_up: given_up(connection),
                session: None,
            })),
            progress: Some(Arc::new(Mutex::new((connection.try_clone()?, None)))),
        };
        let mut connection = connection.try_clone()?;
        let gone = watch.clone();
        thread::spawn(move || {
            let _ = connection.read(&mut [0]);
            let mut held = gone.held();
            held.gave_up = true;
            held.stop_given_up();
        });
        Ok(watch)
    }

    // whether nobody waits any more for what the order still does
    pub fn gave_up(&self) -> bool {
        self.held().gave_up
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        let held = self.held.lock();
        held.unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    // asked where a session that has not begun may stop with nothing to end
    fn still_waits(&self) -> Result<(), Failed> {
        match self.gave_up() {
            true => Err(GIVEN_UP.into()),
            false => Ok(()),
        }
    }

    // a lost engine reads nothing, and the watch ends the session
    fn progress(&self, tokens: u64) {
        let Some(progress) = &self.progress else {
            return;
        };
        let mut progress = progress
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        if due(progress.1, tokens, now)
            && send_message(&mut progress.0, SessionReport::Progress { tokens }).is_ok()
        {
            progress.1 = Some((tokens, now));
        }
    }

    // the session runs from here on, and its adapter looks whether its end was asked for
    fn session_started(&self, killer: Killer) {
        let mut held = self.held();
        held.session = Some(killer);
        held.stop_given_up();
    }
}

// the running total goes to the engine when it changed, at most once in the time of `PROGRESS`
fn due(last: Option<Sent>, tokens: u64, now: Instant) -> bool {
    last.is_none_or(|(sent, at)| sent != tokens && now.duration_since(at) >= PROGRESS)
}

pub fn run(options: &Options, order: &RunSession, engine: &EngineWatch) -> SessionReport {
    match run_session(options, order, engine) {
        Ok(report) => report,
        // whatever it failed at, no session is left and the engine waits for that alone
        Err(Failed::Other(_)) if engine.gave_up() => {
            contracts::log(&format!(
                "factory-executor: {} {} visit {}: no session started: {GIVEN_UP}",
                order.work, order.step, order.visit
            ));
            SessionReport::Unfinished {
                reason: GIVEN_UP.into(),
                known: true,
                cause: None,
                usage: SessionUsage::default(),
            }
        }
        // a known reason, as when the role is lost during a session, so the step starts fresh
        Err(Failed::NotReady(role, said)) => {
            contracts::log(&format!(
                "factory-executor: {} {} visit {}: no session started: {said}",
                order.work, order.step, order.visit
            ));
            SessionReport::Unfinished {
                reason: format!(
                    "the {role} of the session was not ready, so the session did not start"
                ),
                known: true,
                cause: None,
                usage: SessionUsage::default(),
            }
        }
        // its login went missing after the preparation
        Err(Failed::Cut(reason, cause)) => SessionReport::Unfinished {
            reason,
            known: true,
            cause: Some(cause),
            usage: SessionUsage::default(),
        },
        Err(Failed::Unresolved(description)) => SessionReport::Refused {
            failure: Failure {
                code: contracts::UNRESOLVED_EXECUTION.into(),
                description: format!("work {}: {description}", order.work),
                retry_safe: false,
                problems: Vec::new(),
            },
        },
        Err(Failed::Other(description)) => SessionReport::Refused {
            failure: Failure {
                code: "executor-failed".into(),
                description,
                retry_safe: false,
                problems: Vec::new(),
            },
        },
    }
}

#[derive(Debug)]
pub enum Failed {
    Unresolved(String),
    NotReady(Role, String),
    // the harness cut its session, or has no login to start one on
    Cut(String, SessionCause),
    Other(String),
}

impl From<String> for Failed {
    fn from(description: String) -> Failed {
        Failed::Other(description)
    }
}

impl From<&str> for Failed {
    fn from(description: &str) -> Failed {
        Failed::Other(description.into())
    }
}

fn failed(context: &str, error: io::Error) -> Failed {
    // the sentence of a cap is the whole reason, also where the harness passed the cap during its start
    if let Some(over) = sessions::over_limit(&error) {
        return Failed::Other(over.to_string());
    }
    // so is that of a harness that cut its session, also where it did so at its start
    if let Some(sign) = sessions::cut(&error) {
        let cause = match sign.cause {
            sessions::Cause::Limit { resets_at } => SessionCause::Limit { resets_at },
            sessions::Cause::Login => SessionCause::Login,
        };
        return Failed::Cut(contracts::escaped(&sign.reason), cause);
    }
    let description = contracts::escaped(&format!("{context}: {error}"));
    if let Some(role) = sandbox::not_ready(&error) {
        return Failed::NotReady(role, description);
    }
    match sandbox::unresolved(&error) {
        Some(_) => Failed::Unresolved(description),
        None => Failed::Other(description),
    }
}

// A harness as this machine has it: its program and then its login, or the home that holds the login of an ACP one.
pub enum Harness<'a> {
    StandIn(&'a Path),
    ClaudeCode(PathBuf, PathBuf),
    Codex(PathBuf, PathBuf),
    Acp(Box<AcpConfiguration>, PathBuf, PathBuf),
}

impl Harness<'_> {
    fn capabilities(&self) -> Vec<Capability> {
        match self {
            Harness::StandIn(_) => sessions::STAND_IN_CAPABILITIES.to_vec(),
            Harness::ClaudeCode(..) => sessions::CLAUDE_CODE_CAPABILITIES.to_vec(),
            Harness::Codex(..) => sessions::CODEX_CAPABILITIES.to_vec(),
            Harness::Acp(configuration, ..) => configuration.capabilities(),
        }
    }

    pub fn tools(&self) -> &[String] {
        match self {
            Harness::Acp(configuration, ..) => &configuration.tools,
            _ => &[],
        }
    }
}

const NO_HOME: &str = "HOME names no home directory to find the login of a harness in";

// The model of an order for a harness whose adapter starts no session on a default one.
fn model(order: &RunSession) -> Result<&str, String> {
    let named = order.model.as_deref();
    named.ok_or_else(|| format!("the order names no model for the harness {}", order.harness))
}

// Only the default place under HOME: a login kept elsewhere is a named limit of the first version (ticket 43).
fn installed_login(options: &Options, title: &str, place: &str) -> Result<PathBuf, Failed> {
    let login = options.owner_home.as_deref().ok_or(NO_HOME)?.join(place);
    if !login.is_file() {
        return Err(no_login(title, &login));
    }
    Ok(login)
}

// Codex renews its login by a rename, which a file bound alone refuses, so the directory behind
// the link is bound with the right to write: it must hold the login and its lock alone.
fn codex_login(home: &Path) -> Result<PathBuf, Failed> {
    let place = home.join(sessions::CODEX_LOGIN);
    let missing = || no_login("Codex", &place);
    let own_directory = format!(
        "move the login into a directory that holds nothing else and leave a link to it at {}",
        place.display()
    );
    let Ok(leads) = fs::read_link(&place) else {
        return Err(match place.is_file() {
            true => held(&format!(
                "Codex keeps its login in a plain file at {} on this machine: {own_directory}",
                place.display()
            )),
            false => missing(),
        });
    };
    let named = place.parent().unwrap_or(home).join(leads);
    let (Some(directory), Some(file)) = (named.parent(), named.file_name()) else {
        return Err(missing());
    };
    let directory = directory.canonicalize().map_err(|_| missing())?;
    let login = directory.join(file);
    // every session on Codex writes there, so a link in it may lead to any directory of the owner
    if login.is_symlink() {
        return Err(held(&format!(
            "a link stands in place of the Codex login at {} on this machine: remove it and log in with Codex itself",
            login.display()
        )));
    }
    if !login.is_file() {
        return Err(missing());
    }
    let unreadable = |error: io::Error| format!("{}: {error}", place.display());
    let mut lock = file.to_os_string();
    lock.push(".lock");
    for entry in fs::read_dir(&directory).map_err(unreadable)? {
        let name = entry.map_err(unreadable)?.file_name();
        if name != file && name != lock {
            return Err(held(&format!(
                "the Codex login rests in {} beside {} on this machine: {own_directory}",
                directory.display(),
                name.to_string_lossy()
            )));
        }
    }
    Ok(login)
}

fn no_login(title: &str, place: &Path) -> Failed {
    held(&format!(
        "{title} has no login at {} on this machine: log in with {title} itself",
        place.display()
    ))
}

// the harness is held with this reason, and no session starts
fn held(reason: &str) -> Failed {
    Failed::Cut(contracts::escaped(reason), SessionCause::Login)
}

// Asked before the start of a session is recorded, so that a work whose harness is not on this machine waits, and again
// at the order of the session, since what it finds may have gone meanwhile.
pub fn harness<'a>(
    options: &'a Options,
    harness: &str,
    configuration: Option<&str>,
) -> Result<Harness<'a>, Failed> {
    let located = |program: Option<&str>| crate::programs::located(options, harness, program);
    match harness {
        STAND_IN => {
            Ok(Harness::StandIn(options.harness.as_deref().ok_or(
                "FACTORY_STAND_IN_HARNESS names no harness program",
            )?))
        }
        CLAUDE_CODE => {
            let program = located(None)?;
            let login = installed_login(options, "Claude Code", sessions::CLAUDE_CODE_LOGIN)?;
            Ok(Harness::ClaudeCode(program, login))
        }
        CODEX => {
            let release = located(None)?;
            let login = codex_login(options.owner_home.as_deref().ok_or(NO_HOME)?)?;
            Ok(Harness::Codex(release, login))
        }
        "opencode" => acp_harness(sessions::opencode(), located(None)?, options),
        "antigravity" => acp_harness(sessions::antigravity(), located(None)?, options),
        other => match configuration {
            Some(text) => {
                let configuration = AcpConfiguration::read(text).map_err(|faults| {
                    let faults: Vec<String> =
                        faults.into_iter().map(|fault| fault.description).collect();
                    contracts::escaped(&format!(
                        "the configuration of the harness {other} is refused: {}",
                        faults.join("; ")
                    ))
                })?;
                let release = located(Some(&configuration.program))?;
                acp_harness(configuration, release, options)
            }
            None => Err(format!("the executor has no adapter for the harness {other}").into()),
        },
    }
}

fn acp_harness<'a>(
    configuration: AcpConfiguration,
    release: PathBuf,
    options: &Options,
) -> Result<Harness<'a>, Failed> {
    let home = options.owner_home.as_deref().ok_or(NO_HOME)?;
    let missing = |place: &&String| !home.join(place).exists();
    if let Some(place) = configuration.login.iter().find(missing) {
        return Err(no_login(&configuration.title, &home.join(place)));
    }
    Ok(Harness::Acp(Box::new(configuration), release, home.into()))
}

// The global Git identity of the machine as a commit carries it, read before every session and recorded nowhere. The
// error is that of a Git that told nothing, so that no owner is asked to set an identity that may be there.
pub fn identity(limit: Duration) -> Result<Option<(String, String)>, String> {
    let told = |git: &mut Command| {
        let output = match sandbox::run_unisolated_within(git, limit) {
            Ok(output) => output,
            Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                return Err(format!("cannot be read: `git` gave {error}"));
            }
            Err(_) => return Err("cannot be read without git".to_string()),
        };
        let value = String::from_utf8(output.stdout).unwrap_or_default();
        let value = value.trim();
        let plain =
            output.status.success() && !value.is_empty() && !value.contains(char::is_control);
        Ok(plain.then(|| value.to_string()))
    };
    let read = |key: &str| told(Command::new("git").args(["config", "--global", "--get", key]));
    let Some((name, email)) = read("user.name")?.zip(read("user.email")?) else {
        return Ok(None);
    };
    // Git leaves out the angle brackets in both and such marks as quotes and commas at their ends, and the commits of a
    // session are compared with what this gives. So the Git that a session has tells it: `<name> <<address>> <time>`.
    let written = told(
        Command::new(repositories::GIT)
            .args(["var", "GIT_AUTHOR_IDENT"])
            .envs(repositories::GIT_ENVIRONMENT)
            .envs([("GIT_AUTHOR_NAME", name), ("GIT_AUTHOR_EMAIL", email)]),
    )?;
    Ok(written.and_then(|written| {
        let (name, rest) = written.split_once(" <")?;
        let (email, _) = rest.split_once('>')?;
        (!email.is_empty()).then(|| (name.to_string(), email.to_string()))
    }))
}

// Installs with mise, on the host and into a directory of the factory's own, what is not there
// yet, one install at a time; a failure names the toolchain and its cause. An install ends with the engine that waits
// for it.
pub fn toolchains(
    state: &Path,
    list: &[String],
    engine: &EngineWatch,
) -> Result<Vec<(String, PathBuf)>, (String, String)> {
    let data = state.join("toolchains");
    let mut installed = Vec::new();
    for toolchain in list {
        let failed = |cause: &str| (contracts::escaped(toolchain), contracts::escaped(cause));
        let plain = |word: &str| {
            !word.is_empty()
                && !word.starts_with('.')
                && word
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        };
        let (name, version) = match toolchain.split_once('@') {
            Some((name, version)) if plain(name) && plain(version) => (name, version),
            _ => return Err(failed("it is no name@version")),
        };
        let place = data.join("installs").join(name).join(version);
        let hold = |place: &Path| {
            locks::lock_unless(place, || engine.gave_up())
                .ok_or_else(|| failed("the engine gave up its order"))
        };
        // mise makes `bin` before it is done, so a version that another work installs now is waited for, and one whose
        // install did not end well has this file beside it
        let _version = hold(&place)?;
        let unfinished = state.join("installing").join(toolchain);
        let unwritable = |error: io::Error| failed(&format!("{}: {error}", unfinished.display()));
        if unfinished.exists() || !place.join("bin").is_dir() {
            // shortcut: an install has no time limit, and one that stalls holds every work that misses a version for
            // good; give it a time limit once an install is seen to stall
            let _installs = hold(&data)?;
            fs::create_dir_all(state.join("installing"))
                .and_then(|()| File::create(&unfinished))
                .map_err(unwritable)?;
            match remove_tree(&place) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(failed(&format!("{}: {error}", place.display())));
                }
                _ => {}
            }
            let mut mise = Command::new("mise");
            mise.args(["install", "--yes", toolchain])
                .env("MISE_DATA_DIR", &data)
                .env("MISE_CACHE_DIR", data.join("cache"))
                // without its Corepack shims a session has no pnpm and no yarn on a read-only Node
                .env("MISE_NODE_COREPACK", "1");
            let output = sandbox::run_unisolated_until(&mise, || engine.gave_up())
                .map_err(|error| failed(&format!("cannot run mise: {error}")))?;
            if output.status.success() && !place.join("bin").is_dir() {
                return Err(failed("mise installed it with no bin directory"));
            }
            if !output.status.success() {
                let told = String::from_utf8_lossy(&output.stderr);
                let end: String = told.trim().chars().rev().take(500).collect();
                return Err(failed(&end.chars().rev().collect::<String>()));
            }
            // on the disk first, or a loss of power leaves a version with empty files that counts as whole
            File::open(&place)
                .and_then(|version| Ok(rustix::fs::syncfs(version)?))
                .and_then(|()| fs::remove_file(&unfinished))
                .map_err(unwritable)?;
        }
        installed.push((name.to_string(), place));
    }
    Ok(installed)
}

// Whether the session that was last here is one of these starts, all that the store knows; after a restore it may be one
// that is newer than the backup. Where no start is told no session was here, and nothing here is of one. Where the file
// is there and tells none, as after a loss of power, one was, and what it left is kept.
// shortcut: a newer start in the same second as one that the store knows counts as known; compare the number of
// its record too once that is met
pub fn left_by(root: &Path, sessions: &[u64]) -> Result<bool, String> {
    Ok(match told_by(&root.join(STARTED))? {
        Some(started) => {
            let started = started.trim().parse();
            started.map_or(true, |started| sessions.contains(&started))
        }
        None => false,
    })
}

// What a file says that is kept beside the files of a work, none where it is not there. One that cannot be read is an
// error, which may pass, and not a file that is not there: by that the files of an unfinished step would go.
pub fn told_by(file: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(file) {
        Ok(told) => Ok(Some(told)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("cannot read {}: {error}", file.display())),
    }
}

fn run_session(
    options: &Options,
    order: &RunSession,
    engine: &EngineWatch,
) -> Result<SessionReport, Failed> {
    if !crate::operation::branch(&order.branch) {
        return Err(format!("refused the branch {}", contracts::escaped(&order.branch)).into());
    }
    let harness = harness(options, &order.harness, order.configuration.as_deref())?;
    readiness::gate().map_err(|error| failed(readiness::NO_EXECUTION, error))?;
    let identity = identity(readiness::ANSWER)
        .map_err(|fault| format!("the commit identity {fault}"))?
        .ok_or("this machine has no commit identity")?;
    // the preparation installed both, so only what went missing since is installed here
    let toolchains = toolchains(&options.state, &order.toolchains, engine)
        .map_err(|(toolchain, cause)| format!("the install of {toolchain} failed: {cause}"))?;
    let harness_tools =
        self::toolchains(&options.state, harness.tools(), engine).map_err(|(tool, cause)| {
            format!("the install of the harness tool {tool} failed: {cause}")
        })?;
    // before any file of the work is made
    engine.still_waits()?;
    let root = crate::operation::claimed(options, &order.work, order.filed_at)?;
    let layout = Layout {
        folder: root.join("folder"),
        inputs: root.join("inputs"),
        result: root.join("result"),
        result_file: root.join("result").join("result.json"),
        repositories: root.join("repositories"),
        home: root.join("session").join("home"),
        cache: root.join("cache"),
        runtime: root.join("session").join("run"),
        login: root.join("session").join("login"),
        skills: root.join("session").join("skills"),
    };
    // a fresh start keeps what was prepared here for this visit of the step; where the order before it
    // was refused or its preparation cut, there is none, and it is prepared like a first start
    let prepared = root.join("prepared");
    let visit = format!("{} {}\n", order.step, order.visit);
    let known = left_by(&root, &order.sessions)?;
    let first = order.start == SessionStart::First
        || !known
        || told_by(&prepared)?.as_deref() != Some(visit.as_str());
    // after an unfinished step and after a question the clone stays as the session left it
    let kept = known && (!first || !order.answered.is_empty());
    if first {
        remove_file(&prepared)?;
        replace(
            &layout.folder,
            order.folder.iter().map(|file| (Path::new(""), file)),
        )?;
    } else {
        // the files of steps stay as the session before left them, what it left beside them goes, and what the owner
        // sent since is here; a work folder the session left with no write permission is mended for that
        clear_root(&layout.folder)
            .or_else(|_| {
                make_writable(&layout.folder)?;
                clear_root(&layout.folder)
            })
            .map_err(|error| format!("{}: {error}", layout.folder.display()))?;
        let sent = order.folder.iter();
        let sent = sent.filter(|file| file.path.starts_with("factory/"));
        write_files(&layout.folder, sent.map(|file| (Path::new(""), file)))?;
    }
    let steps = layout.folder.join(STEPS);
    let factory_files = layout.folder.join(FACTORY_FILES);
    for directory in [&steps, &factory_files, &layout.cache] {
        fs::create_dir_all(directory)
            .map_err(|error| format!("{}: {error}", directory.display()))?;
    }
    fresh_directory(&layout.home)?;
    // it holds the result file and nothing else, whatever a session left at that path
    fresh_directory(&layout.result)?;
    replace(
        &layout.skills,
        order.skills.iter().map(|file| (Path::new(""), file)),
    )?;
    let skills = (!order.skills.is_empty()).then_some(layout.skills.as_path());
    let native_skills = harness.capabilities().contains(&Capability::SkillDiscovery);
    let skill_delivery = match (skills, native_skills) {
        (None, _) => SkillDelivery::NotDelivered,
        (Some(_), true) => SkillDelivery::Discovered,
        (Some(_), false) => SkillDelivery::At(SKILLS.into()),
    };
    let mut inputs = write_inputs(&layout.inputs, order)?;
    inputs.extend(
        order
            .folder
            .iter()
            .filter(|file| file.path.starts_with("factory/") && file.path != REQUEST)
            .map(|file| (Path::new(FOLDER).join(&file.path), factory_kind(&file.path))),
    );
    let clones = prepare_clones(options, order, &layout.repositories, kept, engine)?;
    if first {
        fs::write(&prepared, &visit).map_err(|error| format!("{}: {error}", prepared.display()))?;
    }
    // only now that nothing here is left of a session the store does not know
    if let Some(session) = order.sessions.last() {
        let started = root.join(STARTED);
        let draft = started.with_extension("new");
        // a write that fails leaves the one before
        fs::write(&draft, session.to_string())
            .and_then(|()| fs::rename(&draft, &started))
            .map_err(|error| format!("{}: {error}", started.display()))?;
    }
    let repositories: Vec<SessionRepository> = clones
        .iter()
        .map(|clone| SessionRepository {
            name: clone.name.clone(),
            writable: clone.writable,
            merged: clone.merged,
            path: Path::new(REPOSITORIES).join(&clone.name),
        })
        .collect();
    let mut grants = vec![
        Grant::writable(&layout.folder, FOLDER),
        Grant::read_only(&factory_files, Path::new(FOLDER).join(FACTORY_FILES)),
        Grant::read_only(&layout.inputs, INPUTS),
        Grant::writable(&layout.result, RESULT_DIRECTORY),
        Grant::writable(&layout.cache, CACHE),
    ];
    // a harness with no place of its own for skills reads them at the path its first message names
    if let (Some(skills), false) = (skills, native_skills) {
        grants.push(Grant::read_only(skills, SKILLS));
    }
    for (name, place) in &toolchains {
        grants.push(Grant::read_only(place, Path::new(TOOLCHAINS).join(name)));
    }
    for (name, place) in &harness_tools {
        grants.push(Grant::read_only(place, Path::new(HARNESS_TOOLS).join(name)));
    }
    for clone in &clones {
        let inside = Path::new(REPOSITORIES).join(&clone.name);
        grants.push(if clone.writable {
            Grant::writable(clone.clone.path(), inside)
        } else {
            Grant::read_only(clone.clone.path(), inside)
        });
    }
    let interrupted = match &order.start {
        SessionStart::First => None,
        SessionStart::Fresh(interrupted) => Some(interrupted.as_str()),
    };
    let message = FirstMessage {
        work: &order.work,
        step: &order.step,
        visit: order.visit,
        request: &order.request,
        folder: Path::new(FOLDER),
        inputs: &inputs,
        note: order.note.as_deref(),
        skill: order.skill.as_deref(),
        skill_delivery,
        repositories: &repositories,
        branch: &order.branch,
        result_file: Path::new(RESULT_FILE),
        child_works: order.child_works == Some(true),
        interrupted,
        kept,
        reason: order.reason.as_deref(),
        answered: &order.answered,
    }
    .text();
    // a diagnostic file on the executor alone, like the terminal output of an adapter
    fs::write(root.join("session").join("first-message.md"), &message)
        .map_err(|error| format!("the first message: {error}"))?;
    let execution = Execution {
        directory: SESSION_HOME.into(),
        grants,
        home: Some(layout.home.clone()),
        mediation: Some(Mediation {
            roles: options.roles.clone(),
            runtime: layout.runtime.clone(),
            refused: Vec::new(),
        }),
        environment: CACHES
            .iter()
            .map(|(key, directory)| (key.to_string(), format!("{CACHE}/{directory}")))
            .collect(),
        path: toolchains
            .iter()
            .map(|(name, _)| Path::new(TOOLCHAINS).join(name).join("bin"))
            .chain(
                harness_tools
                    .iter()
                    .map(|(name, _)| Path::new(HARNESS_TOOLS).join(name).join("bin")),
            )
            .collect(),
        identity: Some(identity.clone()),
        ..Execution::default()
    };
    // shortcut: from here on until the harness runs, up to a minute on a machine under load, nothing gives the session
    // up, so an interrupt tells its end as not confirmed; end the launch too once an owner meets that
    engine.still_waits()?;
    let mut session: Box<dyn HarnessSession> = match harness {
        Harness::StandIn(program) => {
            let stand_in = StandInHarness {
                program: program.to_path_buf(),
                scenes: options.scenes.clone(),
                silence: options.stand_in_silence,
            };
            Box::new(
                StandInSession::start(&stand_in, &message, execution)
                    .map_err(|error| failed("cannot start the stand-in harness", error))?,
            )
        }
        Harness::ClaudeCode(program, login) => {
            let mut added: Vec<PathBuf> = repositories
                .iter()
                .map(|repository| repository.path.clone())
                .collect();
            added.extend([PathBuf::from(INPUTS), PathBuf::from(RESULT_DIRECTORY)]);
            let launch = ClaudeLaunch {
                first_message: &message,
                model: model(order)?,
                effort: order.effort.as_deref(),
                login: &login,
                login_directory: &options.state.join(LOGIN_DIRECTORY),
                directory: Path::new(FOLDER),
                added: &added,
                home: &layout.home,
                private: &layout.login,
                skills,
            };
            let claude_code = ClaudeCode {
                program,
                silence: sessions::SILENCE,
            };
            Box::new(
                ClaudeCodeSession::start(&claude_code, &launch, execution)
                    .map_err(|error| failed("cannot start Claude Code", error))?,
            )
        }
        Harness::Codex(release, login) => {
            let launch = CodexLaunch {
                first_message: &message,
                model: model(order)?,
                effort: order.effort.as_deref(),
                login: &login,
                directory: Path::new(FOLDER),
                home: &layout.home,
                private: &layout.login,
                skills,
            };
            let codex = Codex {
                release,
                handshake: sessions::HANDSHAKE,
                silence: sessions::SILENCE,
            };
            let cannot_start = |error| failed("cannot start Codex", error);
            let mut session =
                CodexSession::start(&codex, &launch, execution).map_err(cannot_start)?;
            // before the handshake, which may wait for an answer for a minute
            engine.session_started(session.killer());
            if let Err(error) = session.begin(&launch) {
                return stopped(cannot_start(error), &mut session);
            }
            Box::new(session)
        }
        Harness::Acp(configuration, release, home) => {
            let acp = Acp {
                configuration: *configuration,
                release,
                handshake: sessions::HANDSHAKE,
                silence: sessions::SILENCE,
                rest: sessions::REST,
            };
            let launch = AcpLaunch {
                first_message: &message,
                model: order.model.as_deref(),
                effort: order.effort.as_deref(),
                owner_home: &home,
                directory: Path::new(FOLDER),
                home: &layout.home,
                private: &layout.login,
                skills,
            };
            let cannot_start =
                |error| failed(&format!("cannot start {}", acp.configuration.title), error);
            let mut session = AcpSession::start(&acp, &launch, execution).map_err(cannot_start)?;
            engine.session_started(session.killer());
            if let Err(error) = session.begin(&launch) {
                return stopped(cannot_start(error), &mut session);
            }
            Box::new(session)
        }
    };
    engine.session_started(session.killer());
    let mut supervised = Supervised {
        session: session.as_mut(),
        order,
        layout: &layout,
        clones: &clones,
        identity: &identity,
        engine,
    };
    supervised
        .run()
        .or_else(|error| stopped(error, supervised.session))
}

// The report of a session that an error ended, as where its harness refuses the start: it is stopped, and the step
// starts fresh or, where the harness cut the session, waits for the harness. A stop that cannot confirm its end is then
// the error to report, since the executor takes no more work after it.
fn stopped(error: Failed, session: &mut dyn HarnessSession) -> Result<SessionReport, Failed> {
    if let Err(error) = session.stop()
        && sandbox::unresolved(&error).is_some()
    {
        return Err(failed("the session", error));
    }
    let (reason, cause) = match error {
        Failed::Other(reason) => (reason, None),
        Failed::Cut(reason, cause) => (reason, Some(cause)),
        error => return Err(error),
    };
    Ok(SessionReport::Unfinished {
        reason,
        known: true,
        cause,
        usage: usage(session),
    })
}

fn usage(session: &mut dyn HarnessSession) -> SessionUsage {
    let Usage {
        tokens,
        context_at_start,
        model,
        harness_version,
        seconds,
        limits,
    } = session.usage();
    SessionUsage {
        tokens,
        context_at_start,
        model,
        harness_version,
        seconds,
        limits: limits
            .into_iter()
            .map(|limit| LimitWindow {
                window: limit.window,
                used_percent: limit.used_percent,
                resets_at: limit.resets_at,
            })
            .collect(),
    }
}

struct Supervised<'a> {
    session: &'a mut dyn HarnessSession,
    order: &'a RunSession,
    layout: &'a Layout,
    clones: &'a [HeldClone],
    identity: &'a (String, String),
    engine: &'a EngineWatch,
}

impl Supervised<'_> {
    fn run(&mut self) -> Result<SessionReport, Failed> {
        let mut reminded = false;
        let mut remarked = Vec::new();
        loop {
            let observation = match self.session.observe() {
                Ok(observation) => observation,
                Err(error) => match failed("the session", error) {
                    cut @ Failed::Cut(..) => return self.cut(cut),
                    error => return Err(error),
                },
            };
            if let Observation::RoleLost(role) = observation {
                return Ok(self.lost(role));
            }
            self.tell_running_total(&observation);
            if let Observation::Question(questions) = &observation {
                self.log("ended the session: it asked a live question");
                return self.hand_over(Some(asked(questions)));
            }
            if let Observation::Unreadable(problem) = &observation {
                let problem = contracts::escaped(problem);
                self.stop()?;
                self.log(&format!("ended the session: {problem}"));
                // a repeat does not mend it, so the work stops for the owner with no fresh start
                return Ok(SessionReport::UnreadableQuestion {
                    problem,
                    usage: usage(self.session),
                });
            }
            // a session may write its result long before it ends its turn
            if !matches!(observation, Observation::Working | Observation::StopAsked)
                && self.layout.result_file.symlink_metadata().is_ok()
            {
                if observation != Observation::TurnEnded {
                    let report = self.hand_over(None)?;
                    return Ok(match (observation, report) {
                        // a killed harness may leave half a result: the kill is the reason, not the refusal
                        (
                            Observation::Exited(Exit::Signal(signal)),
                            SessionReport::Unfinished { .. },
                        ) => self.killed(signal),
                        (_, report) => report,
                    });
                }
                // checked while the session lives, so that it may put a fault right; the check after its end counts alone
                let engine = self.engine.clone();
                let given_up = move || engine.gave_up();
                let fault = match handed_back(self.layout, self.order, None) {
                    Ok(_) => match commits(self.order, self.clones, self.identity, given_up) {
                        Ok(Commits::Descending(_)) => None,
                        Ok(Commits::Refused(fault)) => Some(fault),
                        // Git may wait for good in the clone, and the harness is still to be asked to end
                        Err(Failed::Other(_)) if self.engine.gave_up() => {
                            return self.given_up(GIVEN_UP);
                        }
                        Err(error) => return Err(error),
                    },
                    Err(fault) => Some(fault),
                };
                match fault {
                    None => return self.hand_over(None),
                    Some((kind, problem)) if !remarked.contains(&kind) => {
                        remarked.push(kind);
                        self.log(&format!("remarked on the {}", kind.name()));
                        self.session.remark(&problem).ok();
                        continue;
                    }
                    Some((_, problem)) => {
                        self.stop()?;
                        return Ok(
                            self.unfinished(format!("the handover was refused: {problem}"), true)
                        );
                    }
                }
            }
            match observation {
                Observation::TurnEnded if !reminded => {
                    reminded = true;
                    self.log("reminded of the result file");
                    self.session.remark(REMINDER).ok();
                }
                Observation::TurnEnded => {
                    self.stop()?;
                    return Ok(self.no_result(
                        "the session ended its turn with no result file after the reminder".into(),
                    ));
                }
                Observation::Exited(Exit::Code(status)) => {
                    return Ok(self.no_result(format!(
                        "the session exited with status {status} and no result file"
                    )));
                }
                Observation::Exited(Exit::Signal(signal)) => return Ok(self.killed(signal)),
                Observation::Silent => return self.given_up(SILENT),
                // the harness is not held: a fresh session begins with the login the machine has now
                Observation::LoginReplaced => return self.given_up(LOGIN_REPLACED),
                Observation::StopAsked => return self.given_up(GIVEN_UP),
                Observation::RoleLost(role) => return Ok(self.lost(role)),
                Observation::Question(_) | Observation::Unreadable(_) | Observation::Working => {}
            }
        }
    }

    fn hand_over(&mut self, asked: Option<Vec<u8>>) -> Result<SessionReport, Failed> {
        if let Observation::RoleLost(role) = self.stop()? {
            return Ok(self.lost(role));
        }
        let (result, files, removed) = match handed_back(self.layout, self.order, asked) {
            Ok(handed) => handed,
            Err((_, problem)) => {
                return Ok(self.unfinished(format!("the handover was refused: {problem}"), true));
            }
        };
        // shortcut: what a harness that has ended left still counts, so this check is not given up, and an interrupt that
        // it outlasts tells the end as not confirmed; give it a limit of seconds then, once an owner meets that
        let commits = commits(self.order, self.clones, self.identity, || false)?;
        Ok(match commits {
            Commits::Descending(commits) => SessionReport::HandedOver {
                result: Bytes(result),
                files,
                removed,
                commits,
                usage: usage(self.session),
            },
            Commits::Refused((_, problem)) => {
                self.unfinished(format!("the handover was refused: {problem}"), true)
            }
        })
    }

    fn stop(&mut self) -> Result<Observation, Failed> {
        self.session
            .stop()
            .map_err(|error| failed("the session", error))
    }

    fn tell_running_total(&mut self, observation: &Observation) {
        let event = match observation {
            Observation::TurnEnded => Some("a turn ended"),
            Observation::Question(_) => Some("a live question is open"),
            // the engine alone is told, or a long turn would fill the log
            Observation::Working => None,
            _ => return,
        };
        if let Some(tokens) = self.session.usage().tokens {
            if let Some(event) = event {
                self.log(&format!("{event}, running total {tokens} tokens"));
            }
            self.engine.progress(tokens);
        }
    }

    fn log(&self, event: &str) {
        contracts::log(&format!(
            "factory-executor: {} {} visit {}: {event}",
            self.order.work, self.order.step, self.order.visit
        ));
    }

    fn lost(&mut self, role: Role) -> SessionReport {
        self.unfinished(
            format!("the {role} of the session was lost, so the session was ended"),
            true,
        )
    }

    // a fresh start does not mend what killed the harness, so the work stops for the owner at once
    fn killed(&mut self, signal: i32) -> SessionReport {
        let reason = killed_by(signal, self.session.log_file().as_deref());
        self.unfinished(reason, false)
    }

    // A valid result that the session left before its harness cut it stands, as that of a killed harness does.
    // shortcut: the handover tells neither the limit nor the login, so the next session on the harness starts and is
    // cut as well; let the handover carry the cause once such a start is seen to cost more than seconds
    fn cut(&mut self, cut: Failed) -> Result<SessionReport, Failed> {
        match self.hand_over(None) {
            handed @ (Ok(SessionReport::HandedOver { .. }) | Err(Failed::Unresolved(_))) => {
                return handed;
            }
            // the harness has cut the session also where the machine fails here
            Err(Failed::Other(error)) => {
                self.log(&format!(
                    "cannot hand over what the cut session left: {error}"
                ));
            }
            _ => {}
        }
        // the stop may be what failed, so the session is stopped once more
        stopped(cut, self.session)
    }

    fn given_up(&mut self, reason: &str) -> Result<SessionReport, Failed> {
        self.stop()?;
        self.log(&format!("ended the session: {reason}"));
        Ok(self.unfinished(reason.into(), true))
    }

    // where the last turn ended in an error, the reason ends with what the harness said of it
    fn no_result(&mut self, mut reason: String) -> SessionReport {
        if let Some(said) = self.session.turn_error() {
            reason = format!("{reason}: {}", contracts::escaped(said));
        }
        self.unfinished(reason, true)
    }

    fn unfinished(&mut self, reason: String, known: bool) -> SessionReport {
        SessionReport::Unfinished {
            // a remark has a line for each repository, and a reason is one line
            reason: reason.replace('\n', " "),
            known,
            cause: None,
            usage: usage(self.session),
        }
    }
}

// What the owner reads of a harness killed from outside: the name of the signal and the end of the log.
fn killed_by(signal: i32, log: Option<&Path>) -> String {
    // shown as `signal: 9 (SIGKILL)`, and with no name as `signal: 40`
    let shown = ExitStatus::from_raw(signal).to_string();
    let name = shown.split(['(', ')']).nth(1).unwrap_or(&shown);
    // a log that cannot be read leaves the name alone and holds up no stop
    let end = log.and_then(|log| log_end(log).ok()).unwrap_or_default();
    match end.is_empty() {
        true => name.into(),
        false => format!("{name}: {}", contracts::escaped(&end)),
    }
}

fn log_end(log: &Path) -> io::Result<String> {
    let mut file = File::open(log)?;
    let length = file.metadata()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(LOG_END_BYTES)))?;
    let mut end = Vec::new();
    file.read_to_end(&mut end)?;
    let end = String::from_utf8_lossy(&end);
    let end = end.trim();
    let before = end.chars().count().saturating_sub(LOG_END_CHARS);
    Ok(end.chars().skip(before).collect())
}

// One question result for one call of the question tool: every question, each with its own recommended option.
// shortcut: the questions share one limit of characters and not of their number, so a call of very many
// short questions could still pass the limit of the result file; bound the number if a harness ever sends that.
fn asked(questions: &[LiveQuestion]) -> Vec<u8> {
    let take = |text: &str, left: &mut usize| {
        let taken: String = text.chars().take(*left).collect();
        *left -= taken.chars().count();
        taken
    };
    let (mut questions_left, mut recommendations_left) =
        (ASKED_QUESTION_CHARS, ASKED_RECOMMENDATION_CHARS);
    let questions: Vec<_> = questions
        .iter()
        .map(|asked| {
            let mut entry = serde_json::json!({
                "question": contracts::escaped_lines(&take(&asked.question, &mut questions_left)),
            });
            if let Some(recommendation) = &asked.recommendation {
                entry["recommendation"] =
                    contracts::escaped(&take(recommendation, &mut recommendations_left)).into();
            }
            entry
        })
        .collect();
    serde_json::json!({ "verdict": "question", "questions": questions })
        .to_string()
        .into_bytes()
}

// An input as the first message names it, with its kind: the folder of a parent and of each child work as a whole, since
// those of many child works hold hundreds of files.
fn input(path: &Path) -> (PathBuf, &'static str) {
    let (parts, kind) = match path.iter().next().and_then(|part| part.to_str()) {
        Some("standing-answers.md") => (usize::MAX, "standing answers"),
        Some("instructions") => (usize::MAX, "project instructions"),
        Some("earlier") => (usize::MAX, "earlier work"),
        Some("parent") => (1, "parent work"),
        Some("children") => (2, "child work"),
        _ => (usize::MAX, "input"),
    };
    let named: PathBuf = path.iter().take(parts).collect();
    (Path::new(INPUTS).join(named), kind)
}

fn factory_kind(path: &str) -> &'static str {
    match path.split('/').nth(1) {
        Some("answers") => "answer",
        Some("remarks") => "remark",
        Some("attachments") => "attachment",
        Some("checks") => "log of red checks",
        Some("conflicts") => "conflict report",
        Some("reviews") => "reviewer's remarks",
        Some("open-pull-request.md") => "report of Open pull request",
        Some("pull-requests.md") => "pull requests",
        Some("children.md") => "list of child works",
        _ => "file of the factory",
    }
}

// The kinds of remark a session may get once each at the end of a turn, besides the reminder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    BadResult,
    Size,
    History,
    Identity,
}

impl Fault {
    fn name(self) -> &'static str {
        match self {
            Fault::BadResult => "bad result file",
            Fault::Size => "size",
            Fault::History => "history",
            Fault::Identity => "commit identity",
        }
    }
}

enum Commits {
    Descending(Vec<RepositoryCommit>),
    Refused((Fault, String)),
}

fn commits(
    order: &RunSession,
    clones: &[HeldClone],
    identity: &(String, String),
    given_up: impl Fn() -> bool + Clone + Send + Sync + 'static,
) -> Result<Commits, Failed> {
    let mut commits = Vec::new();
    // a session gets one remark of a kind, so it names every repository at fault
    let (mut histories, mut identities) = (Vec::new(), Vec::new());
    for clone in clones.iter().filter(|clone| clone.writable) {
        let git = clone.clone.until(given_up.clone());
        let in_repository = |error: io::Error| failed(&format!("repository {}", clone.name), error);
        // both faults carry text of the session: what Git says of its clone, and the names in its commits
        let refused = |problem: String| {
            let problem: String = problem.chars().take(500).collect();
            contracts::escaped(&format!("repository {}: {problem}", clone.name))
        };
        let commit = match git
            .handed_back(&order.branch, &clone.start)
            .map_err(in_repository)?
        {
            Handed::Descends(commit) => commit,
            Handed::Refused(problem) => {
                histories.push(refused(problem));
                continue;
            }
        };
        if let Some(foreign) = git
            .foreign_commit(&commit, &clone.start, identity)
            .map_err(in_repository)?
        {
            identities.push(refused(foreign));
            continue;
        }
        commits.push(RepositoryCommit {
            repository: clone.name.clone(),
            commit,
        });
    }
    for (fault, problems) in [(Fault::History, histories), (Fault::Identity, identities)] {
        if !problems.is_empty() {
            return Ok(Commits::Refused((fault, problems.join(";\n"))));
        }
    }
    Ok(Commits::Descending(commits))
}

// The mirrors were refreshed by the preparation the engine ordered just before the session.
fn prepare_clones(
    options: &Options,
    order: &RunSession,
    places: &Path,
    kept: bool,
    engine: &EngineWatch,
) -> Result<Vec<HeldClone>, Failed> {
    let mut clones = Vec::new();
    for repository in &order.repositories {
        let (mirror, _) = crate::operation::mirror_of(&options.state, &repository.address)?;
        let directory = name(&repository.name)?;
        let in_repository =
            |error: io::Error| failed(&format!("repository {}", repository.name), error);
        let watch = engine.clone();
        let clone = WorkClone::at(&mirror, &places.join(directory), options.git_limit)
            .map_err(in_repository)?
            .until(move || watch.gave_up());
        let start = match (&repository.commit, repository.writable) {
            (Some(commit), true) => commit.clone(),
            _ => repository.start.clone(),
        };
        let git = clone.path().join(".git");
        // before each session, since the put back does not meet every lock that a Git killed with its session, or with
        // the executor, left behind: that of a merge refuses each later merge alone
        repositories::remove_locks(&git);
        // a clone with no repository in it is gone, whatever else a session left there
        let gone = git
            .symlink_metadata()
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
        // Nothing is to be kept in a repository that is only read, also not what sessions left that wrote to it, and in one
        // that is to write since the session before, which only read it.
        let kept = kept
            && repository.writable
            && (gone
                || start != repository.start
                || !clone
                    .is_only_read(&order.branch)
                    .or_else(|error| match sandbox::unresolved(&error) {
                        Some(_) => Err(error),
                        None => Ok(false),
                    })
                    .map_err(in_repository)?);
        // The mirror is held for a clone or a fetch and no longer: a checkout runs what a session left in its clone. An
        // order that refreshes it holds it for up to half an hour, and a session that is given up does not wait for that.
        let hold_mirror = || {
            locks::lock_unless(&mirror, || engine.gave_up())
                .ok_or_else(|| io::Error::other(GIVEN_UP))
        };
        let fetch = || {
            let _mirror = hold_mirror()?;
            clone.fetch()
        };
        let check_out = |clone: &WorkClone| {
            if repository.writable {
                clone.put_back(&order.branch, &start)
            } else {
                clone.put_back_read_only(&order.branch, &start)
            }
        };
        let make_anew = || {
            let draft = {
                let _mirror = hold_mirror()?;
                clone.draft(&start)?
            };
            check_out(&draft)?;
            // what a session left in a clone that is to be kept stays, around the new repository
            let left = fs::read_dir(clone.path()).is_ok_and(|mut left| left.next().is_some());
            if kept && left {
                make_writable(clone.path())?;
                fs::rename(draft.path().join(".git"), clone.path().join(".git"))?;
                return remove_tree(draft.path());
            }
            // the old one goes only now that the recorded commit, which may be nowhere else, is in the new one
            fresh_directory(clone.path()).map_err(io::Error::other)?;
            fs::rename(draft.path(), clone.path())
                .map_err(|error| io::Error::other(format!("{}: {error}", clone.path().display())))
        };
        let log = |said: &str, error: &io::Error| {
            contracts::log(&format!(
                "factory-executor: {} {} visit {}: the clone of {} {said}: {}",
                order.work,
                order.step,
                order.visit,
                repository.name,
                contracts::escaped(&error.to_string())
            ));
        };
        if gone {
            if clone.path().is_dir() {
                log("gets a new repository", &io::Error::other("it held none"));
            }
            make_anew()
        } else if !kept {
            let put_back = || {
                fetch()?;
                clone.take(&start)?;
                check_out(&clone)
            };
            // a directory with no write permission holds Git, and so does one deeper than a path reaches; Git then runs
            // once more, but not where it ran past its limit, since it would hold the mirror for as long again
            match put_back() {
                Err(error)
                    if sandbox::unresolved(&error).is_none()
                        && error.kind() != io::ErrorKind::TimedOut =>
                {
                    let mended = mend_tree(clone.path(), PATH_LIMIT);
                    // those in a directory that took no write
                    repositories::remove_locks(&git);
                    mended.and_then(|()| put_back())
                }
                put => put,
            }
            .or_else(|error| {
                if sandbox::unresolved(&error).is_some() {
                    return Err(error);
                }
                log("is made anew", &error);
                make_anew().map_err(|reason| match sandbox::unresolved(&reason) {
                    Some(_) => reason,
                    None => io::Error::other(format!(
                        "{error}; the clone stays as it is, since none can be made anew: {reason}"
                    )),
                })
            })
        } else {
            // also where Git no longer runs in it
            fetch()
                .and_then(|()| clone.take(&start))
                .or_else(|error| match sandbox::unresolved(&error) {
                    Some(_) => Err(error),
                    None => {
                        log(
                            "is kept and did not take the heads of the mirror and its recorded commit",
                            &error,
                        );
                        Ok(())
                    }
                })
        }
        .map_err(in_repository)?;
        clones.push(HeldClone {
            name: repository.name.clone(),
            writable: repository.writable,
            merged: repository.merged == Some(true),
            start,
            clone,
        });
    }
    Ok(clones)
}

// writes the read-only inputs anew, and gives them as the first message names them
fn write_inputs(inputs: &Path, order: &RunSession) -> Result<Vec<(PathBuf, &'static str)>, String> {
    let standing_answers = SentFile::new(
        "standing-answers.md".into(),
        order.standing_answers.clone().into_bytes(),
    );
    let lists = [
        ("instructions", &order.instructions[..]),
        ("earlier", &order.earlier),
        ("parent", order.parent.as_deref().unwrap_or_default()),
        ("children", order.children.as_deref().unwrap_or_default()),
    ];
    let lists = lists
        .into_iter()
        .flat_map(|(place, files)| files.iter().map(move |file| (Path::new(place), file)));
    let files = std::iter::once((Path::new(""), &standing_answers)).chain(lists);
    let written = replace(inputs, files)?;
    let inside = written
        .iter()
        .filter_map(|path| path.strip_prefix(inputs).ok());
    let mut named: Vec<_> = inside.map(input).collect();
    named.dedup();
    Ok(named)
}

fn replace<'a>(
    directory: &Path,
    files: impl Iterator<Item = (&'a Path, &'a SentFile)>,
) -> Result<Vec<PathBuf>, String> {
    fresh_directory(directory)?;
    write_files(directory, files)
}

fn write_files<'a>(
    directory: &Path,
    files: impl Iterator<Item = (&'a Path, &'a SentFile)>,
) -> Result<Vec<PathBuf>, String> {
    let mut written = Vec::new();
    for (prefix, file) in files {
        let target = directory.join(prefix).join(relative(&file.path)?);
        let parent = target.parent().unwrap_or(directory);
        fs::create_dir_all(parent)
            .and_then(|()| fs::write(&target, &file.content))
            .map_err(|error| format!("{}: {error}", target.display()))?;
        written.push(target);
    }
    Ok(written)
}

fn fresh_directory(directory: &Path) -> Result<(), String> {
    match remove_tree(directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("{}: {error}", directory.display())),
    }
    fs::create_dir_all(directory).map_err(|error| format!("{}: {error}", directory.display()))
}

// Removes everything at the root of a work folder but the directory `steps/`; a link in its place goes too.
fn clear_root(folder: &Path) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            fs::remove_file(entry.path())?;
        } else if entry.file_name() != STEPS {
            remove_tree(&entry.path())?;
        }
    }
    Ok(())
}

fn make_writable(path: &Path) -> io::Result<()> {
    mend_tree(path, usize::MAX)
}

fn remove_file(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

type Handover = (Vec<u8>, Vec<SentFile>, Vec<String>);

// The result, the files of steps that changed and those of the order the session deleted.
fn handed_back(
    layout: &Layout,
    order: &RunSession,
    asked: Option<Vec<u8>>,
) -> Result<Handover, (Fault, String)> {
    let size = |problem: String| (Fault::Size, problem);
    let (result, written) = match asked {
        Some(result) => (result, false),
        None => (
            read_regular(&layout.result, "result.json", RESULT_LIMIT)
                .map_err(|problem| (Fault::BadResult, format!("the result file {problem}")))?,
            true,
        ),
    };
    let folder = &layout.folder;
    let steps = folder.join(STEPS);
    for directory in [folder, &steps] {
        match directory.symlink_metadata() {
            Ok(metadata) if metadata.is_dir() => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound && directory == &steps => {}
            _ => return Err(size(format!("{} is not a directory", directory.display()))),
        }
    }
    let (found, fault) = files_of_steps(folder).map_err(size)?;
    if let Some(problem) = fault {
        return Err(size(problem));
    }
    let repositories = order.repositories.iter();
    let repositories: Vec<_> = repositories
        .map(|repository| (repository.name.as_str(), repository.writable))
        .collect();
    let repositories = (order.child_works == Some(true)).then_some(&repositories[..]);
    if let Some(problem) = written
        .then(|| contracts::result_fault(&result, &found, repositories))
        .flatten()
    {
        return Err((Fault::BadResult, problem));
    }
    let sent = &order.folder;
    let removed = sent
        .iter()
        .map(|file| &file.path)
        .filter(|path| path.starts_with(contracts::STEPS_PART) && !found.contains(path))
        .cloned()
        .collect();
    let sent: BTreeMap<&str, &[u8]> = sent
        .iter()
        .map(|file| (file.path.as_str(), file.content.as_slice()))
        .collect();
    let mut total = 0;
    let mut changed = Vec::new();
    for path in found {
        let content = read_regular(folder, &path, FILE_LIMIT)
            .map_err(|problem| size(format!("{path} {problem}")))?;
        total += content.len() as u64;
        if total > FOLDER_LIMIT {
            return Err(size(format!(
                "the files of steps hold more than the limit of {FOLDER_LIMIT} bytes a folder"
            )));
        }
        if sent.get(path.as_str()) != Some(&content.as_slice()) {
            changed.push(SentFile::new(path, content));
        }
    }
    Ok((result, changed, removed))
}

// A file by its path in a directory that a session writes. The session may still run and put a link in place of any
// part of the path, so none is followed.
pub fn read_regular(directory: &Path, path: &str, limit: u64) -> Result<Vec<u8>, String> {
    let mut parts: Vec<&str> = path.split('/').collect();
    let name = parts.pop().unwrap_or_default();
    let file = sessions::open_beneath(directory, &parts, name).map_err(|error| {
        match error.raw_os_error() {
            Some(_) => format!("cannot be opened as a regular file: {error}"),
            // opened, and of another kind
            None => "is not a regular file".into(),
        }
    })?;
    let mut content = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut content)
        .map_err(|error| error.to_string())?;
    if content.len() as u64 > limit {
        return Err(format!("holds more than the limit of {limit} bytes"));
    }
    Ok(content)
}

// The files of steps in the order of their names, and the first thing there that the work folder cannot keep. A link, a
// special file, a name that is not UTF-8 and a path over the limit are no file of it. The session may still run and put
// a link in place of a directory, so each is opened from the one above it, and it decides how deep the tree is, so the
// walk does not call itself.
pub fn files_of_steps(folder: &Path) -> Result<(Vec<String>, Option<String>), String> {
    let (mut found, mut fault) = (Vec::new(), None);
    // what is left to look at, the next one last, and whether it is a directory
    let mut left = vec![(STEPS.to_string(), true)];
    while let Some((path, directory)) = left.pop() {
        if !directory {
            found.push(path);
            continue;
        }
        let parts: Vec<&str> = path.split('/').collect();
        let listed = sessions::directory_beneath(folder, &parts)
            .and_then(|directory| entries(&directory)?.collect::<io::Result<Vec<_>>>());
        let mut listed = match listed {
            Ok(listed) => listed,
            // it is no directory any more
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(error) => return Err(contracts::escaped(&format!("{path}: {error}"))),
        };
        listed.sort_by_key(|entry| entry.file_name());
        let mut refuse = |problem: String| {
            fault.get_or_insert(problem);
        };
        let next = left.len();
        for entry in listed {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                refuse(format!("{path} holds a name that is not UTF-8"));
                continue;
            };
            if name.chars().any(char::is_control) {
                refuse(format!(
                    "{path} holds a name with a control character: {}",
                    contracts::escaped(name)
                ));
            }
            let path = format!("{path}/{name}");
            // the store is a Git repository: it keeps nothing of this name, and its Git would work inside it
            if name.eq_ignore_ascii_case(".git") {
                refuse(format!(
                    "{path} is named .git, which the work folder cannot keep"
                ));
            }
            let kind = entry
                .file_type()
                .map_err(|error| contracts::escaped(&format!("{path}: {error}")))?;
            if path.len() > PATH_LIMIT {
                let start: String = path.chars().take(100).collect();
                refuse(format!(
                    "the files of steps hold a path over the limit of {PATH_LIMIT} bytes, which begins with {start}"
                ));
            } else if kind.is_dir() || kind.is_file() {
                left.push((path, kind.is_dir()));
            } else {
                refuse(format!("{path} is not a regular file or a directory"));
            }
        }
        left[next..].reverse();
    }
    Ok((found, fault))
}

fn relative(path: &str) -> Result<&Path, String> {
    let relative = Path::new(path);
    let normal = relative
        .components()
        .all(|component| matches!(component, Component::Normal(_)));
    if normal && !path.is_empty() {
        Ok(relative)
    } else {
        Err(format!("refused the path `{path}`"))
    }
}

fn name(word: &str) -> Result<&str, String> {
    let single = relative(word)?.components().count() == 1;
    if single {
        Ok(word)
    } else {
        Err(format!("refused the name `{word}`"))
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::{OsStr, OsString};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc;

    use rustix::fs::{CWD, Mode, OFlags, RenameFlags};

    use super::*;

    // The state of a test in a process whose `mise` is a script: it makes `bin` first, as mise does, and ends once it
    // is let go. None where the test ran in such a process just now, or cannot run.
    fn with_mise(test: &str) -> Option<PathBuf> {
        if std::env::var_os("FACTORY_TEST_ONCE_MORE").is_some() {
            return Some(std::env::current_dir().unwrap());
        }
        if !sandbox::available() {
            eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
            return None;
        }
        let state = crate::tests::options(test).state;
        fs::create_dir_all(&state).unwrap();
        let script = r#"#!/bin/sh
mkdir -p "$MISE_DATA_DIR/installs/${3%@*}/${3#*@}/bin"
echo "$3" >> ran
for i in $(seq 500); do [ -e go ] && exit; sleep 0.02; done
exit 1
"#;
        crate::tests::program(&state, "mise", script);
        crate::tests::once_more(&state, &format!("session::tests::{test}"));
        fs::remove_dir_all(&state).unwrap();
        None
    }

    // waits until the `mise` of the state was asked for the first version
    fn wait_for_mise(state: &Path) {
        let installs = (0..500).any(|_| {
            thread::sleep(Duration::from_millis(20));
            state.join("ran").exists()
        });
        assert!(installs, "mise was not asked");
    }

    #[test]
    fn the_commit_identity_is_the_configured_one_in_the_form_in_which_git_writes_it() {
        let state = crate::tests::options("written-identity").state;
        if std::env::var_os("FACTORY_TEST_ONCE_MORE").is_none() {
            fs::create_dir_all(&state).unwrap();
            let test = "session::tests::the_commit_identity_is_the_configured_one_in_the_form_in_which_git_writes_it";
            crate::tests::once_more(&state, test);
            return fs::remove_dir_all(&state).unwrap();
        }
        let jan = Some(("Jan Kowalski".to_string(), "jan@example.org".to_string()));
        for (name, email, written) in [
            ("Jan Kowalski", "jan@example.org", &jan),
            ("Jan Kowalski", "<jan@example.org>", &jan),
            (r#"\"Jan Kowalski\","#, "jan@example.org", &jan),
            // nothing is left of it
            (r#"\",\""#, "jan@example.org", &None),
            ("Jan Kowalski", "<>", &None),
        ] {
            // the global configuration of this process
            let configured = format!("[user]\nname = {name}\nemail = {email}\n");
            fs::write("gitconfig", configured).unwrap();
            let read = identity(readiness::ANSWER).unwrap();
            assert_eq!(&read, written, "{name} {email}");
        }
    }

    #[test]
    fn an_install_holds_its_version_and_every_other_install_and_no_installed_version() {
        let test = "an_install_holds_its_version_and_every_other_install_and_no_installed_version";
        let Some(state) = with_mise(test) else {
            return;
        };
        fs::create_dir_all(state.join("toolchains/installs/node/1.0/bin")).unwrap();
        let (says, heard) = mpsc::channel();
        let ask = |list: &[&str]| {
            let list: Vec<_> = list.iter().map(|toolchain| toolchain.to_string()).collect();
            let (state, says) = (state.clone(), says.clone());
            thread::spawn(move || says.send(toolchains(&state, &list, &EngineWatch::default())));
        };
        let installed = |name: &str| {
            let place = state.join("toolchains/installs").join(name).join("1.0");
            (name.to_string(), place)
        };
        let soon = || heard.recv_timeout(Duration::from_secs(10)).unwrap();
        let ran = || fs::read_to_string(state.join("ran")).unwrap_or_default();

        ask(&["rust@1.0"]);
        wait_for_mise(&state);
        ask(&["node@1.0"]);
        assert_eq!(soon(), Ok(vec![installed("node")]));
        // the version whose `bin` is there already, and another one behind an installed one
        ask(&["rust@1.0"]);
        ask(&["node@1.0", "ripgrep@1.0"]);
        let early = heard.recv_timeout(Duration::from_millis(500));
        assert!(early.is_err(), "taken before it was installed: {early:?}");
        assert_eq!(ran(), "rust@1.0\n", "two installs ran at once");
        fs::write(state.join("go"), "").unwrap();
        // each work gets every toolchain of its list, in the order of the list
        let mut taken = [soon(), soon(), soon()].map(Result::unwrap);
        taken.sort();
        assert_eq!(
            taken.concat(),
            ["node", "ripgrep", "rust", "rust"].map(installed)
        );
        assert_eq!(ran(), "rust@1.0\nripgrep@1.0\n");
    }

    #[test]
    fn a_session_that_is_given_up_ends_its_install_and_begins_none_behind_another() {
        let test = "a_session_that_is_given_up_ends_its_install_and_begins_none_behind_another";
        let Some(state) = with_mise(test) else {
            return;
        };
        let options = Options {
            state: state.clone(),
            ..crate::tests::options(test)
        };
        let (engine, connection) = UnixStream::pair().unwrap();
        let watch = EngineWatch::start(&connection).unwrap();
        let (says, heard) = mpsc::channel();
        // the versions went missing after the preparation of the session
        let session = |toolchain: &str| {
            let mut order = crate::tests::session_order(serde_json::json!([]));
            order.toolchains = vec![toolchain.into()];
            says.send(match run_session(&options, &order, &watch) {
                Err(Failed::Other(told)) => told,
                _ => "it went past its installs".into(),
            })
        };
        let ends = thread::scope(|scope| {
            scope.spawn(|| session("node@1.0"));
            wait_for_mise(&state);
            scope.spawn(|| session("rust@1.0"));
            // long enough for it to come to the installs
            thread::sleep(Duration::from_millis(500));
            engine.shutdown(std::net::Shutdown::Both).unwrap();
            // mise ends by itself only later
            [(); 2].map(|()| heard.recv_timeout(Duration::from_secs(5)))
        });
        let mut told = ends.map(|end| end.expect("an install goes on"));
        told.sort();
        assert_eq!(
            told,
            [
                "the install of node@1.0 failed: ",
                "the install of rust@1.0 failed: the engine gave up its order"
            ]
        );
        assert_eq!(fs::read_to_string(state.join("ran")).unwrap(), "node@1.0\n");
    }

    #[test]
    fn an_order_that_is_given_up_waits_for_no_install_of_another_work() {
        let state = crate::tests::options("install-held").state;
        let data = state.join("toolchains");
        // the other work installs the same version, or another one
        for place in [data.join("installs/rust/1.0"), data] {
            let _installs = locks::lock(&place);
            let (engine, connection) = UnixStream::pair().unwrap();
            let watch = EngineWatch::start(&connection).unwrap();
            let (state, (says, heard)) = (state.clone(), mpsc::channel());
            thread::spawn(move || says.send(toolchains(&state, &["rust@1.0".into()], &watch)));
            let early = heard.recv_timeout(Duration::from_millis(200));
            assert!(early.is_err(), "it did not wait: {early:?}");
            drop(engine);
            let given_up = ("rust@1.0".into(), "the engine gave up its order".into());
            let told = heard.recv_timeout(Duration::from_secs(5));
            assert_eq!(told, Ok(Err(given_up)), "{}", place.display());
        }
    }

    #[test]
    fn a_session_finds_what_the_one_before_it_left_unless_that_was_of_another_filing() {
        if !sandbox::available() {
            eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
            return;
        }
        let mut options = crate::tests::options("left-here");
        if std::env::var_os("FACTORY_TEST_ONCE_MORE").is_none() {
            fs::create_dir_all(&options.state).unwrap();
            let name = "session::tests::a_session_finds_what_the_one_before_it_left_unless_that_was_of_another_filing";
            crate::tests::once_more(&options.state, name);
            return fs::remove_dir_all(&options.state).unwrap();
        }
        // no session starts without a mediator, and all before it is done
        options.roles = options.state.join("gone");
        let work = crate::tests::directory_of_w1(&options);
        let half = work.join("folder/steps/half.md");
        fs::create_dir_all(half.parent().unwrap()).unwrap();
        fs::write(&half, "half\n").unwrap();
        fs::write(work.join("prepared"), "Build 1\n").unwrap();
        fs::write(work.join("started"), "1").unwrap();
        let mut order = crate::tests::session_order(serde_json::json!([]));
        order.start = SessionStart::Fresh("the executor was lost".into());
        order.sessions = vec![1, 2];
        let told = |order: &RunSession| match run_session(&options, order, &EngineWatch::default())
        {
            Err(Failed::Other(told)) => told,
            Err(_) => "another failure".into(),
            Ok(report) => panic!("{report:?}"),
        };
        for file in ["started", "prepared"].map(|file| work.join(file)) {
            let mode = |mode| fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
            mode(0);
            let refused = format!(
                "cannot read {}: Permission denied (os error 13)",
                file.display()
            );
            assert_eq!(told(&order), refused);
            assert!(half.exists(), "{refused}");
            mode(0o644);
        }

        // the start of this session takes the place of the one before it, which is never cut on the disk
        let mut before = File::open(work.join("started")).unwrap();
        let no_mediator = told(&order);
        assert!(no_mediator.contains("No such file"), "{no_mediator}");
        assert_eq!(fs::read_to_string(work.join("started")).unwrap(), "2");
        assert_eq!(io::read_to_string(&mut before).unwrap(), "1");
        assert!(half.exists());

        // one that a loss of power emptied does not tell that no session was here
        fs::write(work.join("started"), "").unwrap();
        assert_eq!(told(&order), no_mediator);
        assert!(half.exists());

        order.filed_at = 2;
        assert_eq!(told(&order), no_mediator);
        assert_eq!(fs::read_to_string(work.join("filed")).unwrap(), "2");
        assert!(!half.exists());
        let works = fs::read_dir(options.state.join("works")).unwrap();
        let mut names = works.map(|entry| entry.unwrap().path());
        let aside = names.find(|path| *path != work).unwrap();
        assert!(aside.join("folder/steps/half.md").exists());
        fs::remove_dir_all(&options.state).unwrap();
    }

    #[test]
    fn a_session_given_up_between_two_clones_starts_no_harness_and_waits_for_no_mirror() {
        if !sandbox::available() {
            eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
            return;
        }
        let options = crate::tests::options("given-up-between");
        if std::env::var_os("FACTORY_TEST_ONCE_MORE").is_none() {
            fs::create_dir_all(&options.state).unwrap();
            let name = "session::tests::a_session_given_up_between_two_clones_starts_no_harness_and_waits_for_no_mirror";
            crate::tests::once_more(&options.state, name);
            return fs::remove_dir_all(&options.state).unwrap();
        }
        let api = crate::tests::mirror(&options);
        let web = api.with_file_name("web.git");
        std::os::unix::fs::symlink(&api, &web).unwrap();
        let start = repositories::base_head(&api, "main", options.git_limit);
        let start = start.unwrap().unwrap();
        let repositories = ["api", "web"].map(|name| {
            serde_json::json!({"name": name, "writable": true,
                "address": format!("github:owner/{name}"), "start": start, "commit": null})
        });
        let order = crate::tests::session_order(serde_json::json!(repositories));
        let (engine, connection) = UnixStream::pair().unwrap();
        let watch = EngineWatch::start(&connection).unwrap();
        let work = options.state.join("works/w1");
        // another order refreshes the mirror of web, and does so for as long as this test runs
        let _refreshed = locks::lock(&web);
        let (says, heard) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(|| says.send(run(&options, &order, &watch)).unwrap());
            let cloned = (0..500).any(|_| {
                thread::sleep(Duration::from_millis(20));
                work.join("repositories/api/notes.md").exists()
            });
            assert!(cloned, "api was not cloned");
            let early = heard.recv_timeout(Duration::from_millis(200));
            assert!(early.is_err(), "it did not wait for web: {early:?}");
            engine.shutdown(std::net::Shutdown::Write).unwrap();
            let report = heard.recv_timeout(Duration::from_secs(5));
            // the thread ends also where it waits on
            if report.is_err() {
                std::process::exit(1);
            }
            let given_up = SessionReport::Unfinished {
                reason: GIVEN_UP.into(),
                known: true,
                cause: None,
                usage: SessionUsage::default(),
            };
            assert_eq!(report, Ok(given_up));
        });
        // the next session of the step prepares its files as a first one
        for file in ["prepared", STARTED, "session/first-message.md"] {
            assert!(!work.join(file).exists(), "{file}");
        }

        // a clone that a fresh start keeps is good without the heads of the mirror that it did not wait for
        let mut order = order;
        order.repositories.truncate(1);
        let (_engine, connection) = UnixStream::pair().unwrap();
        run(&options, &order, &EngineWatch::start(&connection).unwrap());
        let launched = work.join("session/run");
        assert!(launched.exists(), "no session was launched");
        fs::remove_dir_all(&launched).unwrap();
        order.start = SessionStart::Fresh("it was killed".into());
        order.sessions.push(2);
        let refreshed = locks::lock(&api);
        let (engine, connection) = UnixStream::pair().unwrap();
        let watch = EngineWatch::start(&connection).unwrap();
        let report = thread::scope(|scope| {
            let session = scope.spawn(|| run(&options, &order, &watch));
            thread::sleep(Duration::from_millis(500));
            assert!(!session.is_finished(), "it did not wait for api");
            engine.shutdown(std::net::Shutdown::Write).unwrap();
            session.join().unwrap()
        });
        let given_up = |report| matches!(report, SessionReport::Unfinished { reason, .. } if reason == GIVEN_UP);
        assert!(
            given_up(report) && !launched.exists(),
            "a session was launched"
        );

        // nor does one wait for a Git that is held up in its clone
        drop(refreshed);
        order.sessions.push(3);
        let held = crate::tests::hold_git(&work.join("repositories/api"));
        let (engine, connection) = UnixStream::pair().unwrap();
        let watch = EngineWatch::start(&connection).unwrap();
        let report = thread::scope(|scope| {
            scope.spawn(|| says.send(run(&options, &order, &watch)).unwrap());
            let git = held();
            engine.shutdown(std::net::Shutdown::Write).unwrap();
            let report = heard.recv_timeout(Duration::from_secs(5));
            // a Git that still waits goes on, and the thread ends
            drop(git);
            report
        });
        let report = report.expect("it waited for Git");
        assert!(
            given_up(report) && !launched.exists(),
            "a session was launched"
        );
        fs::remove_dir_all(&options.state).unwrap();
    }

    #[test]
    fn a_clone_reads_its_mirror_alone_and_its_checkout_holds_no_mirror() {
        if !sandbox::available() {
            eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
            return;
        }
        let options = crate::tests::options("clone-lock");
        let mirror = crate::tests::mirror(&options);
        let start = repositories::base_head(&mirror, "main", options.git_limit)
            .unwrap()
            .unwrap();
        let order =
            crate::tests::session_order(serde_json::json!([{"name": "api", "writable": true,
            "address": "github:owner/api", "start": start, "commit": null}]));
        let places = options.state.join("works/w1/repositories");
        let clone = places.join("api");
        let prepare =
            || prepare_clones(&options, &order, &places, false, &EngineWatch::default()).is_ok();
        thread::scope(|scope| {
            let let_go = crate::tests::hold_next_git(&mirror);
            let first = scope.spawn(prepare);
            let (beside_the_clone, _) = let_go();
            assert!(first.join().unwrap());
            assert!(!beside_the_clone, "a mirror was entered during a clone");

            // a session leaves a clone that holds up its next checkout until the test lets it go, and ends by itself
            // where the test failed before that
            let git = clone.join(".git");
            let held = "touch .git/held; for i in $(seq 400); do [ -e .git/go ] && break; sleep 0.05; done; cat";
            let config = fs::read_to_string(git.join("config")).unwrap();
            let config = format!(
                "{config}[core]\n\tattributesFile = /factory/clone/.git/holds\n[filter \"held\"]\n\tsmudge = \"{held}\"\n"
            );
            fs::write(git.join("config"), config).unwrap();
            fs::write(git.join("holds"), "*.md filter=held\n").unwrap();
            fs::remove_file(clone.join("notes.md")).unwrap();

            let let_go = crate::tests::hold_next_git(&mirror);
            let second = scope.spawn(prepare);
            let (beside_the_fetch, entered) = let_go();
            let checked_out = (0..500).any(|_| {
                thread::sleep(Duration::from_millis(20));
                git.join("held").exists()
            });
            let beside_the_checkout = entered.recv_timeout(Duration::from_secs(5)).is_ok();
            fs::write(git.join("go"), "").unwrap();
            assert!(second.join().unwrap() && checked_out);
            assert!(
                !beside_the_fetch,
                "another order entered a mirror while a clone fetched from it"
            );
            assert!(
                beside_the_checkout,
                "the checkout of one work held the mirror"
            );
        });
        fs::remove_dir_all(&options.state).unwrap();
    }

    #[test]
    fn a_git_that_waits_for_good_holds_the_mirror_for_one_limit_and_leaves_nothing_that_passes_for_a_clone()
     {
        if !sandbox::available() {
            eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
            return;
        }
        let options = crate::tests::options("git-limit");
        let mirror = crate::tests::mirror(&options);
        let start = repositories::base_head(&mirror, "main", options.git_limit);
        let start = start.unwrap().unwrap();
        let order =
            crate::tests::session_order(serde_json::json!([{"name": "api", "writable": true,
            "address": "github:owner/api", "start": start, "commit": null}]));
        let places = options.state.join("works/w1/repositories");
        let passes =
            || prepare_clones(&options, &order, &places, false, &EngineWatch::default()).unwrap();
        let short = Options {
            state: options.state.clone(),
            // a clone is made within it too, on a machine under load
            git_limit: Duration::from_secs(3),
            ..crate::tests::options("git-limit-short")
        };
        // only the first Git in the repository waits, so a second one after its limit would pass
        let held = |repository: &Path| {
            let first = thread::spawn(crate::tests::hold_git(repository));
            let prepared = prepare_clones(&short, &order, &places, false, &EngineWatch::default());
            drop(first.join().unwrap());
            prepared
        };

        let Err(Failed::Other(told)) = held(&mirror) else {
            panic!("the preparation went past a Git that waits for good");
        };
        let ended = "repository api: /usr/bin/git ran for 3 s and was ended by force";
        assert_eq!(told, ended);
        let api = places.join("api");
        assert!(!api.exists(), "a making ended by force passes for a clone");
        passes();
        // a session leaves such a configuration in its clone, which is made anew with no second Git in it
        let left = api.join(".git/left");
        fs::write(&left, "").unwrap();
        assert!(held(&api).is_ok());
        assert!(!left.exists(), "Git ran again where it had waited for good");
        fs::remove_dir_all(&options.state).unwrap();
    }

    #[test]
    fn a_clone_takes_a_branch_below_the_name_of_one_that_is_gone() {
        if !sandbox::available() {
            eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
            return;
        }
        let options = crate::tests::options("branch-below");
        let mirror = crate::tests::mirror(&options);
        let start = repositories::base_head(&mirror, "main", options.git_limit);
        let start = start.unwrap().unwrap();
        let order =
            crate::tests::session_order(serde_json::json!([{"name": "api", "writable": true,
            "address": "github:owner/api", "start": start, "commit": null}]));
        let places = options.state.join("works/w1/repositories");
        let prepare =
            || prepare_clones(&options, &order, &places, false, &EngineWatch::default()).unwrap();
        let release = mirror.join(".git/refs/heads/release");
        fs::write(&release, &start).unwrap();
        prepare();
        // the hosting has `release/1.0` in place of `release` since
        fs::remove_file(&release).unwrap();
        fs::create_dir(&release).unwrap();
        fs::write(release.join("1.0"), &start).unwrap();
        // and the end of a session killed a Git that wrote the packed references anew
        let git = places.join("api/.git");
        fs::write(git.join("packed-refs.new"), "").unwrap();
        fs::write(git.join("kept"), "").unwrap();
        prepare();
        assert!(git.join("kept").exists(), "the clone was made anew");
        let taken = fs::read_to_string(git.join("refs/remotes/origin/release/1.0")).unwrap();
        assert_eq!(taken.trim(), start);
        fs::remove_dir_all(&options.state).unwrap();
    }

    #[test]
    fn a_clone_that_git_fails_in_is_made_anew_with_the_recorded_commit_and_not_before_that_is_found()
     {
        if !sandbox::available() {
            eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
            return;
        }
        use crate::tests::shell;
        let options = crate::tests::options("broken-clone");
        let mirror = crate::tests::mirror(&options);
        let start = shell(&mirror, "git rev-parse HEAD").trim().to_string();
        let mut order =
            crate::tests::session_order(serde_json::json!([{"name": "api", "writable": true,
            "address": "github:owner/api", "start": start, "commit": null}]));
        let work = options.state.join("works/w1");
        let (api, verification) = (
            work.join("repositories/api"),
            work.join("verification/api.git"),
        );
        let prepare = |order: &RunSession, kept| {
            prepare_clones(
                &options,
                order,
                &work.join("repositories"),
                kept,
                &EngineWatch::default(),
            )
        };
        let commit = |content: &str| {
            fs::write(api.join("notes.md"), content).unwrap();
            shell(
                &api,
                "git commit --quiet --all --message built; git rev-parse HEAD",
            )
            .trim()
            .to_string()
        };
        // a session commits and hands over, so the verification repository holds a commit that the mirror does not
        let clones = prepare(&order, false).unwrap();
        commit("half built\n");
        let built = commit("built\n");
        let handed = clones[0].clone.handed_back(&order.branch, &start);
        assert_eq!(handed.unwrap(), Handed::Descends(built.clone()));
        order.repositories[0].commit = Some(built.clone());
        // the base moves on, and each next session merges it
        shell(
            &mirror,
            "for moved in one two; do echo $moved > moved.md; git add moved.md; git commit --quiet --message $moved; done",
        );
        let is_put_back = |broken: &str| {
            let state =
                "git status --porcelain --branch --ignored; git rev-parse HEAD; cat notes.md";
            let put_back = format!("## factory/main/w1\n{built}\nbuilt\n");
            assert_eq!(shell(&api, state), put_back, "{broken}");
        };

        let left_by_a_session = [
            "rm -rf .git",
            "rm -rf .git; git init --quiet",
            "git config core.bare true",
            "git config core.worktree /factory/repositories/api",
            "echo '[core' >> .git/config",
            "echo '*.md filter=x' > .git/x; git config core.attributesFile /factory/clone/.git/x; git config filter.x.required true; git config filter.x.smudge false; rm notes.md",
            "mv .git moved; echo 'gitdir: /factory/repositories/api/moved' > .git",
            "mv .git ../outside; ln -s ../outside .git",
            "git checkout --quiet --detach; git worktree add --quiet elsewhere factory/main/w1",
            // cut at a commit of the work, which the mirror does not hold
            "git fetch --quiet --depth=1 file://$PWD factory/main/w1; git reflog expire --expire=now --all; git gc --quiet --prune=now",
        ];
        let empty = "find . -type f -exec chmod u+w {} + -exec truncate --size 0 {} +";
        let empty_tree = |commit: &str| {
            format!(
                "tree=.git/objects/$(git rev-parse {commit}^{{tree}} | sed 's,^..,&/,'); chmod u+w $tree; : > $tree"
            )
        };
        let left_by_a_loss_of_power = [
            "cd .git; : > HEAD; : > index".to_string(),
            ": > .git/refs/heads/factory/main/w1".to_string(),
            format!("cd .git/objects; {empty}"),
            // in the history behind the recorded commit, which a checkout does not read
            empty_tree(&start),
            // and in that of the base, which the next session merges
            empty_tree("origin/main~1"),
        ];
        for broken in left_by_a_session
            .map(String::from)
            .iter()
            .chain(&left_by_a_loss_of_power)
        {
            shell(&api, &format!("echo left > left.txt; {broken}"));
            // Git syncs the objects of the verification repository alone, so the same loss may empty the rest of it
            fs::write(verification.join("HEAD"), "").unwrap();
            let clones =
                prepare(&order, false).unwrap_or_else(|error| panic!("{broken}: {error:?}"));
            is_put_back(broken);
            let merged = shell(
                &api,
                "git merge --quiet --no-edit origin/main; git rev-parse HEAD",
            );
            let handed = clones[0].clone.handed_back(&order.branch, &start);
            let whole = Handed::Descends(merged.trim().to_string());
            assert_eq!(handed.unwrap(), whole, "{broken}");
            shell(&api, &format!("git reset --quiet --hard {built}"));
        }
        let outside = work.join("repositories/outside/HEAD");
        assert!(outside.exists(), "a link out of the clone was followed");

        // a clone that is to be kept stays as the session left it, also around a new repository where it holds none
        shell(&api, "echo left > left.txt; git config core.bare true");
        prepare(&order, true).unwrap();
        assert!(api.join("left.txt").exists());
        shell(&api, "rm -rf .git; chmod a-w .");
        prepare(&order, true).unwrap();
        let state = "git status --porcelain --branch; git rev-parse HEAD";
        let kept = format!("## factory/main/w1\n?? left.txt\n{built}\n");
        assert_eq!(shell(&api, state), kept);
        // a session can take away all that is in the directory of its clone, and another executor has no directory
        for gone in ["find . -mindepth 1 -delete", "rm -rf ../api"] {
            shell(&api, gone);
            prepare(&order, true).unwrap();
            is_put_back(gone);
        }

        // a commit that nothing but the clone holds leaves both where they are
        let alone = commit("alone\n");
        order.repositories[0].commit = Some(alone.clone());
        shell(&api, "git config core.bare true");
        let Err(Failed::Other(told)) = prepare(&order, false) else {
            panic!("a clone was taken without its recorded commit");
        };
        for part in [
            "fatal: this operation must be run in a work tree".to_string(),
            format!(
                "neither the mirror nor the verification repository gave the recorded commit {alone}"
            ),
        ] {
            assert!(told.contains(&part), "{part} in {told}");
        }
        shell(&api, &format!("git cat-file -e {alone}"));
        shell(&verification, &format!("git cat-file -e {built}"));
        fs::remove_dir_all(&options.state).unwrap();
    }

    // The clones of api and web in w1 as the preparation makes them, with an order that writes to both and asks for the
    // same start commit of both, and what checks the commits that the sessions leave in them.
    struct Two {
        options: Options,
        order: RunSession,
        places: PathBuf,
        start: String,
    }

    impl Two {
        fn new(name: &str) -> Option<Two> {
            if !sandbox::available() {
                eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
                return None;
            }
            use crate::tests::shell;
            let options = crate::tests::options(name);
            let mirror = crate::tests::mirror(&options);
            shell(
                &mirror,
                "echo cache/ > .gitignore; git add --all; git commit --quiet --message rules; git clone --quiet --bare . ../web.git",
            );
            let start = shell(&mirror, "git rev-parse HEAD").trim().to_string();
            let repositories = ["api", "web"].map(|name| {
                serde_json::json!({"name": name, "writable": true,
                    "address": format!("github:owner/{name}"), "start": start, "commit": null})
            });
            Some(Two {
                order: crate::tests::session_order(repositories.as_slice().into()),
                places: options.state.join("works/w1/repositories"),
                options,
                start,
            })
        }

        fn prepare(&self, kept: bool) -> Vec<HeldClone> {
            let engine = EngineWatch::default();
            prepare_clones(&self.options, &self.order, &self.places, kept, &engine).unwrap()
        }

        fn shell(&self, repository: &str, command: &str) -> String {
            let told = crate::tests::shell(&self.places.join(repository), command);
            told.trim().to_string()
        }

        // the commits that pass, or the kind and the text of the remark
        fn checked(&self, clones: &[HeldClone]) -> Result<Vec<String>, (Fault, String)> {
            let identity = ("test".to_string(), "test@localhost".to_string());
            match commits(&self.order, clones, &identity, || false).unwrap() {
                Commits::Descending(commits) => {
                    Ok(commits.into_iter().map(|commit| commit.commit).collect())
                }
                Commits::Refused(refused) => Err(refused),
            }
        }
    }

    #[test]
    fn one_remark_names_every_repository_at_fault_and_a_refused_history_comes_before_an_identity() {
        let Some(two) = Two::new("faults") else {
            return;
        };
        let clones = two.prepare(false);
        let rewrite = "git commit --quiet --amend --message rewritten";
        let foreign = "git commit --quiet --allow-empty --message foreign --author 'other <other@localhost>'; git rev-parse HEAD";
        let start = &two.start;
        let descends = |name: &str| {
            format!(
                "repository {name}: the branch factory/main/w1 does not descend from commit {start}"
            )
        };
        let made = |name: &str, commit: &str| {
            format!(
                "repository {name}: commit {commit} has the author other <other@localhost> and the committer test <test@localhost>, and a session commits only as test <test@localhost>"
            )
        };
        for name in ["api", "web"] {
            two.shell(name, rewrite);
        }
        let both = format!("{};\n{}", descends("api"), descends("web"));
        assert_eq!(two.checked(&clones), Err((Fault::History, both)));

        let to_start = format!("git reset --quiet --hard {start}; {foreign}");
        let api = two.shell("api", &to_start);
        assert_eq!(
            two.checked(&clones),
            Err((Fault::History, descends("web"))),
            "the first repository has a fault of the later kind"
        );
        let web = two.shell("web", &to_start);
        let both = format!("{};\n{}", made("api", &api), made("web", &web));
        assert_eq!(two.checked(&clones), Err((Fault::Identity, both)));
        two.shell("api", &format!("git reset --quiet --hard {start}"));
        let one = Err((Fault::Identity, made("web", &web)));
        assert_eq!(two.checked(&clones), one);
        fs::remove_dir_all(&two.options.state).unwrap();
    }

    #[test]
    fn of_the_clones_that_are_kept_one_that_changes_its_mode_is_put_back_and_no_other() {
        let Some(mut two) = Two::new("modes") else {
            return;
        };
        let state = "git status --porcelain --branch --ignored; git rev-parse HEAD; git branch --list 'factory/*'";
        let start = two.start.clone();
        let on_the_branch = format!("## factory/main/w1\n{start}\n* factory/main/w1");
        let only_read = format!("## HEAD (no branch)\n!! cache/\n{start}");
        two.order.repositories[1].writable = false;
        two.prepare(false);
        let api = two.shell(
            "api",
            "git commit --quiet --allow-empty --message built; echo left > left.txt; mkdir cache; echo kept > cache/kept; git rev-parse HEAD",
        );
        let left = format!("## factory/main/w1\n?? left.txt\n!! cache/\n{api}\n* factory/main/w1");

        two.order.repositories[1].writable = true;
        two.prepare(true);
        assert_eq!(two.shell("web", state), on_the_branch);
        assert_eq!(two.shell("api", state), left);
        // also where Git cannot be asked, since the session took the search permission from the clone
        let search = |mode| {
            let api = two.places.join("api");
            fs::set_permissions(api, fs::Permissions::from_mode(mode)).unwrap();
        };
        search(0o644);
        two.prepare(true);
        search(0o755);
        assert_eq!(two.shell("api", state), left);
        // what a session leaves in it from now on stays, also on no branch
        two.shell("web", "git checkout --quiet --detach; echo left > left.txt");
        two.prepare(true);
        let detached = format!("## HEAD (no branch)\n?? left.txt\n{start}\nfactory/main/w1");
        assert_eq!(two.shell("web", state).replace("  ", ""), detached);
        // and where the branch of the work is missing: on a branch of its own, or once a commit is recorded
        two.shell(
            "web",
            "git checkout --quiet factory/main/w1; git branch --move mine",
        );
        two.order.repositories[0].commit = Some(api.clone());
        two.shell(
            "api",
            "git checkout --quiet --detach; git branch --quiet -D factory/main/w1",
        );
        two.prepare(true);
        assert_eq!(
            two.shell("web", state),
            format!("## mine\n?? left.txt\n{start}")
        );
        let detached = format!("## HEAD (no branch)\n?? left.txt\n!! cache/\n{api}");
        assert_eq!(two.shell("api", state), detached);

        two.order.repositories[0].writable = false;
        two.prepare(true);
        assert_eq!(two.shell("api", state), only_read);
        // a clone in which Git runs no more holds no session
        two.shell("web", "echo '[core' >> .git/config");
        two.prepare(true);
        assert!(two.places.join("web/left.txt").exists());
        fs::remove_dir_all(&two.options.state).unwrap();
    }

    #[test]
    fn a_recorded_commit_that_the_verification_repository_alone_holds_reaches_the_clone_as_it_is() {
        let Some(mut two) = Two::new("lacks-commit") else {
            return;
        };
        let start = two.start.clone();
        let clones = two.prepare(false);
        let built = two.shell(
            "api",
            "mkdir cache; echo kept > cache/kept; echo built > notes.md; git commit --quiet --all --message built; git rev-parse HEAD",
        );
        assert_eq!(two.checked(&clones), Ok(vec![built.clone(), start.clone()]));
        two.order.repositories[0].commit = Some(built.clone());
        for (kept, head) in [(true, &start), (false, &built)] {
            // as where another work made the commit
            two.shell(
                "api",
                &format!(
                    "git reset --quiet --hard {start}; git reflog expire --expire=now --all; git gc --quiet --prune=now; ! git cat-file -e {built}; touch .git/kept"
                ),
            );
            two.prepare(kept);
            let told = two.shell(
                "api",
                &format!(
                    "git cat-file -e {built}; git rev-parse HEAD; cat cache/kept; ls .git/kept"
                ),
            );
            // the last one goes with the Git directory where the clone is made anew
            assert_eq!(told, format!("{head}\nkept\n.git/kept"), "kept: {kept}");
        }
        fs::remove_dir_all(&two.options.state).unwrap();
    }

    // a session that its harness cut for the cause, with the errors of its stops in reverse; a stop with none ends it
    struct Stopping(sessions::Cause, Vec<io::Error>);

    const LIMIT: sessions::Cause = sessions::Cause::Limit {
        resets_at: Some(1_788_000_000),
    };

    // each cause for which a harness cuts its session, and the same in the report
    const SIGNS: [(sessions::Cause, SessionCause); 2] = [
        (
            LIMIT,
            SessionCause::Limit {
                resets_at: Some(1_788_000_000),
            },
        ),
        (sessions::Cause::Login, SessionCause::Login),
    ];

    fn unresolved() -> io::Error {
        io::Error::other(sandbox::Unresolved { namespace: 7 })
    }

    fn cut_by(cause: sessions::Cause) -> io::Error {
        io::Error::other(sessions::Cut {
            reason: "Fake says so\u{1b}".into(),
            cause,
        })
    }

    impl HarnessSession for Stopping {
        fn observe(&mut self) -> io::Result<Observation> {
            Err(cut_by(self.0))
        }

        fn remark(&mut self, _: &str) -> io::Result<()> {
            unreachable!()
        }

        fn stop(&mut self) -> io::Result<Observation> {
            match self.1.pop() {
                Some(error) => Err(error),
                None => Ok(Observation::Exited(Exit::Code(0))),
            }
        }

        fn usage(&mut self) -> Usage {
            Usage {
                tokens: Some(1500),
                ..Usage::default()
            }
        }

        fn killer(&self) -> Killer {
            unreachable!()
        }
    }

    #[test]
    fn an_error_ends_a_session_unfinished_with_its_usage_unless_its_end_is_not_confirmed() {
        let error = || Failed::Other("the session: no valid UTF-8".into());
        assert!(matches!(
            stopped(error(), &mut Stopping(LIMIT, vec![])),
            Ok(SessionReport::Unfinished { reason, known: true, cause: None, usage })
                if reason == "the session: no valid UTF-8" && usage.tokens == Some(1500)
        ));
        assert!(matches!(
            stopped(error(), &mut Stopping(LIMIT, vec![unresolved()])),
            Err(Failed::Unresolved(description))
                if description == "the session: unresolved execution: processes of pid namespace 7 are still alive"
        ));
        let earlier = Failed::Unresolved("the session: unresolved execution".into());
        assert!(matches!(
            stopped(earlier, &mut Stopping(LIMIT, vec![])),
            Err(Failed::Unresolved(_))
        ));
        let not_ready = Failed::NotReady(Role::Mediator, "the network mediator".into());
        assert!(matches!(
            stopped(not_ready, &mut Stopping(LIMIT, vec![])),
            Err(Failed::NotReady(Role::Mediator, _))
        ));
    }

    #[test]
    fn a_harness_that_cuts_its_start_is_told_by_its_own_reason_and_its_cause_with_the_usage() {
        for (sign, told) in SIGNS {
            let error = failed("cannot start Fake", cut_by(sign));
            assert!(matches!(
                stopped(error, &mut Stopping(sign, vec![])),
                Ok(SessionReport::Unfinished { reason, known: true, cause: Some(cause), usage })
                    if reason == "Fake says so\\u{1b}" && cause == told && usage.tokens == Some(1500)
            ));
        }
    }

    #[test]
    fn a_login_gone_after_the_preparation_ends_the_session_by_its_cause_with_unknown_usage() {
        let mut options = crate::tests::options("login-gone");
        let home = options.state.join("home");
        options.owner_home = Some(home.clone());
        crate::programs::name(&options, CLAUDE_CODE, "/usr/bin/true").unwrap();
        let mut order = crate::tests::session_order(serde_json::json!([]));
        order.harness = CLAUDE_CODE.into();
        assert_eq!(
            run(&options, &order, &EngineWatch::default()),
            SessionReport::Unfinished {
                reason: format!(
                    "Claude Code has no login at {} on this machine: log in with Claude Code itself",
                    home.join(sessions::CLAUDE_CODE_LOGIN).display()
                ),
                known: true,
                cause: Some(SessionCause::Login),
                usage: SessionUsage::default(),
            }
        );
        fs::remove_dir_all(&options.state).unwrap();
    }

    // of a session with an empty work folder and no result yet
    fn layout(root: &Path) -> Layout {
        let _ = fs::remove_dir_all(root);
        let at = |place: &str| root.join(place);
        let layout = Layout {
            folder: at("folder"),
            inputs: at("inputs"),
            result: at("result"),
            result_file: at("result/result.json"),
            repositories: at("repositories"),
            home: at("home"),
            cache: at("cache"),
            runtime: at("run"),
            login: at("login"),
            skills: at("skills"),
        };
        for directory in [&layout.folder, &layout.result] {
            fs::create_dir_all(directory).unwrap();
        }
        layout
    }

    #[test]
    fn the_folder_of_each_other_work_is_named_once_and_gone_from_the_next_session_without_it() {
        let root = std::env::temp_dir().join(format!("session-inputs-{}", std::process::id()));
        let inputs = root.join("inputs");
        let file = |path: &str| SentFile::new(path.into(), path.as_bytes().to_vec());
        let mut order = crate::tests::session_order(serde_json::json!([]));
        order.instructions = vec![file("api.md")];
        order.earlier = vec![file("factory/request.md"), file("steps/plan.md")];
        let told = |inputs: &Path, order: &RunSession| -> Vec<String> {
            let named = write_inputs(inputs, order).unwrap();
            let told = named.iter();
            told.map(|(path, kind)| format!("{} ({kind})", path.display()))
                .collect()
        };
        let own = [
            "/factory/inputs/standing-answers.md (standing answers)",
            "/factory/inputs/instructions/api.md (project instructions)",
            "/factory/inputs/earlier/factory/request.md (earlier work)",
            "/factory/inputs/earlier/steps/plan.md (earlier work)",
        ];
        order.parent = Some(vec![file("factory/request.md"), file("steps/audit.md")]);
        order.children = Some(vec![
            file("w2/factory/request.md"),
            file("w2/steps/fix.md"),
            file("w10/factory/request.md"),
        ]);
        let others = [
            "/factory/inputs/parent (parent work)",
            "/factory/inputs/children/w2 (child work)",
            "/factory/inputs/children/w10 (child work)",
        ];
        assert_eq!(told(&inputs, &order), [&own[..], &others].concat());
        for path in ["parent/steps/audit.md", "children/w2/steps/fix.md"] {
            let (_, sent) = path.split_once('/').unwrap();
            assert_eq!(fs::read_to_string(inputs.join(path)).unwrap(), sent);
        }

        (order.parent, order.children) = (None, None);
        assert_eq!(told(&inputs, &order), own);
        assert!(!inputs.join("parent").exists() && !inputs.join("children").exists());
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(factory_kind("factory/children.md"), "list of child works");
    }

    #[test]
    fn a_turn_that_goes_on_sends_its_running_total_and_ends_nothing() {
        // what the session is still to tell, the last first
        struct Telling(Vec<Observation>);

        impl HarnessSession for Telling {
            fn observe(&mut self) -> io::Result<Observation> {
                Ok(self.0.pop().unwrap())
            }

            fn remark(&mut self, _: &str) -> io::Result<()> {
                unreachable!()
            }

            fn stop(&mut self) -> io::Result<Observation> {
                Ok(Observation::Exited(Exit::Code(0)))
            }

            // another total each time
            fn usage(&mut self) -> Usage {
                Usage {
                    tokens: Some(self.0.len() as u64),
                    ..Usage::default()
                }
            }

            fn killer(&self) -> Killer {
                unreachable!()
            }
        }

        let root = std::env::temp_dir().join(format!("session-works-{}", std::process::id()));
        let layout = layout(&root);
        // it writes its result before it has done all its work
        fs::write(&layout.result_file, r#"{"verdict":"passed"}"#).unwrap();
        let (engine, connection) = UnixStream::pair().unwrap();
        let mut session = Telling(vec![Observation::TurnEnded, Observation::Working]);
        let report = Supervised {
            session: &mut session,
            order: &crate::tests::session_order(serde_json::json!([])),
            layout: &layout,
            clones: &[],
            identity: &("test".into(), "test@localhost".into()),
            engine: &EngineWatch::start(&connection).unwrap(),
        }
        .run();
        assert!(matches!(report, Ok(SessionReport::HandedOver { .. })));
        assert_eq!(session.0, [], "it was ended in the middle of its turn");
        let told: SessionReport =
            contracts::receive_message(&contracts::MACHINE, &mut io::BufReader::new(engine))
                .unwrap();
        let first = SessionReport::Progress { tokens: 1 };
        assert_eq!(told, first, "the total was told only as the turn ended");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_session_its_harness_cut_ends_by_its_cause_unless_its_result_can_be_handed_over() {
        let root = std::env::temp_dir().join(format!("session-cut-{}", std::process::id()));
        let layout = layout(&root);
        let at = |place: &str| root.join(place);
        let api = at("repositories/api");
        let api = [HeldClone {
            name: "api".into(),
            writable: true,
            merged: false,
            start: "0".repeat(40),
            clone: WorkClone::at(&at("mirror"), &api, sessions::SILENCE).unwrap(),
        }];
        // a file in the place where the executor checks the commits of api, so the check itself fails
        fs::write(at("verification"), "").unwrap();
        let order = crate::tests::session_order(serde_json::json!([]));
        let ended = |sign, clones: &[HeldClone], stops| {
            Supervised {
                session: &mut Stopping(sign, stops),
                order: &order,
                layout: &layout,
                clones,
                identity: &("test".into(), "test@localhost".into()),
                engine: &EngineWatch::default(),
            }
            .run()
        };
        for (sign, told) in SIGNS {
            let by_its_cause = |report| {
                matches!(
                    report,
                    Ok(SessionReport::Unfinished { reason, known: true, cause: Some(cause), usage })
                        if reason == "Fake says so\\u{1b}" && cause == told && usage.tokens == Some(1500)
                )
            };

            assert!(by_its_cause(ended(sign, &[], vec![])), "it left no result");
            fs::write(&layout.result_file, r#"{"verdict":"passed"}"#).unwrap();
            assert!(matches!(
                ended(sign, &[], vec![]),
                Ok(SessionReport::HandedOver { .. })
            ));
            assert!(
                by_its_cause(ended(sign, &api, vec![])),
                "a check that failed hid {told:?}"
            );
            // an end that is not confirmed is told before the cause, also where the first stop failed for another reason
            let unreadable = io::Error::other("cannot read /proc");
            for stops in [vec![unresolved()], vec![unresolved(), unreadable]] {
                assert!(matches!(
                    ended(sign, &[], stops),
                    Err(Failed::Unresolved(_))
                ));
            }
            fs::remove_file(&layout.result_file).unwrap();
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_killed_harness_is_told_by_its_signal_and_the_escaped_end_of_its_log() {
        assert_eq!(killed_by(9, None), "SIGKILL");
        assert_eq!(
            killed_by(40, None),
            "signal: 40",
            "a signal with no name is told by its number"
        );

        let log = std::env::temp_dir().join(format!("killed-{}.log", std::process::id()));
        let _ = fs::remove_file(&log);
        assert_eq!(
            killed_by(9, Some(&log)),
            "SIGKILL",
            "a log that is gone holds up no stop"
        );
        fs::write(&log, "\n").unwrap();
        assert_eq!(killed_by(15, Some(&log)), "SIGTERM");
        fs::write(
            &log,
            format!("{}\u{1b}[31mout\nof memory\n", "é".repeat(5_000)),
        )
        .unwrap();
        // 18 of the 300 characters are the last words, and the newline that ends the log is none of them
        assert_eq!(
            killed_by(9, Some(&log)),
            format!(
                "SIGKILL: {}\\u{{1b}}[31mout\\u{{a}}of memory",
                "é".repeat(282)
            )
        );
        fs::remove_file(&log).unwrap();
    }

    #[test]
    fn a_tree_deeper_than_any_path_is_refused_in_steps_and_mended_and_removed_elsewhere() {
        if std::env::var_os("FACTORY_TEST_DEEP_TREE").is_none() {
            // this test once more, in a process that may open few files at once
            let name = "session::tests::a_tree_deeper_than_any_path_is_refused_in_steps_and_mended_and_removed_elsewhere";
            let child = Command::new("sh")
                .args(["-c", "ulimit -n 64 && exec \"$0\" --exact \"$1\""])
                .arg(std::env::current_exe().unwrap())
                .arg(name)
                .env("FACTORY_TEST_DEEP_TREE", "")
                .output()
                .unwrap();
            let told = String::from_utf8_lossy(&child.stdout);
            assert!(told.contains("test result: ok. 1 passed"), "{told}");
            return;
        }
        let root = std::env::temp_dir().join(format!("deep-tree-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let steps = root.join(STEPS);
        fs::create_dir_all(&steps).unwrap();
        fs::write(steps.join("plan.md"), "").unwrap();
        // made by relative names, as a session can, and too deep for the stack of a walk that calls itself
        let flags = OFlags::DIRECTORY | OFlags::CLOEXEC;
        let mut last = rustix::fs::open(&steps, flags, Mode::empty()).unwrap();
        for _ in 0..20_000 {
            rustix::fs::mkdirat(&last, "d", Mode::RWXU).unwrap();
            last = rustix::fs::openat(&last, "d", flags, Mode::empty()).unwrap();
        }
        rustix::fs::fchmod(&last, Mode::RUSR | Mode::XUSR).unwrap();

        let (found, fault) = files_of_steps(&root).unwrap();
        assert_eq!(found, ["steps/plan.md"]);
        let start = format!("steps/{}", "d/".repeat(47));
        assert_eq!(
            fault.unwrap(),
            format!(
                "the files of steps hold a path over the limit of 1000 bytes, which begins with {start}"
            )
        );
        make_writable(&root).unwrap();
        let mode = rustix::fs::fstat(&last).unwrap().st_mode;
        assert!(Mode::from_raw_mode(mode).contains(Mode::RWXU));
        // held open, it would keep every directory above it in the cache of the kernel, which each removal walks
        drop(last);
        remove_tree(&root).unwrap();
        assert!(!root.exists());
    }

    #[test]
    fn a_link_put_in_place_of_a_directory_while_steps_are_read_tells_nothing_of_where_it_leads() {
        let root = std::env::temp_dir().join(format!("swapped-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (folder, outside) = (root.join("folder"), root.join("outside"));
        let (notes, link) = (folder.join("steps/notes"), folder.join("link"));
        for (directory, content) in [(&notes, "of the session"), (&outside, "of the owner")] {
            fs::create_dir_all(directory).unwrap();
            fs::write(directory.join("plan.md"), content).unwrap();
        }
        fs::write(outside.join("secret.md"), "").unwrap();
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        thread::scope(|scope| {
            let looks = scope.spawn(|| {
                for _ in 0..5_000 {
                    let told = format!("{:?}", files_of_steps(&folder));
                    assert!(!told.contains("secret"), "{told}");
                    let read = read_regular(&folder, "steps/notes/plan.md", 100);
                    assert_ne!(read.as_deref(), Ok(&b"of the owner"[..]));
                }
            });
            // as a process of the session that still runs
            while !looks.is_finished() {
                rustix::fs::renameat_with(CWD, &notes, CWD, &link, RenameFlags::EXCHANGE).unwrap();
            }
            looks.join().unwrap();
        });
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_kept_work_folder_holds_its_files_of_steps_alone_and_no_link_out_of_it_is_followed() {
        let root = std::env::temp_dir().join(format!("clear-root-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (folder, outside) = (root.join("folder"), root.join("outside"));
        let steps = folder.join(STEPS);
        for directory in [&steps, &folder.join(FACTORY_FILES), &outside] {
            fs::create_dir_all(directory).unwrap();
            fs::write(directory.join("kept.md"), "").unwrap();
        }
        fs::write(folder.join("AGENTS.md"), "").unwrap();
        std::os::unix::fs::symlink(&outside, folder.join("linked")).unwrap();
        let left = || -> Vec<_> {
            let entries = fs::read_dir(&folder).unwrap();
            entries.map(|entry| entry.unwrap().file_name()).collect()
        };
        clear_root(&folder).unwrap();
        assert_eq!(left(), [STEPS]);
        assert!(steps.join("kept.md").exists());

        fs::remove_dir_all(&steps).unwrap();
        std::os::unix::fs::symlink(&outside, &steps).unwrap();
        clear_root(&folder).unwrap();
        assert!(left().is_empty(), "a link in place of steps/ stayed");
        assert!(outside.join("kept.md").exists());

        fs::write(&steps, "").unwrap();
        clear_root(&folder).unwrap();
        assert!(left().is_empty(), "a file in place of steps/ stayed");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_codex_login_is_the_file_a_link_points_to_in_a_directory_of_its_own() {
        let root = std::env::temp_dir().join(format!("codex-login-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(".codex")).unwrap();
        fs::create_dir_all(root.join("login")).unwrap();
        let place = root.join(".codex/auth.json");
        let shown = place.display();
        let held = |home: &Path| match codex_login(home) {
            Err(Failed::Cut(reason, SessionCause::Login)) => reason,
            _ => panic!("it holds nothing"),
        };
        assert_eq!(
            held(&root),
            format!("Codex has no login at {shown} on this machine: log in with Codex itself")
        );
        fs::write(&place, "{}").unwrap();
        let mend = format!(
            "move the login into a directory that holds nothing else and leave a link to it at {shown}"
        );
        assert_eq!(
            held(&root),
            format!("Codex keeps its login in a plain file at {shown} on this machine: {mend}")
        );
        fs::rename(&place, root.join("login/auth.json")).unwrap();
        std::os::unix::fs::symlink(root.join("login/auth.json"), &place).unwrap();
        fs::write(root.join("login/auth.json.lock"), "").unwrap();
        let login = codex_login(&root).unwrap();
        assert_eq!(
            login,
            root.join("login").canonicalize().unwrap().join("auth.json")
        );
        let set_mode = |mode| {
            let mode = fs::Permissions::from_mode(mode);
            fs::set_permissions(root.join("login"), mode).unwrap();
        };
        set_mode(0o300);
        let unreadable = codex_login(&root);
        set_mode(0o700);
        assert!(
            matches!(unreadable, Err(Failed::Other(_))),
            "a login directory that cannot be read holds no harness: {unreadable:?}"
        );
        fs::write(root.join("login/history\n.jsonl"), "").unwrap();
        let directory = login.parent().unwrap().display();
        assert_eq!(
            held(&root),
            format!(
                "the Codex login rests in {directory} beside history\\u{{a}}.jsonl on this machine: {mend}"
            )
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_link_that_a_session_left_in_place_of_the_codex_login_is_never_followed() {
        let root = std::env::temp_dir().join(format!("codex-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for directory in [".codex", "login", "ssh"] {
            fs::create_dir_all(root.join(directory)).unwrap();
        }
        let login = root.canonicalize().unwrap().join("login/auth.json");
        // the owner may name the login from the directory of the link
        std::os::unix::fs::symlink("../login/auth.json", root.join(".codex/auth.json")).unwrap();
        fs::write(&login, "{}").unwrap();
        assert_eq!(codex_login(&root).unwrap(), login);

        // the one file of its directory, as a login is
        fs::write(root.join("ssh/authorized_keys"), "").unwrap();
        for leads in ["ssh/authorized_keys", "ssh/gone", "ssh"] {
            fs::remove_file(&login).unwrap();
            std::os::unix::fs::symlink(root.join(leads), &login).unwrap();
            let told = codex_login(&root);
            let reason = format!(
                "a link stands in place of the Codex login at {} on this machine: remove it and log in with Codex itself",
                login.display()
            );
            assert!(
                matches!(&told, Err(Failed::Cut(said, SessionCause::Login)) if *said == reason),
                "{leads}: {told:?}"
            );
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn what_the_work_folder_cannot_keep_is_told_and_leaves_the_other_files_of_steps_in_their_order()
    {
        let root = std::env::temp_dir().join(format!("steps-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        // the last path is as long as one may be
        let long = format!("steps/{}/", ["x"; 4].map(|part| part.repeat(240)).join("/"));
        let kept = [
            "steps/a/z.md".to_string(),
            "steps/b.md".into(),
            format!("{long}{}", "y".repeat(30)),
        ];
        assert_eq!(kept[2].len(), PATH_LIMIT);
        for path in &kept {
            fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            fs::write(root.join(path), "").unwrap();
        }
        assert_eq!(files_of_steps(&root).unwrap(), (kept.to_vec(), None));

        let over = format!(
            "the files of steps hold a path over the limit of 1000 bytes, which begins with steps/{}",
            "x".repeat(94)
        );
        let not_utf8 = "steps/a holds a name that is not UTF-8".to_string();
        for (path, told) in [
            (OsString::from(format!("{long}{}", "y".repeat(31))), over),
            (OsStr::from_bytes(b"steps/a/\xff.md").into(), not_utf8),
        ] {
            fs::write(root.join(&path), "").unwrap();
            assert_eq!(files_of_steps(&root).unwrap(), (kept.to_vec(), Some(told)));
            fs::remove_file(root.join(&path)).unwrap();
        }
        std::os::unix::fs::symlink("z.md", root.join("steps/a/link")).unwrap();
        let told = "steps/a/link is not a regular file or a directory".to_string();
        assert_eq!(files_of_steps(&root).unwrap(), (kept.to_vec(), Some(told)));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_name_with_a_newline_and_an_escape_is_refused_and_shown_escaped() {
        let root = std::env::temp_dir().join(format!("listing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(STEPS)).unwrap();
        fs::write(root.join("steps/plan\n\u{1b}[31mforged.md"), "x").unwrap();
        let (_, problem) = files_of_steps(&root).unwrap();
        let problem = problem.unwrap();
        assert!(!problem.chars().any(char::is_control), "{problem:?}");
        assert!(
            problem.contains("plan\\u{a}\\u{1b}[31mforged.md"),
            "{problem}"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_running_total_goes_when_it_changed_and_at_most_once_in_ten_seconds() {
        let start = Instant::now();
        assert!(due(None, 5, start));
        assert!(!due(Some((5, start)), 7, start + Duration::from_secs(9)));
        assert!(due(Some((5, start)), 7, start + PROGRESS));
        assert!(!due(Some((7, start)), 7, start + Duration::from_secs(60)));
    }

    #[test]
    fn a_live_question_of_any_length_stays_within_the_result_limit() {
        let question = || LiveQuestion {
            question: "\u{1b}".repeat(5_000_000),
            recommendation: Some("\u{7}".repeat(5_000_000)),
        };
        let result = asked(&[question(), question()]);
        assert!(result.len() as u64 <= RESULT_LIMIT, "{}", result.len());
        let result: serde_json::Value = serde_json::from_slice(&result).unwrap();
        let first = &result["questions"][0];
        assert!(first["question"].as_str().unwrap().starts_with("\\u{1b}"));
        assert_eq!(
            first["question"].as_str().unwrap().len(),
            ASKED_QUESTION_CHARS * 6,
            "the questions of one call share one limit"
        );
        assert_eq!(result["questions"][1]["question"], "");
    }

    #[test]
    fn one_call_with_several_questions_gives_one_result_with_each_recommendation() {
        let question = |text: &str, recommendation: Option<&str>| LiveQuestion {
            question: text.into(),
            recommendation: recommendation.map(str::to_string),
        };
        let three = asked(&[
            question("a or b?", Some("a")),
            question("c\nor d?", None),
            question("e or f?", Some("f")),
        ]);
        let three: serde_json::Value = serde_json::from_slice(&three).unwrap();
        assert_eq!(
            three,
            serde_json::json!({ "verdict": "question", "questions": [
                { "question": "a or b?", "recommendation": "a" },
                { "question": "c\nor d?" },
                { "question": "e or f?", "recommendation": "f" },
            ] })
        );
        assert_eq!(
            contracts::result_fault(&asked(&[question("a?", None)]), &[], None),
            None
        );
    }

    #[test]
    fn the_reason_of_a_session_past_a_cap_is_its_sentence_alone_also_during_its_start() {
        for context in ["cannot start Fake", "the session"] {
            let over = io::Error::other(sessions::OverLimit {
                file: "a line of the harness output".into(),
                limit: 4_000_000,
            });
            assert!(matches!(
                failed(context, over),
                Failed::Other(reason)
                    if reason == "the session wrote a line of the harness output over the limit of 4000000 bytes"
            ));
        }
    }

    #[test]
    fn text_from_a_session_never_marks_an_execution_unresolved() {
        let spoofed = io::Error::other(
            "git: unresolved execution: processes of pid namespace 1 are still alive",
        );
        let typed = io::Error::other(sandbox::Unresolved { namespace: 1 });
        assert!(matches!(
            failed("repository api", spoofed),
            Failed::Other(_)
        ));
        assert!(matches!(
            failed("the session", typed),
            Failed::Unresolved(_)
        ));
        let not_ready = io::Error::other(sandbox::NotReady {
            role: Role::Mediator,
            said: "the network mediator did not become ready".into(),
        });
        assert!(matches!(
            failed("cannot start the stand-in harness", not_ready),
            Failed::NotReady(Role::Mediator, _)
        ));
    }
}
