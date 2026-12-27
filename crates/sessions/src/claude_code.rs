use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use sandbox::{Execution, Grant, Isolated, SESSION_HOME};
use serde_json::{Value, json};

use crate::beneath::{names_beneath, open_beneath};
use crate::harness::{
    Capability, HarnessSession, Observation, OverLimit, PROGRESS, Usage, ended, exceeded, limited,
    no_login, over_limit,
};
use crate::transcript::{QUESTION_TOOL, Transcript, limits};

pub const CLAUDE_CODE_CAPABILITIES: &[Capability] = &[
    Capability::ModelChoice,
    Capability::LiveQuestion,
    Capability::Remark,
    Capability::TokenUsage,
    Capability::LimitState,
    Capability::SkillDiscovery,
];
pub const CLAUDE_CODE_VERSIONS: &[&str] = &["2.1.358"];

const PROGRAM: &str = "/factory/harness/claude-code";
const CONFIGURATION: &str = ".claude";
pub const CLAUDE_CODE_LOGIN: &str = ".claude/.credentials.json";
const LOGIN_DIRECTORY: &str = "/factory/login/claude-code";
// the lock that Claude Code holds in the directory of the login while it renews it, and what it writes of the holder
const LOCK: &str = ".oauth_refresh.lock";
const LOCK_RECORD: &str = ".oauth_refresh.lock.owner";
const SKILLS: &str = "skills";
const STATUS: &str = "factory-status.json";
const QUESTION: &str = "factory-question.json";
const FIRST_MESSAGE: &str = "factory-first-message.md";
// Linux refuses one argument of 131 072 bytes or more
const ARGUMENT_BYTES: usize = 131_071;
const ROWS: u16 = 50;
const COLUMNS: u16 = 200;
const POLL: Duration = Duration::from_millis(200);
const TYPED: Duration = Duration::from_millis(500);
const STARTUP: Duration = Duration::from_secs(120);
const STOPPING: Duration = Duration::from_secs(10);
// The switches of Claude Code that turn off the traffic, connectors, marketplaces and memory a step does not need.
const SWITCHES: [(&str, &str); 5] = [
    ("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1"),
    ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
    ("ENABLE_CLAUDEAI_MCP_SERVERS", "false"),
    ("CLAUDE_CODE_DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL", "1"),
    ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
];

pub struct ClaudeCode {
    pub program: PathBuf,
    pub silence: Duration,
}

pub struct ClaudeLaunch<'a> {
    pub first_message: &'a str,
    pub model: &'a str,
    // none: the default of the harness
    pub effort: Option<&'a str>,
    pub login: &'a Path,
    // the same for every session on the login, and for nothing else
    pub login_directory: &'a Path,
    pub directory: &'a Path,
    pub added: &'a [PathBuf],
    pub home: &'a Path,
    pub private: &'a Path,
    pub skills: Option<&'a Path>,
}

pub fn class_model(class: &str) -> Option<&'static str> {
    match class {
        "strong" => Some("claude-opus-5-5"),
        "standard" => Some("claude-sonnet-5-5"),
        "fast" => Some("claude-haiku-5-5"),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug)]
struct Caps {
    read: u64,
    transcript: u64,
    record: u64,
    status: u64,
    subagents: usize,
    total: u64,
    terminal: u64,
}

const CAPS: Caps = Caps {
    read: 4_000_000,
    transcript: 200_000_000,
    record: 10_000_000,
    status: 100_000,
    subagents: 256,
    total: 400_000_000,
    terminal: 50_000_000,
};

#[derive(Default)]
struct Tail {
    offset: u64,
    partial: Vec<u8>,
}

impl Tail {
    fn held(&self) -> u64 {
        self.offset + self.partial.len() as u64
    }

    fn lines(&mut self, file: &mut File, name: &str, caps: Caps) -> io::Result<Vec<String>> {
        file.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = Vec::new();
        file.take(caps.read).read_to_end(&mut bytes)?;
        self.offset += bytes.len() as u64;
        if self.offset > caps.transcript {
            return Err(exceeded(name, caps.transcript));
        }
        self.partial.extend_from_slice(&bytes);
        let mut lines: Vec<String> = self
            .partial
            .split(|byte| *byte == b'\n')
            .map(|line| String::from_utf8_lossy(line).into_owned())
            .collect();
        let rest = lines.pop().unwrap_or_default();
        if rest.len() as u64 > caps.record {
            return Err(exceeded(name, caps.record));
        }
        self.partial = rest.into_bytes();
        Ok(lines)
    }
}

