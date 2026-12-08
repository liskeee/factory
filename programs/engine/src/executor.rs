use std::fs;
use std::io::BufReader;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use contracts::{
    EndOrder, EndReport, FILE_LIMIT, Failure, FolderFile, Hello, MachineGreeting, Order, Progress,
    PushOrder, PushReport, RepositoryAtStep, SessionMessage, SessionOrder, SessionReport,
    SessionStart, SessionUsage, StepResult, read_message, write_message,
};
use domain::{
    LimitWindow, Operation, REQUEST_FILE, RecordedCommit, STEPS_PART, StepKind, Usage, Verdict,
};
use integrations::GitHub;
use serde::de::DeserializeOwned;
use workflow::{
    Clock, FileEntry, HostedRepository, HostingError, HostingSetting, Machine, Operations,
    Publisher, RunningTotal, Start, StepEnd, StepOutcome, StepRepository, StepRequest, Stopper,
    Waiting,
};

use crate::server::VERSION;

const SKILLS_LIMIT: u64 = 20_000_000;

const HOSTING_HOST: &str = "github.com";

pub struct LocalExecutor {
    channel: PathBuf,
    skills: Option<PathBuf>,
    hosting: Option<PathBuf>,
    github: GitHub,
    waiting: Waiting,
    running: Arc<Mutex<Option<RunningSession>>>,
}

// The running session: its work, the connection whose closing stops it, and its last running total.
struct RunningSession {
    work: String,
    connection: UnixStream,
    tokens: Option<u64>,
}

impl LocalExecutor {
    pub fn from_env(channel: PathBuf) -> LocalExecutor {
        let path = |name: &str| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let seconds = |name: &str, default: u64| {
            Duration::from_secs(
                std::env::var(name)
                    .ok()
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(default),
            )
        };
        let credential = contracts::hosting_credential_path(HOSTING_HOST);
        LocalExecutor {
            channel,
            skills: path("FACTORY_SKILLS"),
            hosting: path("FACTORY_HOSTING"),
            github: GitHub::new(Box::new(move || {
                contracts::read_hosting_credential(&credential.clone()?)
            })),
            waiting: Waiting {
                interval: seconds("FACTORY_POLL_SECONDS", 30),
                limit: seconds("FACTORY_CHECKS_SECONDS", 3600),
            },
            running: Arc::default(),
        }
    }

    fn hosting_settings(&self) -> Result<Vec<HostingSetting>, String> {
        match &self.hosting {
            None => Ok(Vec::new()),
            Some(path) => parse_hosting(&fs::read_to_string(path).map_err(|error| {
                format!("cannot read the hosting at {}: {error}", path.display())
            })?),
        }
    }

    fn operate(&mut self, operation: Operation, request: &StepRequest) -> Result<StepEnd, String> {
        let settings = self.hosting_settings()?;
        let requests = self.github.requests();
        let mut clock = SystemClock(Instant::now());
        let end = Operations {
            hosting: &self.github,
            publisher: &mut ExecutorPublisher {
                channel: &self.channel,
            },
            clock: &mut clock,
            waiting: self.waiting,
            settings: &settings,
        }
        .run(operation, request);
        let rate = self.github.rate_limit().map_or_else(
            || "unknown".to_string(),
            |rate| {
                format!(
                    "{} of {} left until {}",
                    rate.remaining, rate.limit, rate.reset
                )
            },
        );
        eprintln!(
            "factory-engine: {} {} visit {}: {} hosting requests in {} s at an interval of {} s, rate limit {rate}",
            request.work,
            request.step,
            request.visit,
            self.github.requests() - requests,
            clock.elapsed().as_secs(),
            self.waiting.interval.as_secs()
        );
        end
    }

    fn skills(&self) -> Result<Vec<FolderFile>, String> {
        let mut files = Vec::new();
        if let Some(skills) = &self.skills {
            collect(skills, "", &mut files)?;
        }
        Ok(files)
    }

    fn exchange<T: DeserializeOwned>(&self, order: &Order) -> Result<T, String> {
        exchange(&self.channel, order)
    }
}

struct Connection {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

fn exchange<T: DeserializeOwned>(channel: &Path, order: &Order) -> Result<T, String> {
    connect(channel)?.send(order).map_err(|error| {
        format!("the connection to the executor was lost, the order may still run: {error}")
    })
}

impl Connection {
    fn send<T: DeserializeOwned>(mut self, order: &Order) -> Result<T, String> {
        write_message(&mut self.writer, order).map_err(|error| error.to_string())?;
        read_message::<T>(&mut self.reader).map_err(|error| error.to_string())
    }