const TRANSCRIPT: &str = "the transcript";
const SUBAGENT: &str = "a subagent transcript";
const SUBAGENTS: &str = "the subagent transcripts";
const CALLS: &str = "the record of its model calls";
const ALL_TRANSCRIPTS: &str = "the transcripts together";
const STATUS_FILE: &str = "the status file";
const QUESTION_FILE: &str = "the question file";
const TERMINAL: &str = "the terminal output";

// how far each file of a session is read
#[derive(Default)]
struct Tails {
    main: Option<Tail>,
    // by the path of each: two workflows may name an agent alike
    subagents: BTreeMap<String, Tail>,
    calls: Tail,
}

impl Tails {
    fn held(&self) -> u64 {
        let others = self.subagents.values().chain([&self.calls]);
        self.main.iter().chain(others).map(Tail::held).sum()
    }

    fn check_budget(&self, caps: Caps) -> io::Result<()> {
        if self.held() > caps.total {
            return Err(exceeded(ALL_TRANSCRIPTS, caps.total));
        }
        Ok(())
    }
}

// The transcripts of the agents a session starts by itself, and those of its workflows, in a directory for each run.
fn read_all_subagents(
    home: &Path,
    parts: &[&str],
    tails: &mut BTreeMap<String, Tail>,
    caps: Caps,
    lines: &mut Vec<String>,
) -> io::Result<()> {
    read_subagents(home, parts, tails, caps, lines)?;
    let workflows = [parts, &["workflows"]].concat();
    for run in names(home, &workflows, caps)? {
        let agents = [&workflows[..], &[run.as_str()]].concat();
        match read_subagents(home, &agents, tails, caps, lines) {
            Err(error) if error.kind() == io::ErrorKind::NotADirectory => {}
            read => read?,
        }
    }
    Ok(())
}

fn read_subagents(
    home: &Path,
    parts: &[&str],
    tails: &mut BTreeMap<String, Tail>,
    caps: Caps,
    lines: &mut Vec<String>,
) -> io::Result<()> {
    for name in subagent_transcripts(home, parts, caps)? {
        let path = format!("{}/{name}", parts.join("/"));
        if !tails.contains_key(&path) && tails.len() >= caps.subagents {
            return Err(exceeded(SUBAGENTS, caps.subagents as u64));
        }
        let opened = open_beneath(home, parts, &name);
        let tail = tails.entry(path).or_default();
        let mut file = match opened {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            opened => opened?,
        };
        lines.extend(tail.lines(&mut file, SUBAGENT, caps)?);
    }
    Ok(())
}

fn read_transcripts(
    home: &Path,
    project: &str,
    session_id: &str,
    tails: &mut Tails,
    transcript: &mut Transcript,
    caps: Caps,
) -> io::Result<()> {
    let projects = [CONFIGURATION, "projects", project];
    let read = match open_beneath(home, &projects, &format!("{session_id}.jsonl")) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        opened => opened.and_then(|mut file| {
            for line in tails
                .main
                .get_or_insert_with(Tail::default)
                .lines(&mut file, TRANSCRIPT, caps)?
            {
                transcript.read_main(&line);
            }
            tails.check_budget(caps)?;
            let subagents = [CONFIGURATION, "projects", project, session_id, "subagents"];
            let mut lines = Vec::new();
            let read = read_all_subagents(home, &subagents, &mut tails.subagents, caps, &mut lines);
            for line in lines {
                transcript.read_subagent(&line);
            }
            read?;
            let calls = [&subagents[..], &["model-calls"]].concat();
            match open_beneath(home, &calls, "calls.jsonl.record") {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                opened => {
                    for line in tails.calls.lines(&mut opened?, CALLS, caps)? {
                        transcript.read_call(&line);
                    }
                }
            }
            Ok(())
        }),
    };
    tails.check_budget(caps)?;
    read
}

fn subagent_transcripts(home: &Path, parts: &[&str], caps: Caps) -> io::Result<Vec<String>> {
    let mut names = names(home, parts, caps)?;
    // a workflow keeps a journal beside the transcripts of its agents
    names.retain(|name| name.ends_with(".jsonl") && name != "journal.jsonl");
    if names.len() > caps.subagents {
        return Err(exceeded(SUBAGENTS, caps.subagents as u64));
    }
    Ok(names)
}

fn names(home: &Path, parts: &[&str], caps: Caps) -> io::Result<Vec<String>> {
    let listed = caps.subagents * 4;
    match names_beneath(home, parts, listed + 1) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Ok(names) if names.len() > listed => Err(exceeded(SUBAGENTS, caps.subagents as u64)),
        names => names,
    }
}

fn read_capped(file: File, name: &str, limit: u64) -> io::Result<Vec<u8>> {
    let mut content = Vec::new();
    file.take(limit + 1).read_to_end(&mut content)?;
    if content.len() as u64 > limit {
        return Err(exceeded(name, limit));
    }
    Ok(content)
}

pub(crate) fn drain(mut screen: impl Read, mut log: File, limit: u64, over: Arc<AtomicBool>) {
    let mut written = 0u64;
    let mut chunk = [0u8; 16384];
    while let Ok(count) = screen.read(&mut chunk) {
        if count == 0 {
            break;
        }
        written += count as u64;
        if written > limit {
            over.store(true, Ordering::SeqCst);
        } else {
            // what the log does not take, as on a full disk, is dropped: a harness whose output nobody reads any more
            // blocks or ends
            let _ = log.write_all(&chunk[..count]);
        }
    }
}

pub struct ClaudeCodeSession {
    isolated: Isolated,
    terminal: File,
    home: PathBuf,
    login: PathBuf,
    // the file that was the login as the session began
    login_file: Option<(u64, u64)>,
    login_directory: PathBuf,
    project: String,
    session_id: String,
    transcript: Transcript,
    tails: Tails,
    limits: Vec<crate::harness::Limit>,
    // the effort of the launch, until the status shows the session runs on it
    effort: Option<String>,
    terminal_over: Arc<AtomicBool>,
    failure: Option<OverLimit>,
    caps: Caps,
    question_reported: Option<String>,
    started: Instant,
    silence: Duration,
    // when a transcript last grew: the sign of life of a Claude Code session
    heard: Instant,
}