    // a session order: any progress the executor sends goes to `progress`, until the report
    fn run_session(
        mut self,
        order: &Order,
        progress: impl Fn(u64),
    ) -> Result<SessionReport, String> {
        write_message(&mut self.writer, order).map_err(|error| error.to_string())?;
        loop {
            match read_message::<SessionMessage>(&mut self.reader)
                .map_err(|error| error.to_string())?
            {
                SessionMessage::Progress(Progress { tokens }) => progress(tokens),
                SessionMessage::Report(report) => return Ok(report),
            }
        }
    }
}

// nothing is ordered until the executor has welcomed the engine
fn connect(channel: &Path) -> Result<Connection, String> {
    let stream = UnixStream::connect(channel)
        .map_err(|error| format!("no executor at {}: {error}", channel.display()))?;
    contracts::verify_peer(&stream).map_err(|error| error.to_string())?;
    let mut reader = BufReader::new(stream.try_clone().map_err(|error| error.to_string())?);
    let mut writer = stream;
    let hello = Hello {
        component: "factory-engine".into(),
        version: VERSION.into(),
        protocol: contracts::machine_protocol(),
    };
    write_message(&mut writer, &hello).map_err(|error| error.to_string())?;
    match read_message::<MachineGreeting>(&mut reader).map_err(|error| error.to_string())? {
        MachineGreeting::Welcome { .. } => {}
        MachineGreeting::Refused(failure) => return Err(failure.description),
    }
    Ok(Connection { reader, writer })
}

struct SystemClock(Instant);

impl Clock for SystemClock {
    fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }

    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

struct ExecutorPublisher<'a> {
    channel: &'a Path,
}

impl Publisher for ExecutorPublisher<'_> {
    fn push(
        &mut self,
        work: &str,
        repository: &HostedRepository,
        commit: &str,
    ) -> Result<Result<(), HostingError>, String> {
        let order = Order::PushBranch(PushOrder {
            work: work.into(),
            repository: repository.name.clone(),
            commit: commit.into(),
            slug: repository.slug.clone(),
            branch: repository.branch.clone(),
        });
        match exchange::<PushReport>(self.channel, &order)? {
            PushReport::Pushed => Ok(Ok(())),
            PushReport::Rejected { reason } => Ok(Err(HostingError::Refused(reason))),
            PushReport::Failed { reason } => {
                eprintln!("factory-engine: the push failed for a while, retrying: {reason}");
                Ok(Err(HostingError::Transient(reason)))
            }
            PushReport::Refused { failure } => Err(failure.description),
        }
    }
}

impl Machine for LocalExecutor {
    fn stopper(&self) -> Stopper {
        let running = Arc::clone(&self.running);
        Arc::new(move |work| {
            if let Some(session) = lock(&running)
                .as_ref()
                .filter(|session| session.work == work)
            {
                let _ = session.connection.shutdown(Shutdown::Both);
            }
        })
    }

    fn running_total(&self) -> RunningTotal {
        let running = Arc::clone(&self.running);
        Arc::new(move |work| {
            lock(&running)
                .as_ref()
                .filter(|session| session.work == work)
                .and_then(|session| session.tokens)
        })
    }

    fn end_work(
        &mut self,
        work: &str,
        repositories: &[StepRepository],
        cancelled: bool,
    ) -> Vec<String> {
        let mut left = Vec::new();
        let order = Order::EndWork(EndOrder { work: work.into() });
        match self.exchange::<EndReport>(&order) {
            Ok(EndReport::Removed) => {}
            Ok(EndReport::Refused {
                failure: Failure { description, .. },
            })
            | Err(description) => left.push(format!(
                "the files of the work stayed on the executor: {description}"
            )),
        }
        let settings = match self.hosting_settings() {
            Ok(settings) => settings,
            Err(problem) => {
                left.push(format!("the pull requests and branches stayed: {problem}"));
                return left;
            }
        };
        left.extend(
            Operations {
                hosting: &self.github,
                publisher: &mut ExecutorPublisher {
                    channel: &self.channel,
                },
                clock: &mut SystemClock(Instant::now()),
                waiting: self.waiting,
                settings: &settings,
            }
            .clean_up(work, repositories, cancelled)
            .iter()
            // the hosting's answers reach the owner's terminal
            .map(|sentence| contracts::escaped(sentence)),
        );
        left
    }