impl ClaudeCodeSession {
    pub fn start(
        harness: &ClaudeCode,
        launch: &ClaudeLaunch,
        mut execution: Execution,
    ) -> io::Result<ClaudeCodeSession> {
        let inside_home = Path::new(SESSION_HOME);
        let configuration = launch.home.join(CONFIGURATION);
        fs::create_dir_all(&configuration)?;
        let project = launch.directory.to_string_lossy().into_owned();
        let trusted: serde_json::Map<String, Value> = std::iter::once(launch.directory)
            .chain(launch.added.iter().map(PathBuf::as_path))
            .map(|directory| {
                (
                    directory.to_string_lossy().into_owned(),
                    json!({ "hasTrustDialogAccepted": true }),
                )
            })
            .collect();
        fs::write(
            launch.home.join(".claude.json"),
            json!({ "hasCompletedOnboarding": true, "projects": trusted }).to_string(),
        )?;
        let status = inside_home.join(CONFIGURATION).join(STATUS);
        let question = inside_home.join(CONFIGURATION).join(QUESTION);
        // moved into place, so that a poll never reads half a question
        let ask = format!("cat > {0}.new && mv {0}.new {0}", question.display());
        fs::write(
            configuration.join("settings.json"),
            json!({
                "skipDangerousModePermissionPrompt": true,
                "includeCoAuthoredBy": false,
                "attribution": { "commit": "", "pr": "" },
                "statusLine": { "type": "command", "command": format!("cat > {}", status.display()) },
                "hooks": { "PreToolUse": [{
                    "matcher": QUESTION_TOOL,
                    "hooks": [{ "type": "command", "command": ask }],
                }] },
            })
            .to_string(),
        )?;
        fs::create_dir_all(launch.private)?;
        fs::create_dir_all(launch.login_directory)?;
        execution
            .environment
            .extend(SWITCHES.map(|(key, value)| (key.to_string(), value.to_string())));
        execution
            .grants
            .push(Grant::read_only(&harness.program, PROGRAM));
        execution.grants.push(Grant::writable(
            launch.login,
            inside_home.join(CLAUDE_CODE_LOGIN),
        ));
        // Two sessions that renew the one login at once lose it. So all of them share a directory that holds the login
        // too, and Claude Code takes the lock of a renewal in the directory that this variable names.
        // shortcut: the variable and the lock are in no documentation, and a Claude Code without them renews in each
        // session alone; use what Claude Code documents for this once it does
        // shortcut: the owner's own windows and another instance of the factory keep locks of their own, so a renewal
        // there can still meet one here; and a window writes the login as a new file, while a session that runs keeps
        // the old one, so whichever of the two renews second is refused; bind a directory that holds the login alone,
        // as on Codex, once the owner keeps the login in one
        execution.environment.push((
            "CLAUDE_SECURESTORAGE_CONFIG_DIR".into(),
            LOGIN_DIRECTORY.into(),
        ));
        execution
            .grants
            .push(Grant::writable(launch.login_directory, LOGIN_DIRECTORY));
        execution.grants.push(Grant::writable(
            launch.login,
            Path::new(LOGIN_DIRECTORY).join(".credentials.json"),
        ));
        if let Some(skills) = launch.skills {
            execution.grants.push(Grant::read_only(
                skills,
                inside_home.join(CONFIGURATION).join(SKILLS),
            ));
        }
        let session_id = session_id()?;
        let mut arguments = vec![
            "--session-id".to_string(),
            session_id.clone(),
            "--model".into(),
            launch.model.into(),
            "--dangerously-skip-permissions".into(),
        ];
        for added in launch.added {
            arguments.push("--add-dir".into());
            arguments.push(added.to_string_lossy().into_owned());
        }
        if let Some(effort) = launch.effort {
            arguments.push("--effort".into());
            arguments.push(effort.into());
        }
        arguments.push("--".into());
        if launch.first_message.len() > ARGUMENT_BYTES {
            // shortcut: no real session has read its message from this file yet; find another way in if Claude Code is seen to skip or cut it.
            fs::write(configuration.join(FIRST_MESSAGE), launch.first_message)?;
            arguments.push(format!(
                "Your first message is too long for a command line and rests in the file {}. Read that file whole before anything else, in parts where a tool cuts it, and do what it says.",
                inside_home.join(CONFIGURATION).join(FIRST_MESSAGE).display()
            ));
        } else {
            arguments.push(launch.first_message.into());
        }
        execution.program = PROGRAM.into();
        execution.arguments = arguments;
        execution.directory = launch.directory.to_path_buf();
        // before the start, so that a login replaced in between counts as replaced
        let login_file = file_at(launch.login);
        let (isolated, terminal) = sandbox::start_on_terminal(&execution, ROWS, COLUMNS)?;
        let screen = terminal.try_clone()?;
        let log = File::create(launch.private.join("terminal.log"))?;
        let terminal_over = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&terminal_over);
        thread::spawn(move || drain(screen, log, CAPS.terminal, flag));
        Ok(ClaudeCodeSession {
            isolated,
            terminal,
            home: launch.home.to_path_buf(),
            login: launch.login.to_path_buf(),
            login_file,
            login_directory: launch.login_directory.to_path_buf(),
            project: project
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect(),
            session_id,
            transcript: Transcript::default(),
            tails: Tails::default(),
            limits: Vec::new(),
            effort: launch.effort.map(str::to_string),
            terminal_over,
            failure: None,
            caps: CAPS,
            question_reported: None,
            started: Instant::now(),
            silence: harness.silence,
            heard: Instant::now(),
        })
    }

    fn read(&mut self) -> io::Result<()> {
        if let Some(failure) = &self.failure {
            return Err(io::Error::other(failure.clone()));
        }
        let before = self.tails.held();
        let read = self.read_files();
        if self.tails.held() != before {
            self.heard = Instant::now();
        }
        if let Err(error) = &read
            && let Some(failure) = over_limit(error)
        {
            self.failure = Some(failure.clone());
        }
        read
    }

    fn read_transcripts(&mut self) -> io::Result<()> {
        read_transcripts(
            &self.home,
            &self.project,
            &self.session_id,
            &mut self.tails,
            &mut self.transcript,
            self.caps,
        )
    }

    fn read_files(&mut self) -> io::Result<()> {
        let caps = self.caps;
        self.read_transcripts()?;
        if self.terminal_over.load(Ordering::SeqCst) {
            return Err(exceeded(TERMINAL, caps.terminal));
        }
        match open_beneath(&self.home, &[CONFIGURATION], STATUS) {
            Ok(file) => {
                let status = read_capped(file, STATUS_FILE, caps.status)?;
                self.limits = limits(&String::from_utf8_lossy(&status));
                if let Some(effort) = &self.effort
                    && let Ok(status) = serde_json::from_slice::<Value>(&status)
                {
                    // Claude Code ignores an effort it does not know and lowers one its model lacks, and goes on
                    if status["effort"]["level"] != effort.as_str() {
                        return Err(io::Error::other(format!(
                            "Claude Code did not take the effort {effort}"
                        )));
                    }
                    self.effort = None;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        match open_beneath(&self.home, &[CONFIGURATION], QUESTION) {
            Ok(file) => {
                let call = read_capped(file, QUESTION_FILE, caps.status)?;
                self.transcript
                    .read_question(&String::from_utf8_lossy(&call));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        Ok(())
    }

    fn type_text(&mut self, text: &[u8]) -> io::Result<()> {
        self.terminal.write_all(text)?;
        self.terminal.flush()
    }

    // Removes the lock that this session left where it was killed while it renewed the login. Until such a lock is a
    // minute old, every other session gives up on it.
    fn remove_lock(&self) -> io::Result<()> {
        let record = open_beneath(&self.login_directory, &[], LOCK_RECORD)?;
        let written = record.metadata()?.modified()?;
        let record = read_capped(record, LOCK_RECORD, self.caps.status)?;
        let lock = self.login_directory.join(LOCK);
        // The record names the holder by its process namespace. Ctrl-C takes the lock and leaves the record, so a lock
        // younger than the record is that of a session that has yet to write its own.
        let own = format!("pid:[{}]", self.isolated.namespace());
        if String::from_utf8_lossy(&record).contains(&own)
            && fs::symlink_metadata(&lock)?.created()? <= written
        {
            // the record first, as Claude Code does, so that the next holder keeps its own
            fs::remove_file(self.login_directory.join(LOCK_RECORD))?;
            fs::remove_dir(lock)?;
        }
        Ok(())
    }
}

impl Drop for ClaudeCodeSession {
    fn drop(&mut self) {
        let _ = self.isolated.kill();
        // a session whose end is not confirmed may still renew the login
        if self.isolated.wait().is_ok() {
            let _ = self.remove_lock();
        }
    }
}

impl HarnessSession for ClaudeCodeSession {
    fn observe(&mut self) -> io::Result<Observation> {
        let begun = Instant::now();
        let mut seen = false;
        loop {
            let end = self.isolated.try_wait()?;
            self.read()?;
            // Claude Code sits at its prompt on a refused login, so the session is ended here
            if let Some(said) = &self.transcript.login_refused {
                // the session keeps the file it began with, so this says nothing of another that is the login by now
                let now = file_at(&self.login);
                if now.is_some() && now != self.login_file {
                    return Ok(Observation::LoginReplaced);
                }
                return Err(no_login("Claude Code", Some(said)));
            }
            // its turn ends right behind the entry of a spent limit, so the limit is looked for first
            if let Some((said, resets_at)) = &self.transcript.limited {
                let reason = format!("Claude Code has reached its usage limit: {said}");
                return Err(limited(reason, *resets_at));
            }
            if let Some(end) = end {
                return Ok(ended(end));
            }
            // an end that an error told waits for one more look: the entry that tells of work still running, and so
            // takes the end back, stands milliseconds behind the error
            let turn_ended = self.transcript.turns_ended > self.transcript.turns_reported;
            if turn_ended && (seen || self.transcript.failure.is_none()) {
                self.transcript.turns_reported += 1;
                return Ok(Observation::TurnEnded);
            }
            seen = turn_ended;
            if let Some((id, question)) = self.transcript.pending_question()
                && self.question_reported.as_ref() != Some(id)
            {
                let question = question.clone();
                self.question_reported = Some(id.clone());
                return Ok(question.map_or_else(Observation::Unreadable, Observation::Question));
            }
            if self.isolated.stop_asked() {
                return Ok(Observation::StopAsked);
            }
            if self.tails.main.is_none() && self.started.elapsed() > STARTUP {
                return Err(io::Error::other(
                    "Claude Code wrote no transcript within two minutes of its start",
                ));
            }
            if self.heard.elapsed() > self.silence {
                return Ok(Observation::Silent);
            }
            if begun.elapsed() >= PROGRESS {
                return Ok(Observation::Working);
            }
            thread::sleep(POLL);
        }
    }

    fn remark(&mut self, text: &str) -> io::Result<()> {
        self.type_text(text.replace(['\n', '\r'], " ").as_bytes())?;
        thread::sleep(TYPED);
        self.type_text(b"\r")
    }

    fn stop(&mut self) -> io::Result<Observation> {
        let deadline = Instant::now() + STOPPING;
        while Instant::now() < deadline {
            if let Some(end) = self.isolated.try_wait()? {
                return Ok(ended(end));
            }
            let _ = self.type_text(b"\x03");
            thread::sleep(TYPED);
        }
        self.isolated.kill()?;
        Ok(ended(self.isolated.wait()?))
    }

    fn killer(&self) -> sandbox::Killer {
        self.isolated.killer()
    }

    fn turn_error(&self) -> Option<&str> {
        self.transcript.failure.as_deref()
    }

    fn usage(&mut self) -> Usage {
        let _ = self.read();
        // a transcript past its cap, or one that cannot be read, leaves the count short
        let whole = self.read_transcripts().is_ok() && self.tails.main.is_some();
        Usage {
            tokens: self.transcript.tokens().filter(|_| whole),
            context_at_start: self.transcript.context_at_start,
            model: self.transcript.model.clone(),
            harness_version: self.transcript.version.clone(),
            seconds: self.started.elapsed().as_secs(),
            limits: self.limits.clone(),
        }
    }
}

// which file is at the path, by its device and its inode
fn file_at(path: &Path) -> Option<(u64, u64)> {
    let file = fs::metadata(path).ok()?;
    Some((file.dev(), file.ino()))
}

fn session_id() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: Caps = Caps {
        read: 8,
        transcript: 40,
        record: 16,
        status: 32,
        subagents: 2,
        total: 60,
        terminal: 64,
    };

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("caps-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn file_of(root: &Path, content: &[u8]) -> File {
        let path = root.join("transcript.jsonl");
        fs::write(&path, content).unwrap();
        File::open(path).unwrap()
    }

    fn refused(result: io::Result<impl std::fmt::Debug>) -> OverLimit {
        over_limit(&result.unwrap_err()).cloned().unwrap()
    }

    #[test]
    fn one_poll_reads_no_more_than_its_cap_and_loses_nothing() {
        let root = scratch("read");
        let mut file = file_of(&root, b"aaaa\nbbbbbbbbbb\ncc\n");
        let mut tail = Tail::default();
        let mut lines = Vec::new();
        for _ in 0..4 {
            lines.extend(tail.lines(&mut file, "t", SMALL).unwrap());
        }
        assert_eq!(lines, vec!["aaaa", "bbbbbbbbbb", "cc"]);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_transcript_over_its_cap_ends_the_session() {
        let root = scratch("transcript");
        let mut file = file_of(&root, &b"0123456789\n".repeat(5));
        let mut tail = Tail::default();
        let result = (0..10).try_for_each(|_| tail.lines(&mut file, "t", SMALL).map(drop));
        assert_eq!(refused(result).limit, SMALL.transcript);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_record_with_no_end_over_its_cap_ends_the_session() {
        let root = scratch("record");
        let mut file = file_of(&root, &[b'x'; 30]);
        let mut tail = Tail::default();
        let result = (0..4).try_for_each(|_| tail.lines(&mut file, "t", SMALL).map(drop));
        assert_eq!(refused(result).limit, SMALL.record);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_status_file_over_its_cap_is_refused() {
        let root = scratch("status");
        let file = file_of(&root, &[b'{'; 33]);
        assert_eq!(
            refused(read_capped(file, STATUS_FILE, SMALL.status)).limit,
            SMALL.status
        );
        let file = file_of(&root, &[b'{'; 32]);
        assert_eq!(
            read_capped(file, STATUS_FILE, SMALL.status).unwrap().len(),
            32
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn terminal_output_over_its_cap_is_flagged_and_still_drained() {
        let root = scratch("terminal");
        let screen = file_of(&root, &[b'x'; 100]);
        let log = File::create(root.join("terminal.log")).unwrap();
        let over = Arc::new(AtomicBool::new(false));
        drain(screen, log, SMALL.terminal, Arc::clone(&over));
        assert!(over.load(Ordering::SeqCst));
        assert!(fs::metadata(root.join("terminal.log")).unwrap().len() <= SMALL.terminal);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn terminal_output_is_drained_also_where_its_log_takes_none_of_it() {
        let mut screen = &[b'x'; 100_000][..];
        let full = File::options().write(true).open("/dev/full").unwrap();
        drain(&mut screen, full, CAPS.terminal, Arc::default());
        assert_eq!(screen.len(), 0, "bytes that nobody reads any more");
    }

    #[test]
    fn more_subagent_transcripts_than_the_cap_end_the_session() {
        let root = scratch("subagents");
        fs::create_dir_all(root.join("subagents")).unwrap();
        for agent in 0..2 {
            fs::write(root.join(format!("subagents/agent-{agent}.jsonl")), "").unwrap();
        }
        assert_eq!(
            subagent_transcripts(&root, &["subagents"], SMALL)
                .unwrap()
                .len(),
            2
        );
        fs::write(root.join("subagents/agent-2.jsonl"), "").unwrap();
        let over = refused(subagent_transcripts(&root, &["subagents"], SMALL));
        assert_eq!(over.limit, SMALL.subagents as u64);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn many_small_transcripts_past_the_session_budget_end_the_session() {
        let mut tails = Tails::default();
        for name in ["a", "b"] {
            tails.subagents.insert(
                name.to_string(),
                Tail {
                    offset: 25,
                    partial: Vec::new(),
                },
            );
        }
        tails.main = Some(Tail {
            offset: 2,
            partial: b"xxx".to_vec(),
        });
        assert!(tails.check_budget(SMALL).is_ok());
        tails.calls.offset = 6;
        let over = refused(tails.check_budget(SMALL));
        assert_eq!(over.limit, SMALL.total);
    }

    #[test]
    fn subagent_transcripts_deleted_and_made_again_under_new_names_still_count() {
        let root = scratch("recreated");
        fs::create_dir_all(root.join("subagents")).unwrap();
        let mut tails = BTreeMap::new();
        let mut result = Ok(());
        for round in 0..3 {
            let name = root.join(format!("subagents/agent-{round}.jsonl"));
            fs::write(&name, "{}\n").unwrap();
            result = read_subagents(&root, &["subagents"], &mut tails, SMALL, &mut Vec::new());
            fs::remove_file(&name).unwrap();
            if result.is_err() {
                break;
            }
        }
        assert_eq!(refused(result).limit, SMALL.subagents as u64);
        fs::remove_dir_all(&root).unwrap();
    }

    fn vanishing(directory: &Path) {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::OsStr::from_bytes(b"agent-a\xff.jsonl");
        fs::write(directory.join(name), "lost\n").unwrap();
    }

    #[test]
    fn a_subagent_transcript_gone_before_its_open_leaves_the_others_read() {
        let root = scratch("vanished");
        let directory = root.join("subagents");
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("agent-a.jsonl"), "first\n").unwrap();
        vanishing(&directory);
        fs::write(directory.join("agent-b.jsonl"), "second\n").unwrap();
        let mut tails = BTreeMap::new();
        let mut lines = Vec::new();
        read_subagents(&root, &["subagents"], &mut tails, CAPS, &mut lines).unwrap();
        assert_eq!(lines, vec!["first", "second"]);
        assert_eq!(tails.len(), 3);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_poll_past_the_budget_that_meets_a_gone_transcript_still_ends_over_the_limit() {
        let home = scratch("budget");
        let project = home.join(".claude/projects/p");
        let directory = project.join("s/subagents");
        fs::create_dir_all(&directory).unwrap();
        fs::write(project.join("s.jsonl"), b"0123456\n".repeat(4)).unwrap();
        fs::write(directory.join("agent-a.jsonl"), b"0123456\n".repeat(4)).unwrap();
        vanishing(&directory);
        let caps = Caps {
            read: 40,
            subagents: 3,
            ..SMALL
        };
        let mut tails = Tails::default();
        let mut transcript = Transcript::default();
        let result = read_transcripts(&home, "p", "s", &mut tails, &mut transcript, caps);
        assert_eq!(refused(result).limit, caps.total);
        assert_eq!(tails.subagents.len(), 2);
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn the_agents_of_every_workflow_are_read_under_the_one_cap_of_subagent_transcripts() {
        let home = scratch("workflows");
        let project = home.join(".claude/projects/p");
        let write = |place: &str, content: &str| {
            let path = project.join(place);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("{content}\n")).unwrap();
        };
        let call = |id: &str| {
            format!(
                r#"{{"type":"assistant","message":{{"id":"{id}","usage":{{"input_tokens":1}}}}}}"#
            )
        };
        write("s.jsonl", &call("m1"));
        write("s/subagents/agent-a.jsonl", &call("m2"));
        write("s/subagents/workflows/wf_1/agent-a.jsonl", &call("m3"));
        write("s/subagents/workflows/wf_2/agent-a.jsonl", &call("m4"));
        // none of these is the transcript of an agent
        write("s/subagents/workflows/wf_1/journal.jsonl", &call("m5"));
        write("s/subagents/workflows/notes", "");
        write(
            "s/subagents/model-calls/calls.jsonl.record",
            r#"{"attachment":{"source":"compact","came":{"requestId":"r1","usage":{"input_tokens":10}}}}"#,
        );
        let caps = Caps {
            subagents: 3,
            ..CAPS
        };
        let mut tails = Tails::default();
        let mut transcript = Transcript::default();
        read_transcripts(&home, "p", "s", &mut tails, &mut transcript, caps).unwrap();
        assert_eq!(transcript.tokens(), Some(14));
        write("s/subagents/workflows/wf_2/agent-b.jsonl", &call("m6"));
        let over = read_transcripts(&home, "p", "s", &mut tails, &mut transcript, caps);
        assert_eq!(refused(over).limit, 3);
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_name_the_session_chose_never_reaches_the_reason() {
        let root = scratch("named");
        fs::create_dir_all(root.join("subagents")).unwrap();
        let name = "agent-\n\u{1b}[31mforged.jsonl";
        fs::write(root.join("subagents").join(name), [b'x'; 30]).unwrap();
        let mut tails = BTreeMap::new();
        let result = (0..4).try_for_each(|_| {
            read_subagents(&root, &["subagents"], &mut tails, SMALL, &mut Vec::new())
        });
        let reason = refused(result).to_string();
        assert_eq!(
            reason,
            "the session wrote a subagent transcript over the limit of 16 bytes"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_session_id_is_a_version_four_uuid() {
        let id = session_id().unwrap();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert_ne!(id, session_id().unwrap());
    }

    #[test]
    fn each_class_names_a_model() {
        assert_eq!(class_model("strong"), Some("claude-opus-5-5"));
        assert_eq!(class_model("standard"), Some("claude-sonnet-5-5"));
        assert_eq!(class_model("fast"), Some("claude-haiku-5-5"));
        assert_eq!(class_model("huge"), None);
    }
}