    fn run_step(
        &mut self,
        request: StepRequest,
        started: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<StepEnd, String> {
        let (class, skill) = match &request.kind {
            StepKind::Session { class, skill } => (class, skill),
            StepKind::Operation(operation) => return self.operate(*operation, &request),
            StepKind::Consent => return Err("a consent step runs on no machine".into()),
        };
        let order = Order::RunSession(Box::new(SessionOrder {
            work: request.work.clone(),
            step: request.step.clone(),
            visit: request.visit,
            harness: request.harness.clone(),
            class: class.clone(),
            skill: skill.clone(),
            skills: self.skills()?,
            request: request
                .folder
                .iter()
                .find(|file| file.path == REQUEST_FILE)
                .map(|file| String::from_utf8_lossy(&file.content).into_owned())
                .unwrap_or_default(),
            start: match &request.start {
                Start::First => SessionStart::First,
                Start::Fresh { interrupted } => SessionStart::Fresh {
                    interrupted: interrupted.clone(),
                },
            },
            reason: request.reason.clone(),
            answered: request.answered.clone(),
            repositories: request
                .repositories
                .iter()
                .map(|repository| RepositoryAtStep {
                    name: repository.name.clone(),
                    writable: repository.writable,
                    commit: repository.commit.clone(),
                })
                .collect(),
            folder: folder_files(&request.folder),
            standing_answers: request.standing_answers.clone(),
            instructions: folder_files(&request.instructions),
            earlier: folder_files(&request.earlier),
        }));
        let connection = connect(&self.channel)?;
        let stream = connection
            .writer
            .try_clone()
            .map_err(|error| error.to_string())?;
        *lock(&self.running) = Some(RunningSession {
            work: request.work.clone(),
            connection: stream,
            tokens: None,
        });
        let running = Arc::clone(&self.running);
        let sent = started().map(|()| {
            connection.run_session(&order, |tokens| {
                if let Some(session) = lock(&running).as_mut() {
                    session.tokens = Some(tokens);
                }
            })
        });
        lock(&self.running).take();
        let report = match sent? {
            Ok(report) => report,
            // the executor ends a session it cannot report, so the step starts fresh
            Err(error) => {
                eprintln!(
                    "factory-engine: {} {} visit {}: the connection to the executor was lost: {error}",
                    request.work, request.step, request.visit
                );
                return Ok(StepEnd::Unfinished {
                    reason: "the executor stopped during the session".into(),
                    known: true,
                    usage: None,
                });
            }
        };
        match report {
            SessionReport::HandedOver {
                result,
                files,
                removed,
                commits,
                usage,
            } => {
                log_usage(&request, &usage);
                handed_over(&result, files, removed, commits).map(|end| with_usage(end, usage))
            }
            SessionReport::Unfinished {
                reason,
                known,
                usage,
            } => {
                log_usage(&request, &usage);
                Ok(StepEnd::Unfinished {
                    reason,
                    known,
                    usage: Some(recorded(usage)),
                })
            }
            SessionReport::Refused { failure } => Err(failure.description),
        }
    }
}

fn parse_hosting(text: &str) -> Result<Vec<HostingSetting>, String> {
    let mut settings = Vec::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let mut words = line.split_whitespace();
        let (Some("repository"), Some(name)) = (words.next(), words.next()) else {
            return Err(format!("not a repository line: {line}"));
        };
        let (mut slug, mut base, mut branches) = (None, None, "factory/".to_string());
        for word in words {
            match word.split_once('=') {
                Some(("github", value)) => slug = Some(value.to_string()),
                Some(("base", value)) => base = Some(value.to_string()),
                Some(("branches", value)) => branches = value.to_string(),
                _ => {
                    return Err(format!(
                        "the repository {name} has an unknown setting {word}"
                    ));
                }
            }
        }
        settings.push(HostingSetting {
            repository: name.into(),
            slug: slug.ok_or_else(|| format!("the repository {name} names no github address"))?,
            base: base.ok_or_else(|| format!("the repository {name} names no base branch"))?,
            branches,
        });
    }
    Ok(settings)
}

fn collect(directory: &Path, prefix: &str, files: &mut Vec<FolderFile>) -> Result<(), String> {
    let mut entries: Vec<_> = fs::read_dir(directory)
        .and_then(|entries| entries.collect::<Result<_, _>>())
        .map_err(|error| format!("cannot read the skills at {}: {error}", directory.display()))?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| format!("a skill file name in {} is not UTF-8", directory.display()))?;
        let path = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };
        let metadata = entry
            .path()
            .symlink_metadata()
            .map_err(|error| error.to_string())?;
        if metadata.is_dir() {
            collect(&entry.path(), &path, files)?;
        } else if metadata.is_file() && metadata.len() <= SKILLS_LIMIT {
            let content = fs::read(entry.path()).map_err(|error| error.to_string())?;
            files.push(FolderFile { path, content });
        } else {
            return Err(format!(
                "the skill file {path} is not a regular file within the limit"
            ));
        }
    }
    Ok(())
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// The duration stays out: the engine counts it from the records of the start and of the end.
fn recorded(usage: SessionUsage) -> Usage {
    Usage {
        model: usage.model,
        tokens: usage.tokens,
        context_at_start: usage.context_at_start,
        limits: usage
            .limits
            .into_iter()
            .map(|limit| LimitWindow {
                window: limit.window,
                used_percent: limit.used_percent,
                resets_at: limit.resets_at,
            })
            .collect(),
    }
}

fn with_usage(end: StepEnd, usage: SessionUsage) -> StepEnd {
    let usage = Some(recorded(usage));
    match end {
        StepEnd::Handed(outcome) => StepEnd::Handed(StepOutcome { usage, ..outcome }),
        StepEnd::Unfinished { reason, known, .. } => StepEnd::Unfinished {
            reason,
            known,
            usage,
        },
        stopped @ StepEnd::Stopped(_) => stopped,
    }
}

fn log_usage(request: &StepRequest, usage: &SessionUsage) {
    let tokens = usage.tokens.map_or_else(
        || "unknown tokens".to_string(),
        |tokens| format!("{tokens} tokens"),
    );
    let context = usage.context_at_start.map_or_else(
        || "unknown".to_string(),
        |tokens| format!("{tokens} tokens"),
    );
    let limits: Vec<String> = usage
        .limits
        .iter()
        .map(|limit| {
            format!(
                "{} {}% until {}",
                limit.window, limit.used_percent, limit.resets_at
            )
        })
        .collect();
    eprintln!(
        "factory-engine: {} {} visit {} on {}: session of {} s, {tokens}, model {}, limits [{}], context at start {context}",
        request.work,
        request.step,
        request.visit,
        request.harness,
        usage.seconds,
        usage.model.as_deref().unwrap_or("unknown"),
        limits.join(", ")
    );
}

fn folder_files(files: &[FileEntry]) -> Vec<FolderFile> {
    files
        .iter()
        .map(|file| FolderFile {
            path: file.path.clone(),
            content: file.content.clone(),
        })
        .collect()
}

fn handed_over(
    result: &[u8],
    files: Vec<FolderFile>,
    removed: Vec<String>,
    commits: Vec<contracts::RepositoryCommit>,
) -> Result<StepEnd, String> {
    let mut entries = Vec::new();
    for file in files {
        let path = file.path.strip_prefix(STEPS_PART).ok_or_else(|| {
            format!(
                "the executor handed back `{}`, not a file of steps",
                file.path
            )
        })?;
        if file.content.len() as u64 > FILE_LIMIT {
            return Err(format!(
                "the executor handed back `{}` over the limit",
                file.path
            ));
        }
        entries.push(FileEntry {
            path: path.to_string(),
            content: file.content,
        });
    }
    let removed = removed
        .into_iter()
        .map(|path| match path.strip_prefix(STEPS_PART) {
            Some(path) => Ok(path.to_string()),
            None => Err(format!(
                "the executor removed `{}`, not a file of steps",
                contracts::escaped(&path)
            )),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let in_steps = |report: String| match report.strip_prefix(STEPS_PART) {
        Some(report) => Ok(contracts::escaped(report)),
        None => Err(format!(
            "the report `{}` is not a file of steps",
            contracts::escaped(&report)
        )),
    };
    let verdict = match StepResult::read(result) {
        Ok(StepResult::Passed) => Verdict::Passed,
        Ok(StepResult::NotPassed { report }) => match report.map(in_steps).transpose() {
            Ok(report) => Verdict::NotPassed { report },
            Err(problem) => return Ok(invalid(problem)),
        },
        Ok(StepResult::FlowProposal { report }) => match in_steps(report) {
            Ok(report) => Verdict::FlowProposal { report },
            Err(problem) => return Ok(invalid(problem)),
        },
        Ok(StepResult::Question {
            question,
            recommendation,
        }) => Verdict::Question {
            question: contracts::escaped_lines(&question),
            recommendation: recommendation.as_deref().map(contracts::escaped),
        },
        Err(problem) => return Ok(invalid(problem)),
    };
    Ok(StepEnd::Handed(StepOutcome {
        verdict,
        files: entries,
        removed,
        commits: commits
            .into_iter()
            .map(|recorded| RecordedCommit {
                repository: recorded.repository,
                commit: recorded.commit,
            })
            .collect(),
        conflicts: Vec::new(),
        usage: None,
    }))
}

fn invalid(problem: String) -> StepEnd {
    StepEnd::Unfinished {
        reason: format!(
            "the result file is not valid: {}",
            contracts::escaped(&problem)
        ),
        known: true,
        usage: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hosting_line_names_the_address_the_base_and_the_branch_prefix() {
        let settings = parse_hosting(
            "repository api github=owner/api base=main branches=factory/run-1-\nrepository web github=owner/web base=dev\n",
        )
        .unwrap();
        assert_eq!(settings[0].for_work("w1").branch, "factory/run-1-w1");
        assert_eq!(settings[1].for_work("w2").branch, "factory/w2");
        assert!(parse_hosting("repository api base=main\n").is_err());
        assert!(parse_hosting("repository api github=a/b base=main token=x\n").is_err());
    }
}
