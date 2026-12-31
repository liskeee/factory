use std::collections::BTreeMap;
use std::io::{self, BufReader};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use contracts::{
    BringCommits, BringCommitsOrder, BringReport, ChannelError, CommitToBring, EXECUTOR_STOPPED,
    EndRefused, EndReport, EndWork, EndWorkOrder, FILE_LIMIT, Failure, HeldReport, ListWorks,
    ListWorksOrder, MACHINE, MachineStop, Message, Order, PrepareReport, PrepareWork,
    PrepareWorkOrder, PushBranch, PushBranchOrder, PushReport, ReadUnfinished, ReadUnfinishedOrder,
    RepositoryAtStep, RepositoryCommit, RepositoryToPrepare, RunSession, RunSessionOrder, SentFile,
    Service, SessionCause, SessionReport, SessionStart, SessionUsage, StepResult, UnfinishedReport,
    receive_message, send_message,
};
use domain::{
    Asked, Cause, Cleanup, LimitWindow, ListedRepository, ListedWork, Operation, REQUEST_FILE,
    RecordedCommit, RecordedPullRequest, STEPS_PART, StepKind, StopReason, Usage, Verdict,
};
use integrations::GitHub;
use workflow::{
    Bringing, Budget, Closed, FileEntry, HeldWork, HostedRepository, HostingError, Learned,
    Machine, Operations, Published, Publisher, Remembered, RunningTotal, Start, StepEnd,
    StepOutcome, StepRepository, StepRequest, Stopper, UnfinishedFiles, Waiting,
};

use crate::core::now;
use crate::server::VERSION;

const HOSTING_HOST: &str = "github.com";
// How long no other start of the executor follows one: each counts in the limit of its unit, which is there for the
// restarts after a crash.
const START_AGAIN: Duration = Duration::from_secs(30);

pub struct LocalExecutor {
    place: Place,
    // the name of the instance in the branch of every work, `main` for the default one
    instance: String,
    waiting: Waiting,
    // Each work whose step waits for the executor or is being prepared, with its connection once the executor has
    // welcomed the engine. A stop takes the work out.
    preparing: Arc<Mutex<BTreeMap<String, Option<UnixStream>>>>,
    // the running session of each work
    running: Arc<Mutex<BTreeMap<String, RunningSession>>>,
    // the one of the hosting for every work, which their status reads too
    budget: Arc<Budget>,
    // what the turns of an operation leave for the next one, by work, step and visit: a retry is a visit of its own
    remembered: Mutex<BTreeMap<(String, String, u32), Remembered>>,
}

// where the executor of this machine is asked, its state directory, which holds the stop of the owner, and its service
#[derive(Clone)]
struct Place {
    channel: PathBuf,
    state: PathBuf,
    service: Service,
    // when this engine last started the service
    started: Arc<Mutex<Option<Instant>>>,
    // whether this engine stops
    stopping: Arc<AtomicBool>,
}

// A running session: the connection, which stops it once the engine closes its writing half, and its last running total.
struct RunningSession {
    connection: UnixStream,
    tokens: Option<u64>,
    // whether its order is out with the contents of its files, and whether it was asked to stop
    ordered: bool,
    stopped: bool,
}

impl RunningSession {
    // A stop that comes before the order is out would cut it, so the thread of the step carries that one out after it.
    fn stop_ordered(&self) {
        if self.ordered && self.stopped {
            // the reading half stays open: the step holds its place until the executor reports the end
            let _ = self.connection.shutdown(Shutdown::Write);
        }
    }
}

// A client of the hosting for one turn of an operation or one cleanup: it holds no connection, so the turns of
// several works share nothing, and its count of requests is that of the turn.
fn hosting() -> GitHub {
    GitHub::new(Box::new(|| contracts::hosting_token(HOSTING_HOST)))
}

// one of the two settings of the factory
fn setting(name: &str, default: u64) -> Result<Duration, String> {
    let Some(value) = std::env::var_os(name) else {
        return Ok(Duration::from_secs(default));
    };
    let value = value.to_string_lossy();
    whole_seconds(&value).ok_or_else(|| {
        format!(
            "{name} is `{}`, which is no whole number of seconds from 1",
            contracts::escaped(&value)
        )
    })
}

fn whole_seconds(value: &str) -> Option<Duration> {
    let digits = value.bytes().all(|byte| byte.is_ascii_digit());
    let seconds: u64 = value
        .parse()
        .ok()
        .filter(|seconds| digits && *seconds > 0)?;
    // the clock counts its seconds in an `i64`, so half of its range still fits behind any time of a machine
    Some(Duration::from_secs(seconds.min(i64::MAX as u64 / 2)))
}

impl LocalExecutor {
    pub fn from_env(
        channel: PathBuf,
        state: PathBuf,
        service: Service,
        instance: String,
    ) -> Result<LocalExecutor, String> {
        Ok(LocalExecutor {
            place: Place {
                channel,
                state,
                service,
                started: Arc::default(),
                stopping: Arc::default(),
            },
            instance,
            waiting: Waiting {
                interval: setting("FACTORY_POLL_SECONDS", 30)?,
                limit: setting("FACTORY_CHECKS_SECONDS", 3600)?,
            },
            preparing: Arc::default(),
            running: Arc::default(),
            budget: Arc::default(),
            remembered: Mutex::default(),
        })
    }

    fn branch(&self, work: &str) -> String {
        workflow::work_branch(&self.instance, work)
    }

    fn operate(&self, operation: Operation, request: &StepRequest) -> Result<StepEnd, String> {
        let branch = self.branch(&request.work);
        let github = hosting();
        let visit = (request.work.clone(), request.step.clone(), request.visit);
        let mut remembered = lock(&self.remembered).remove(&visit).unwrap_or_default();
        let end = Operations {
            hosting: &github,
            publisher: &mut ExecutorPublisher(&self.place),
            budget: &self.budget,
            now: &now,
            remembered: &mut remembered,
            waiting: self.waiting,
            branch: &branch,
            log: &|problem, after| log_failure(request, problem, after),
        }
        .run(operation, request)
        .map(escaped_end);
        lock(&self.remembered).insert(visit, remembered);
        // a turn that only waits says nothing new, and a failure has its own line
        if !matches!(end, Ok(StepEnd::Handed(_) | StepEnd::Stopped { .. })) {
            return end;
        }
        let rate = github.rate_limit().map_or_else(
            || "unknown".to_string(),
            |rate| {
                format!(
                    "{} of {} left until {}",
                    rate.remaining, rate.limit, rate.reset
                )
            },
        );
        contracts::log(&format!(
            "factory-engine: {} {} visit {}: {} hosting requests in its last turn, rate limit {rate}",
            request.work,
            request.step,
            request.visit,
            github.requests()
        ));
        end
    }

    // the pull requests of the work that the owner merged since an operation found them, or the end of the turn
    fn merges(
        &self,
        request: &StepRequest,
    ) -> Result<Result<Vec<RecordedPullRequest>, StepEnd>, String> {
        let merges = Operations {
            hosting: &hosting(),
            publisher: &mut ExecutorPublisher(&self.place),
            budget: &self.budget,
            now: &now,
            remembered: &mut Remembered::default(),
            waiting: self.waiting,
            branch: &self.branch(&request.work),
            log: &|problem, after| log_failure(request, problem, after),
        }
        .merges(request)?;
        Ok(merges.map(escaped_pulls).map_err(escaped_end))
    }

    // Connects for new work of a step, unless a stop takes its work out of `preparing` meanwhile.
    fn connect(&self, work: &str) -> Result<Connection, String> {
        lock(&self.preparing).insert(work.into(), None);
        let given_up = || !lock(&self.preparing).contains_key(work);
        let connection = self
            .place
            .connect(true, given_up)
            .map_err(|failure| failure.description)?;
        let stream = connection.writer.try_clone();
        let stream = stream.map_err(|error| error.to_string())?;
        match lock(&self.preparing).get_mut(work) {
            Some(place) => *place = Some(stream),
            None => return Err("the preparation was given up".into()),
        }
        Ok(connection)
    }

    // The answer to an order of new work of the work, which a stop of that work gives up.
    fn order<T: Message>(&self, work: &str, order: Order) -> Result<T, String> {
        let connection = self.connect(work);
        let report = connection.and_then(|mut open| open.send(order, || ()).map_err(lost_order));
        lock(&self.preparing).remove(work);
        report
    }

    // The checks of the harness and of the machine and the refresh of the mirrors before a session,
    // with the heads of the base branches, or the end of the turn before the session.
    fn prepare(
        &self,
        request: &StepRequest,
    ) -> Result<Result<Vec<RepositoryCommit>, StepEnd>, String> {
        let order = Order::PrepareWork(PrepareWork {
            order: PrepareWorkOrder::PrepareWork,
            work: request.work.clone(),
            filed_at: request.filed_at,
            harness: request.harness.clone(),
            configuration: request.configuration.clone(),
            repositories: request
                .repositories
                .iter()
                .map(|repository| RepositoryToPrepare {
                    name: repository.name.clone(),
                    address: repository.address.clone(),
                    base: repository
                        .read_at()
                        .is_none()
                        .then(|| repository.base.clone()),
                })
                .collect(),
            toolchains: request.toolchains.clone(),
            host_tools: request.host_tools.clone(),
        });
        Ok(match self.order(&request.work, order)? {
            PrepareReport::Prepared { heads } => Ok(heads),
            PrepareReport::Stopped { stop } => {
                // a stop added here is added to `before_session` of the fold too, or its retry starts a new visit
                Err(StepEnd::Stopped {
                    reason: match stop {
                        MachineStop::NoCommitIdentity => StopReason::NoCommitIdentity,
                        MachineStop::ToolchainInstallFailed { toolchain, cause } => {
                            StopReason::ToolchainInstallFailed { toolchain, cause }
                        }
                        MachineStop::HostToolMissing { tool } => {
                            StopReason::HostToolMissing { tool }
                        }
                        MachineStop::HostingRefused { cause } => StopReason::HostingRefused {
                            cause,
                            open: Vec::new(),
                        },
                    },
                    pull_requests: Vec::new(),
                    pushed: Vec::new(),
                })
            }
            PrepareReport::Failed { reason } => {
                let problem = format!("the refresh of a mirror failed for a while: {reason}");
                let after = self.waiting.interval;
                log_failure(request, &problem, after);
                Err(StepEnd::NotYet { after })
            }
            PrepareReport::Held { reason } => Err(StepEnd::Unfinished {
                reason,
                known: true,
                usage: None,
                stop: None,
                cause: Some(Cause::Login),
            }),
            PrepareReport::Refused { failure } => return Err(failure.description),
        })
    }
}

struct Connection {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl Place {
    fn exchange<T: Message>(&self, order: Order) -> Result<T, String> {
        let mut connection = self
            .connect(order.is_new_work(), || false)
            .map_err(|failure| failure.description)?;
        connection.send(order, || ()).map_err(lost_order)
    }

    // An executor that does not run is started, and the order waits for it. The owner, whose stop holds, the service
    // that failed and an engine that stops keep it from starting, and `given_up` ends the wait.
    fn connect(&self, new_work: bool, given_up: impl Fn() -> bool) -> Result<Connection, Failure> {
        let asked = Instant::now();
        let absent = match self.reach(new_work) {
            Err(failure)
                if failure.code == "executor-unreachable"
                    && contracts::gone(&self.channel, asked) =>
            {
                failure
            }
            reached => return reached,
        };
        let not_started = |why: &str| Failure {
            description: format!("{}; {why}", absent.description),
            ..absent.clone()
        };
        let blocked = || {
            if self.stopping.load(Ordering::SeqCst) {
                return Some(not_started("the engine stops and starts none"));
            }
            given_up().then(|| not_started("the wait for one was given up"))
        };
        if let Some(why) = blocked() {
            return Err(why);
        }
        if !self.service.is_installed() {
            let told = contracts::not_installed("executor").description;
            return Err(not_started(&told));
        }
        let reach = || self.reach(new_work);
        self.service
            .start(&self.started, START_AGAIN, false, reach, blocked)
    }

    // Nothing is ordered until the executor has welcomed the engine. One that drains or that the owner stopped welcomes
    // it, and takes no new work. The code tells each fault apart from an executor that is not there.
    fn reach(&self, new_work: bool) -> Result<Connection, Failure> {
        let own = MACHINE.hello("factory-engine", VERSION);
        let opened = match new_work {
            true => contracts::connect_for_work(&self.channel, "executor", &MACHINE, &own),
            false => contracts::connect(&self.channel, "executor", &MACHINE, &own),
        };
        opened
            .map(|(reader, writer)| Connection { reader, writer })
            .map_err(|failure| {
                // one that is not there cannot say that the owner stopped it
                let stopped = failure.code == "executor-unreachable"
                    && contracts::stopped_by_owner(&self.state)
                    && contracts::unserved(&self.channel);
                match stopped {
                    true => contracts::no_new_work(EXECUTOR_STOPPED),
                    false => failure,
                }
            })
    }
}

fn lost_order(error: ChannelError) -> String {
    format!("the connection to the executor was lost, the order may still run: {error}")
}

impl Connection {
    // Gives the first answer to the order, and says when the order is out. An executor that refuses an order takes no
    // more of its contents, and its answer may be there when a write fails. One that still waits for them reads the end
    // and answers too.
    fn send<T: Message>(&mut self, order: Order, out: impl FnOnce()) -> Result<T, ChannelError> {
        let sent = send_message(&mut self.writer, order);
        if sent.is_err() {
            let _ = self.writer.shutdown(Shutdown::Write);
        }
        out();
        match (sent, receive_message(&MACHINE, &mut self.reader)) {
            (Err(error), Err(_)) => Err(error.into()),
            (_, answer) => answer,
        }
    }

    // a session order: any progress the executor sends goes to `progress`, until the report; an executor that
    // cannot confirm the end of the session stops, so it is lost as one whose connection breaks
    fn run_session(
        mut self,
        order: Order,
        out: impl FnOnce(),
        progress: impl Fn(u64),
    ) -> Result<SessionReport, ChannelError> {
        let mut report = self.send(order, out)?;
        loop {
            match report {
                SessionReport::Progress { tokens } => progress(tokens),
                SessionReport::Refused { failure }
                    if failure.code == contracts::UNRESOLVED_EXECUTION =>
                {
                    return Err(io::Error::other(failure.description).into());
                }
                report => return Ok(report),
            }
            report = receive_message(&MACHINE, &mut self.reader)?;
        }
    }
}

// The executor ends a session once its connection closes, which the copy in `running` would hold open where the
// thread of the step dies.
impl Drop for Connection {
    fn drop(&mut self) {
        let _ = self.writer.shutdown(Shutdown::Both);
    }
}

struct ExecutorPublisher<'a>(&'a Place);

impl Publisher for ExecutorPublisher<'_> {
    fn push(
        &mut self,
        request: &StepRequest,
        repository: &HostedRepository,
        commit: &str,
    ) -> Result<Result<(), HostingError>, String> {
        let order = Order::PushBranch(PushBranch {
            order: PushBranchOrder::PushBranch,
            work: request.work.clone(),
            filed_at: request.filed_at,
            repository: repository.name.clone(),
            commit: commit.into(),
            slug: repository.slug.clone(),
            branch: repository.branch.clone(),
        });
        match self.0.exchange::<PushReport>(order)? {
            PushReport::Pushed => Ok(Ok(())),
            PushReport::Rejected { reason, lost } => Ok(Err(match lost {
                Some(true) => HostingError::Lost(reason),
                _ => HostingError::Refused(reason),
            })),
            PushReport::Failed { reason } => Ok(Err(HostingError::Transient(format!(
                "the push failed for a while: {reason}"
            )))),
            PushReport::Refused { failure } => Err(failure.description),
        }
    }
}

// Has the executor remove the files of an ended work, or tells why they stayed.
fn remove_files(
    connected: Result<Connection, Failure>,
    work: &str,
    filed_at: u64,
) -> Result<(), String> {
    let mut connection = connected.map_err(|failure| failure.description)?;
    let order = Order::EndWork(EndWork {
        order: EndWorkOrder::EndWork,
        work: work.into(),
        filed_at,
    });
    match connection.send(order, || ()).map_err(lost_order)? {
        EndReport::Removed(_) => Ok(()),
        EndReport::Refused(EndRefused { failure, .. }) => Err(failure.description),
    }
}

impl Machine for LocalExecutor {
    fn stopping(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.place.stopping)
    }

    fn stopper(&self) -> Stopper {
        let (preparing, running) = (Arc::clone(&self.preparing), Arc::clone(&self.running));
        Arc::new(move |work| {
            // nobody waits for what the executor says of a preparation that is given up
            if let Some(Some(connection)) = lock(&preparing).remove(work) {
                let _ = connection.shutdown(Shutdown::Both);
            }
            if let Some(session) = lock(&running).get_mut(work) {
                session.stopped = true;
                session.stop_ordered();
            }
        })
    }

    fn budget(&self) -> Arc<Budget> {
        Arc::clone(&self.budget)
    }

    fn interval(&self) -> Duration {
        self.waiting.interval
    }

    fn unfinished_files(&self) -> UnfinishedFiles {
        let place = self.place.clone();
        Arc::new(move |work, filed_at, sessions, path| {
            let order = Order::ReadUnfinished(ReadUnfinished {
                order: ReadUnfinishedOrder::ReadUnfinished,
                work: work.into(),
                filed_at,
                sessions: sessions.into(),
                path: path.map(str::to_string),
            });
            Ok(match place.exchange::<UnfinishedReport>(order)? {
                UnfinishedReport::Found { files, asked } => {
                    Ok((files, asked.map(|file| file.content.0)))
                }
                UnfinishedReport::Refused { failure } => Err(failure.description),
            })
        })
    }

    fn held_works(&self) -> Result<Vec<HeldWork>, String> {
        let order = Order::ListWorks(ListWorks {
            order: ListWorksOrder::ListWorks,
        });
        match self.place.exchange(order)? {
            HeldReport::Listed { works } => Ok(works
                .into_iter()
                .map(|held| HeldWork {
                    work: held.work,
                    filed_at: held.filed_at,
                    started: held.started,
                })
                .collect()),
            HeldReport::Refused { failure } => Err(failure.description),
        }
    }

    fn published(&self, address: &str, since: &str) -> Result<Published, HostingError> {
        let branches = self.branch("");
        let repository = HostedRepository {
            name: address.into(),
            slug: address.strip_prefix("github:").unwrap_or(address).into(),
            base: String::new(),
            branch: branches.trim_end_matches('/').into(),
        };
        let ask = || hosting().published(&repository, since);
        self.budget.answered(&now, ask)
    }

    fn running_total(&self) -> RunningTotal {
        let running = Arc::clone(&self.running);
        Arc::new(move |work| lock(&running).get(work).and_then(|session| session.tokens))
    }

    fn end_work(
        &self,
        work: &str,
        filed_at: u64,
        repositories: &[StepRepository],
        cancelled: bool,
        before_restore: bool,
    ) -> Cleanup {
        lock(&self.remembered).retain(|(of, ..), _| of != work);
        let removed = remove_files(self.place.connect(false, || false), work, filed_at);
        let branch = self.branch(work);
        let left = Operations {
            hosting: &hosting(),
            publisher: &mut ExecutorPublisher(&self.place),
            budget: &self.budget,
            now: &now,
            remembered: &mut Remembered::default(),
            waiting: self.waiting,
            branch: &branch,
            // what the cleanup could not do stands in the view of the work
            log: &|_, _| {},
        }
        .clean_up(work, repositories, cancelled, before_restore);
        Cleanup {
            // the hosting's answers reach the owner's terminal
            left: left
                .iter()
                .map(|sentence| contracts::escaped(sentence))
                .collect(),
            files_stayed: removed.err(),
        }
    }

    fn bring_commits(&self, bringing: &Bringing) -> Result<bool, String> {
        let order = Order::BringCommits(BringCommits {
            order: BringCommitsOrder::BringCommits,
            work: bringing.work.clone(),
            filed_at: bringing.filed_at,
            branch: self.branch(&bringing.work),
            from: bringing.from.clone(),
            from_filed_at: bringing.from_filed_at,
            repositories: bringing
                .commits
                .iter()
                .map(|(commit, start)| CommitToBring {
                    repository: commit.repository.clone(),
                    start: start.clone(),
                    commit: commit.commit.clone(),
                })
                .collect(),
        });
        match self.order(&bringing.work, order)? {
            BringReport::Brought => Ok(true),
            // the log of the executor tells what the commit lacks
            BringReport::LacksStart { .. } => Ok(false),
            BringReport::Refused { failure } => Err(failure.description),
        }
    }

    // no executor is started for files alone, which harm nobody until one runs
    fn remove_files(&self, work: &str, filed_at: u64) -> Result<(), String> {
        remove_files(self.place.reach(false), work, filed_at)
    }

    fn run_step(
        &self,
        mut request: StepRequest,
        started: &mut dyn FnMut(&Learned) -> Result<StepRequest, String>,
    ) -> Result<StepEnd, String> {
        let kind = request.kind.clone();
        let (skill, note, child_works) = match &kind {
            StepKind::Session {
                skill,
                note,
                child_works,
                ..
            } => (skill, note, child_works),
            StepKind::Operation(operation) => return self.operate(*operation, &request),
            StepKind::Consent => return Err("a consent step runs on no machine".into()),
        };
        // Where the files of the parent do not have them, the session is sent all the same: the preparation of its clones
        // tells the lost commit, as it does for every work.
        // shortcut: a stop that falls between one of these orders and the next, as one before the first, finds no
        // connection, so the preparation of an ended work runs to its end and no session follows; keep the work in
        // `preparing` from the hand-out of its step to its session once an owner waits for one
        if let Some(bringing) = &request.from_parent {
            // an order brings nothing where one of its commits is lost, and the others may be there
            for commit in &bringing.commits {
                self.bring_commits(&Bringing {
                    commits: vec![commit.clone()],
                    ..bringing.clone()
                })?;
            }
        }
        let mut learned = Learned::default();
        if request.asks_merges {
            // a try that finds no executor for the session costs no request
            let reached = self.connect(&request.work);
            lock(&self.preparing).remove(&request.work);
            reached?;
            learned.merged = match self.merges(&request)? {
                Ok(merged) => merged,
                Err(end) => return Ok(end),
            };
        }
        // this very session finds them closed
        for pull in &learned.merged {
            let mut repositories = request.repositories.iter_mut();
            if let Some(repository) = repositories.find(|held| held.name == pull.repository) {
                repository.closed = Some(Closed {
                    url: pull.url.clone(),
                    head: None,
                    remerges: false,
                });
            }
        }
        let heads = match self.prepare(&request)? {
            Ok(heads) => heads,
            Err(end) => return Ok(end),
        };
        let mut repositories = Vec::new();
        for repository in &request.repositories {
            let start = match repository.read_at() {
                Some(start) => start.clone(),
                None => {
                    let head = heads
                        .iter()
                        .find(|head| head.repository == repository.name)
                        .ok_or_else(|| {
                            format!("the executor gave no head of {}", repository.name)
                        })?;
                    let read = match &repository.closed {
                        Some(_) => &mut learned.heads,
                        None => &mut learned.starts,
                    };
                    read.push(RecordedCommit {
                        repository: head.repository.clone(),
                        commit: head.commit.clone(),
                    });
                    head.commit.clone()
                }
            };
            repositories.push(RepositoryAtStep {
                name: repository.name.clone(),
                writable: repository.is_open(),
                address: repository.address.clone(),
                start,
                commit: repository.commit.clone(),
                merged: repository.closed.as_ref().map(|_| true),
            });
        }
        // a session whose start is recorded is one that the executor waits for, also where it drains from here on
        let connection = self.connect(&request.work);
        let stream = lock(&self.preparing).remove(&request.work).flatten();
        let connection = connection?;
        let stream = stream.ok_or("the step was given up before its session")?;
        let session = RunningSession {
            connection: stream,
            tokens: None,
            ordered: false,
            stopped: false,
        };
        lock(&self.running).insert(request.work.clone(), session);
        // the order holds the request of the start, with what the owner added meanwhile; the step and the commits
        // of its repositories cannot have moved while it is in flight
        let sent = started(&learned).map(|request| {
            let order = Order::RunSession(RunSession {
                order: RunSessionOrder::RunSession,
                work: request.work.clone(),
                filed_at: request.filed_at,
                step: request.step.clone(),
                visit: request.visit,
                sessions: request.sessions.clone(),
                harness: request.harness.clone(),
                configuration: request.configuration.clone(),
                model: request.model.clone(),
                effort: request.effort.clone(),
                note: note.clone(),
                skill: skill.clone(),
                skills: folder_files(&request.skills),
                child_works: child_works.as_ref().map(|_| true),
                request: request
                    .folder
                    .iter()
                    .find(|file| file.path == REQUEST_FILE)
                    .map(|file| String::from_utf8_lossy(&file.content).into_owned())
                    .unwrap_or_default(),
                start: match &request.start {
                    Start::First => SessionStart::First,
                    Start::Fresh { interrupted } => SessionStart::Fresh(interrupted.clone()),
                },
                branch: self.branch(&request.work),
                toolchains: request.toolchains.clone(),
                reason: request.reason.clone(),
                answered: request.answered.clone(),
                repositories,
                folder: folder_files(&request.folder),
                standing_answers: request.standing_answers.clone(),
                instructions: folder_files(&request.instructions),
                earlier: folder_files(&request.earlier),
                parent: some_files(&request.parent),
                children: some_files(&request.children),
            });
            let ordered = || {
                if let Some(session) = lock(&self.running).get_mut(&request.work) {
                    session.ordered = true;
                    session.stop_ordered();
                }
            };
            connection.run_session(order, ordered, |tokens| {
                if let Some(session) = lock(&self.running).get_mut(&request.work) {
                    session.tokens = Some(tokens);
                }
            })
        });
        lock(&self.running).remove(&request.work);
        let report = match sent? {
            Ok(report) => report,
            // the executor ends a session it cannot report, so the step starts fresh
            Err(error) => {
                contracts::log(&format!(
                    "factory-engine: {} {} visit {}: the executor was lost: {error}",
                    request.work, request.step, request.visit
                ));
                return Ok(unfinished(match error {
                    ChannelError::Faults(_) => {
                        format!("the connection to the executor was lost: {error}")
                    }
                    _ => "the executor stopped during the session".into(),
                }));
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
                let repositories = request.repositories.iter();
                let repositories: Vec<_> = repositories
                    .map(|repository| (repository.name.as_str(), repository.is_open()))
                    .collect();
                let repositories = child_works.as_ref().map(|_| &repositories[..]);
                let end = handed_over(&result.0, files, removed, commits, repositories)
                    .unwrap_or_else(unfinished);
                Ok(with_usage(end, usage))
            }
            SessionReport::Unfinished {
                reason,
                known,
                cause,
                usage,
            } => {
                log_usage(&request, &usage);
                Ok(StepEnd::Unfinished {
                    reason,
                    known,
                    usage: Some(recorded(usage)),
                    stop: None,
                    cause: cause.map(|cause| match cause {
                        SessionCause::Limit { resets_at } => Cause::Limit { resets_at },
                        SessionCause::Login => Cause::Login,
                    }),
                })
            }
            SessionReport::UnreadableQuestion { problem, usage } => {
                log_usage(&request, &usage);
                Ok(StepEnd::Unfinished {
                    reason: problem,
                    known: false,
                    usage: Some(recorded(usage)),
                    stop: Some(StopReason::UnreadableQuestion),
                    cause: None,
                })
            }
            // a report as every other: no session of the step is left, which an end with no usage does not tell
            SessionReport::Refused { failure } => Ok(StepEnd::Unfinished {
                reason: failure.description,
                known: true,
                usage: Some(Usage::default()),
                stop: None,
                cause: None,
            }),
            SessionReport::Progress { .. } => unreachable!("it is no report"),
        }
    }
}

pub fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// The duration stays out: the engine counts it from the records of the start and of the end.
fn recorded(usage: SessionUsage) -> Usage {
    Usage {
        model: usage.model,
        harness_version: usage.harness_version,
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
        StepEnd::Unfinished {
            reason,
            known,
            stop,
            cause,
            ..
        } => StepEnd::Unfinished {
            reason,
            known,
            usage,
            stop,
            cause,
        },
        other @ (StepEnd::Stopped { .. } | StepEnd::NotYet { .. }) => other,
    }
}

// A step that is tried again shows no more than `running`, so the log says why.
fn log_failure(request: &StepRequest, problem: &str, after: Duration) {
    contracts::log(&format!(
        "factory-engine: {} {} visit {}: retrying in {} s: {}",
        request.work,
        request.step,
        request.visit,
        after.as_secs(),
        contracts::escaped(problem)
    ));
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
    contracts::log(&format!(
        "factory-engine: {} {} visit {} on {}: session of {} s, {tokens}, model {}, limits [{}], context at start {context}",
        request.work,
        request.step,
        request.visit,
        request.harness,
        usage.seconds,
        usage.model.as_deref().unwrap_or("unknown"),
        limits.join(", ")
    ));
}

fn folder_files(files: &[FileEntry]) -> Vec<SentFile> {
    files
        .iter()
        .map(|file| SentFile::new(file.path.clone(), file.content.clone()))
        .collect()
}

// a list that the order leaves out where it is empty
fn some_files(files: &[FileEntry]) -> Option<Vec<SentFile>> {
    (!files.is_empty()).then(|| folder_files(files))
}

fn handed_over(
    result: &[u8],
    files: Vec<SentFile>,
    removed: Vec<String>,
    commits: Vec<contracts::RepositoryCommit>,
    repositories: Option<&[(&str, bool)]>,
) -> Result<StepEnd, String> {
    let mut entries = Vec::new();
    for file in files {
        let path = file.path.strip_prefix(STEPS_PART).ok_or_else(|| {
            format!(
                "the executor handed back `{}`, not a file of steps",
                contracts::escaped(&file.path)
            )
        })?;
        if file.content.len() as u64 > FILE_LIMIT {
            return Err(format!(
                "the executor handed back `{}` over the limit",
                contracts::escaped(&file.path)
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
    // shortcut: a report that begins with `steps/` passes even where the work folder does not hold it, which the
    // executor refuses before a handover; look for it among the files of the order and of the handover once an
    // executor may skip that
    let in_steps = |report: String| match report.strip_prefix(STEPS_PART) {
        Some(report) => Ok(contracts::escaped(report)),
        None => Err(invalid(format!(
            "the report `{report}` is not a file of steps"
        ))),
    };
    let result = StepResult::read(result).map_err(invalid)?;
    if let Some(problem) = result.list_fault(repositories) {
        return Err(invalid(problem));
    }
    let verdict = match result {
        StepResult::Passed { report } => Verdict::Passed {
            report: report.map(in_steps).transpose()?,
        },
        StepResult::NotPassed { report } => Verdict::NotPassed {
            report: in_steps(report)?,
        },
        StepResult::FlowProposal { report } => Verdict::FlowProposal {
            report: in_steps(report)?,
        },
        StepResult::Question { questions } => Verdict::Question {
            questions: questions
                .into_iter()
                .map(|asked| Asked {
                    question: contracts::escaped_lines(&asked.question),
                    recommendation: asked.recommendation.as_deref().map(contracts::escaped),
                })
                .collect(),
        },
        // a request becomes that of a work, so it is escaped only where it is shown
        StepResult::ChildWorks { children } => Verdict::ChildWorks {
            children: children
                .into_iter()
                .map(|child| ListedWork {
                    request: child.request,
                    repositories: child
                        .repositories
                        .into_iter()
                        .map(|named| ListedRepository {
                            name: named.name,
                            writable: named.writable,
                        })
                        .collect(),
                })
                .collect(),
        },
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
        reviews: Vec::new(),
        pull_requests: Vec::new(),
        usage: None,
    }))
}

// The hosting's answers reach the owner's terminal with the reason of a stop and the address of a pull request.
fn escaped_end(mut end: StepEnd) -> StepEnd {
    let pulls = match &mut end {
        StepEnd::Stopped {
            reason,
            pull_requests,
            ..
        } => {
            if let StopReason::HostingRefused { cause, .. }
            | StopReason::ChecksWithoutResult { cause }
            | StopReason::MergeIncomplete { cause, .. } = reason
            {
                *cause = contracts::escaped(cause);
            }
            pull_requests
        }
        StepEnd::Handed(outcome) => &mut outcome.pull_requests,
        StepEnd::Unfinished { .. } | StepEnd::NotYet { .. } => return end,
    };
    *pulls = escaped_pulls(std::mem::take(pulls));
    end
}

fn escaped_pulls(mut pulls: Vec<RecordedPullRequest>) -> Vec<RecordedPullRequest> {
    for pull in &mut pulls {
        pull.url = contracts::escaped(&pull.url);
    }
    pulls
}

fn invalid(problem: String) -> String {
    format!(
        "the result file is not valid: {}",
        contracts::escaped(&problem)
    )
}

// the end of a session that did not finish for a known reason, so its step starts fresh
fn unfinished(reason: String) -> StepEnd {
    StepEnd::Unfinished {
        reason,
        known: true,
        usage: None,
        stop: None,
        cause: None,
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixListener;
    use std::process::Command;

    use contracts::{Bytes, EndRefusedEnd, EndRemoved, EndRemovedEnd};
    use domain::{ChildWorks, RecordedPullRequest};

    use super::*;

    #[test]
    fn the_answers_of_the_hosting_are_escaped_in_the_reason_of_a_stop() {
        let stops = |cause: &str| {
            [
                StopReason::ChecksWithoutResult {
                    cause: cause.into(),
                },
                StopReason::HostingRefused {
                    cause: cause.into(),
                    open: Vec::new(),
                },
                StopReason::MergeIncomplete {
                    repository: "api".into(),
                    cause: cause.into(),
                },
            ]
        };
        let stopped = |reason| StepEnd::Stopped {
            reason,
            pull_requests: Vec::new(),
            pushed: Vec::new(),
        };
        let said = stops("bu\u{1b}[2Jild cancelled\ntakes: pass");
        let shown = stops("bu\\u{1b}[2Jild cancelled\\u{a}takes: pass");
        for (said, shown) in said.into_iter().zip(shown) {
            assert_eq!(escaped_end(stopped(said)), stopped(shown));
        }
        let waits = StepEnd::NotYet {
            after: Duration::from_secs(30),
        };
        assert_eq!(escaped_end(waits.clone()), waits);
    }

    #[test]
    fn the_address_of_a_pull_request_is_escaped_as_it_reaches_the_engine() {
        let opened = |url: &str| {
            let result = br#"{"verdict":"passed"}"#;
            let end = handed_over(result, Vec::new(), Vec::new(), Vec::new(), None).unwrap();
            let StepEnd::Handed(mut outcome) = end else {
                panic!("{end:?}");
            };
            outcome.pull_requests.push(RecordedPullRequest {
                repository: "api".into(),
                number: 7,
                url: url.into(),
                merged: false,
                green: None,
            });
            StepEnd::Handed(outcome)
        };
        let stopped = |url| match opened(url) {
            StepEnd::Handed(StepOutcome { pull_requests, .. }) => StepEnd::Stopped {
                reason: StopReason::NoWayBack,
                pull_requests,
                pushed: Vec::new(),
            },
            end => panic!("{end:?}"),
        };
        let said = "https://hosting/7\u{1b}[2J\nstatus: ended";
        let shown = "https://hosting/7\\u{1b}[2J\\u{a}status: ended";
        assert_eq!(escaped_end(opened(said)), opened(shown));
        assert_eq!(escaped_end(stopped(said)), stopped(shown));
    }

    #[test]
    fn a_report_outside_the_files_of_steps_is_a_bad_result_after_the_handover_too() {
        for verdict in ["passed", "not-passed", "flow-proposal"] {
            let result = format!(r#"{{"verdict":"{verdict}","report":"factory/request.md"}}"#);
            assert_eq!(
                handed_over(result.as_bytes(), Vec::new(), Vec::new(), Vec::new(), None),
                Err("the result file is not valid: the report `factory/request.md` is not a file of steps".into()),
                "{verdict}"
            );
        }
    }

    #[test]
    fn a_question_is_handed_on_with_its_control_characters_escaped_but_for_its_line_breaks() {
        let result = br#"{"verdict":"question","questions":[{"question":"Split at\n\u0000 or \u0001?","recommendation":"\u0000"}]}"#;
        let end = handed_over(result, Vec::new(), Vec::new(), Vec::new(), None).unwrap();
        let StepEnd::Handed(outcome) = end else {
            panic!("{end:?}");
        };
        let asked = Asked {
            question: "Split at\n\\u{0} or \\u{1}?".into(),
            recommendation: Some("\\u{0}".into()),
        };
        let questions = vec![asked];
        assert_eq!(outcome.verdict, Verdict::Question { questions });
    }

    #[test]
    fn a_list_of_child_works_is_judged_after_the_handover_too_and_kept_as_the_session_wrote_it() {
        let ended = |children: &str, repositories| {
            let result = format!(r#"{{"verdict":"child-works","children":{children}}}"#);
            let nothing = (Vec::new(), Vec::new(), Vec::new());
            handed_over(
                result.as_bytes(),
                nothing.0,
                nothing.1,
                nothing.2,
                repositories,
            )
        };
        let held = [("api", true), ("web", false)];
        let bad = |children: &str, repositories, problem: &str| {
            assert_eq!(
                ended(children, repositories),
                Err(format!("the result file is not valid: {problem}"))
            );
        };
        let one = r#"[{"request":"Fix it."}]"#;
        bad(one, None, "the step names no flow for child works");
        for (children, problem) in [
            ("[]", "invalid length 0, expected one or more child works"),
            (r#"[{"request":" "}]"#, "child work 1 has an empty request"),
            (
                r#"[{"request":"Fix it.","repositories":[{"name":"m\u001bobile","writable":true}]}]"#,
                r"child work 1 names the repository `m\u{1b}obile`, which this work lacks",
            ),
            (
                r#"[{"request":"Fix it.","repositories":[{"name":"web","writable":true}]}]"#,
                "child work 1 names the repository `web`, which this work holds read-only",
            ),
        ] {
            bad(children, Some(&held), problem);
        }

        let listed = r#"[{"request":"Fix it:\n\tthe route.\n"},{"request":"Read it.","repositories":[{"name":"api","writable":false}]}]"#;
        let Ok(StepEnd::Handed(outcome)) = ended(listed, Some(&held)) else {
            panic!("the list was refused");
        };
        let children = vec![
            ListedWork {
                request: "Fix it:\n\tthe route.\n".into(),
                repositories: Vec::new(),
            },
            ListedWork {
                request: "Read it.".into(),
                repositories: vec![ListedRepository {
                    name: "api".into(),
                    writable: false,
                }],
            },
        ];
        assert_eq!(outcome.verdict, Verdict::ChildWorks { children });
    }

    #[test]
    fn a_setting_is_a_whole_number_of_seconds_from_1_which_the_clock_can_add() {
        for value in ["", "0", "+30", "-1", "1.5", " 30", "30s"] {
            assert_eq!(whole_seconds(value), None, "`{value}`");
        }
        assert_eq!(whole_seconds("18446744073709551616"), None);
        assert_eq!(whole_seconds("1"), Some(Duration::from_secs(1)));
        assert_eq!(whole_seconds("5400"), Some(Duration::from_secs(5400)));
        let longest = whole_seconds("18446744073709551615").unwrap();
        assert!(Instant::now().checked_add(longest).is_some());
    }

    #[test]
    fn an_engine_without_a_setting_polls_every_30_s_and_gives_the_checks_60_minutes() {
        let settings = ["FACTORY_POLL_SECONDS", "FACTORY_CHECKS_SECONDS"];
        if settings.map(std::env::var_os) != [None, None] {
            // this test once more, in a process without the settings of the shell that runs the tests
            let name = "executor::tests::an_engine_without_a_setting_polls_every_30_s_and_gives_the_checks_60_minutes";
            let ran = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env_remove(settings[0])
                .env_remove(settings[1])
                .output()
                .unwrap();
            let told = String::from_utf8_lossy(&ran.stdout);
            assert!(told.contains("test result: ok. 1 passed"), "{told}");
            return;
        }
        let executor = machine(PathBuf::new(), PathBuf::new());
        assert_eq!(executor.waiting.interval, Duration::from_secs(30));
        assert_eq!(executor.waiting.limit, Duration::from_secs(3600));
    }

    // a machine whose executor has no service, so that nothing starts one
    fn machine(channel: PathBuf, state: PathBuf) -> LocalExecutor {
        let service = Service::new("executor", PathBuf::from("/nonexistent"));
        LocalExecutor::from_env(channel, state, service, "main".into()).unwrap()
    }

    #[test]
    fn an_absent_executor_is_not_started_by_an_engine_that_stops_nor_against_the_owner() {
        let (root, listener, executor) = played("not-started");
        drop(listener);
        let place = &executor.place;
        let refused = |new_work, given_up| {
            let refusal = place.connect(new_work, || given_up).err().unwrap();
            assert_eq!(
                refusal.code == EXECUTOR_STOPPED,
                refusal.code != "executor-unreachable"
            );
            refusal.description
        };
        // each is told before anybody looks for the service, which this machine does not have
        let told = refused(true, false);
        let missing = contracts::not_installed("executor").description;
        assert!(
            told.starts_with("no executor at ") && told.ends_with(&missing),
            "{told}"
        );
        let told = refused(true, true);
        assert!(told.ends_with("; the wait for one was given up"), "{told}");
        place.stopping.store(true, Ordering::SeqCst);
        for new_work in [true, false] {
            let told = refused(new_work, false);
            assert!(
                told.ends_with("; the engine stops and starts none"),
                "{told}"
            );
        }
        contracts::keep_stop_intent(&place.state).unwrap();
        for new_work in [true, false] {
            let told = refused(new_work, false);
            assert_eq!(told, contracts::no_new_work(EXECUTOR_STOPPED).description);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    // a machine whose executor the test plays: the root of its channel and the listener there
    fn played(name: &str) -> (PathBuf, UnixListener, LocalExecutor) {
        let root = crate::tests::root(name);
        let channel = root.join("executor.sock");
        let listener = contracts::bind_private(&channel).unwrap();
        // the limit of the socket holds for `accept` too: an order that never comes fails the test
        let socket = UnixStream::from(OwnedFd::from(listener.try_clone().unwrap()));
        let limit = Some(Duration::from_secs(5));
        socket.set_read_timeout(limit).unwrap();
        let state = root.join("state");
        let executor = machine(channel, state);
        (root, listener, executor)
    }

    // the executor's end of the next connection of the engine, which waits for an order
    fn welcomed(listener: &UnixListener) -> UnixStream {
        let own = MACHINE.hello("factory-executor", VERSION);
        greeted(listener, &own).expect("the engine is welcome")
    }

    // the same for an executor that says of itself what the test wants, and which may refuse the engine
    fn greeted(listener: &UnixListener, own: &contracts::Hello) -> Option<UnixStream> {
        let (stream, _) = listener.accept().unwrap();
        let opened = contracts::greet(stream, "factory-engine", &MACHINE, own).unwrap();
        opened.map(|(_, writer)| writer)
    }

    // the same once its order has come, with nothing behind it: the executor takes any later byte for an engine that gave
    // the session up
    fn ordered(listener: &UnixListener) -> UnixStream {
        let stream = welcomed(listener);
        let mut reader = BufReader::new(&stream);
        assert!(received(&mut reader).is_some());
        let limit = Some(Duration::from_millis(100));
        stream.set_read_timeout(limit).unwrap();
        // unlike `read`, it goes on when the end of a child of another test interrupts the wait
        let more = reader.read_exact(&mut [0]).map_err(|error| error.kind());
        assert_eq!(more, Err(io::ErrorKind::WouldBlock));
        stream
    }

    // each order carries the time at which its work, that of `request`, was filed
    fn received(reader: &mut impl io::BufRead) -> Option<Order> {
        let order = contracts::receive_order(reader).unwrap()?;
        let filed_at = match &order {
            Order::PrepareWork(order) => order.filed_at,
            Order::RunSession(order) => order.filed_at,
            Order::PushBranch(order) => order.filed_at,
            Order::BringCommits(order) => order.filed_at,
            Order::EndWork(order) => order.filed_at,
            Order::ReadUnfinished(order) => order.filed_at,
            Order::ListWorks(_) => return Some(order),
        };
        assert_eq!(filed_at, 7, "{order:?}");
        Some(order)
    }

    // whether the engine closes its end of the connection
    fn closed(stream: &mut UnixStream) -> bool {
        let timeout = Some(Duration::from_secs(5));
        stream.set_read_timeout(timeout).unwrap();
        stream.read(&mut [0]).is_ok_and(|read| read == 0)
    }

    fn request(work: &str) -> StepRequest {
        StepRequest {
            work: work.into(),
            filed_at: 7,
            project: "bookshop".into(),
            harness: "stand-in".into(),
            configuration: None,
            model: None,
            effort: None,
            step: "Build".into(),
            kind: StepKind::Session {
                class: "standard".into(),
                skill: None,
                skills: Vec::new(),
                requires: Default::default(),
                note: None,
                child_works: None,
            },
            visit: 1,
            start: Start::First,
            start_reason: domain::StartReason::FirstRun,
            sessions: vec![1],
            from_parent: None,
            waited: Duration::ZERO,
            reason: None,
            answered: Vec::new(),
            repositories: Vec::new(),
            toolchains: Vec::new(),
            host_tools: Vec::new(),
            folder: Vec::new(),
            standing_answers: String::new(),
            instructions: Vec::new(),
            earlier: Vec::new(),
            parent: Vec::new(),
            children: Vec::new(),
            skills: Vec::new(),
            asks_merges: false,
        }
    }

    // the end of a step whose session the executor answers with the report
    fn ended_by(name: &str, report: SessionReport) -> Result<StepEnd, String> {
        reported(name, request("w1"), report)
    }

    fn reported(
        name: &str,
        request: StepRequest,
        report: SessionReport,
    ) -> Result<StepEnd, String> {
        let mut lines = Vec::new();
        send_message(&mut lines, report).unwrap();
        answered(name, request, |session| {
            assert!(received(&mut BufReader::new(&*session)).is_some());
            session.write_all(&lines).unwrap();
        })
    }

    // the end of a session that the executor refused, which carries a usage as that of every report
    fn refused(reason: &str) -> StepEnd {
        StepEnd::Unfinished {
            reason: reason.into(),
            known: true,
            usage: Some(Usage::default()),
            stop: None,
            cause: None,
        }
    }

    // the end of a step whose session the test carries out, from the welcome on
    fn answered(
        name: &str,
        request: StepRequest,
        session: impl FnOnce(&mut UnixStream),
    ) -> Result<StepEnd, String> {
        let (root, listener, executor) = played(name);
        let end = std::thread::scope(|scope| {
            let step =
                scope.spawn(|| executor.run_step(request.clone(), &mut |_| Ok(request.clone())));
            let heads = Vec::new();
            send_message(&mut ordered(&listener), PrepareReport::Prepared { heads }).unwrap();
            session(&mut welcomed(&listener));
            step.join().unwrap()
        });
        let _ = std::fs::remove_dir_all(root);
        end
    }

    #[test]
    fn a_report_that_breaks_its_document_is_a_lost_connection_and_one_with_a_new_field_is_none() {
        let ended = |report: &str| {
            answered("broken-report", request("w1"), |session| {
                assert!(received(&mut BufReader::new(&*session)).is_some());
                // a running total before it changes nothing
                writeln!(session, r#"{{"session":"progress","tokens":7}}"#).unwrap();
                writeln!(session, "{report}").unwrap();
            })
        };
        let unfinished = |reason: &str, usage| {
            Ok(StepEnd::Unfinished {
                reason: reason.into(),
                known: true,
                usage,
                stop: None,
                cause: None,
            })
        };
        let new = r#"{"session":"unfinished","reason":"said","known":true,"new":1,"usage":{"seconds":1,"limits":[],"new":1}}"#;
        let usage = recorded(SessionUsage::default());
        assert_eq!(ended(new), unfinished("said", Some(usage)));
        let lost = "the connection to the executor was lost: invalid message: ";
        for (report, fault) in [
            (
                r#"{"session":"unfinished","reason":"said","known":true,"usage":{"limits":[]}}"#,
                "`usage/seconds`: the field is required",
            ),
            (r#"{"tokens":7}"#, "`session`: the field is required"),
        ] {
            assert_eq!(ended(report), unfinished(&format!("{lost}{fault}"), None));
        }

        // before the session no start is recorded, and the work waits with the reason
        let (root, listener, executor) = played("broken-preparation");
        let end = std::thread::scope(|scope| {
            let step = scope.spawn(|| executor.run_step(request("w1"), &mut |_| panic!("started")));
            writeln!(ordered(&listener), r#"{{"prepare":"done"}}"#).unwrap();
            step.join().unwrap()
        });
        std::fs::remove_dir_all(root).unwrap();
        let told = "the connection to the executor was lost, the order may still run: invalid message: `prepare`: it names no kind of this message";
        assert_eq!(end, Err(told.into()));
    }

    #[test]
    fn a_handover_cut_between_or_inside_its_lines_is_that_of_an_executor_that_stopped() {
        let report = r#"{"session":"handed-over","result":"e30=","files":[{"path":"steps/plan.md","bytes":4}],"removed":[],"commits":[],"usage":{"seconds":1,"limits":[]}}"#;
        for cut in ["", r#"{"content":"cGxh"#] {
            let end = answered("cut-handover", request("w1"), |session| {
                assert!(received(&mut BufReader::new(&*session)).is_some());
                write!(session, "{report}\n{cut}").unwrap();
            });
            let stopped = StepEnd::Unfinished {
                reason: "the executor stopped during the session".into(),
                known: true,
                usage: None,
                stop: None,
                cause: None,
            };
            assert_eq!(end, Ok(stopped), "{cut}");
        }
    }

    #[test]
    fn an_order_whose_write_fails_ends_for_an_executor_that_still_waits_for_its_rest() {
        let (own, mut executor) = UnixStream::pair().unwrap();
        // the order is longer than the connection takes, and nobody reads it meanwhile
        let limit = Some(Duration::from_millis(10));
        own.set_write_timeout(limit).unwrap();
        let mut connection = Connection {
            reader: BufReader::new(own.try_clone().unwrap()),
            writer: own,
        };
        send_message(&mut executor, SessionReport::Progress { tokens: 7 }).unwrap();
        let order = Order::EndWork(EndWork {
            order: EndWorkOrder::EndWork,
            work: "w".repeat(4_000_000),
            filed_at: 7,
        });
        let answer: SessionReport = connection.send(order, || ()).unwrap();
        assert_eq!(answer, SessionReport::Progress { tokens: 7 });
        let limit = Some(Duration::from_secs(5));
        executor.set_read_timeout(limit).unwrap();
        let read = io::copy(&mut executor, &mut io::sink());
        assert!(read.is_ok(), "the executor waits for the rest: {read:?}");
    }

    #[test]
    fn the_refusal_of_an_order_is_heard_although_its_contents_are_still_being_sent() {
        let mut request = request("w1");
        // more than the connection takes while nobody reads it
        request.folder = vec![FileEntry {
            path: "steps/plan.md".into(),
            content: vec![b'a'; 4_000_000],
        }];
        let end = answered("refused-early", request, |session| {
            session.shutdown(Shutdown::Read).unwrap();
            let failure = Failure {
                code: "invalid-order".into(),
                description: "cannot be read".into(),
                retry_safe: true,
                problems: Vec::new(),
            };
            send_message(session, SessionReport::Refused { failure }).unwrap();
        });
        assert_eq!(end, Ok(refused("cannot be read")));
    }

    #[test]
    fn an_executor_of_another_component_or_version_gets_no_order_and_the_reason_names_it() {
        let right = || MACHINE.hello("factory-executor", VERSION);
        let (mut major, mut minor, mut package, mut component) =
            (right(), right(), right(), right());
        major.protocol.major = 21;
        // the contract of the factory before this one, and below its package
        (minor.protocol.min, minor.protocol.max) = (0, 0);
        package.version = "0.3.0".into();
        component.component = "factory-ui".into();
        for (own, told) in [
            (
                major,
                format!(
                    "factory-executor {VERSION} speaks the machine contract 21.1..21.1, factory-engine {VERSION} asked for 20.1..20.1"
                ),
            ),
            (
                minor,
                format!(
                    "factory-executor {VERSION} speaks the machine contract 20.0..20.0, factory-engine {VERSION} asked for 20.1..20.1"
                ),
            ),
            (
                package,
                format!(
                    "factory-engine {VERSION} works with factory-executor >=0.4.0 <1.0.0 and not with 0.3.0"
                ),
            ),
            (
                component,
                "the peer on the local channel is factory-ui and not factory-executor".into(),
            ),
        ] {
            let (root, listener, executor) = played("another-version");
            let end = std::thread::scope(|scope| {
                let step = scope.spawn(|| {
                    executor.run_step(request("w1"), &mut |_| panic!("a start was recorded"))
                });
                greeted(&listener, &own);
                step.join().unwrap()
            });
            // the engine tries such an executor again, and the work waits for it with the reason
            assert_eq!(end, Err(told));
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn an_executor_that_takes_no_new_work_records_no_start_and_is_asked_for_the_rest() {
        let (root, listener, executor) = played("refuses-work");
        let refusing = || {
            let (stream, _) = listener.accept().unwrap();
            let own = MACHINE.hello("factory-executor", VERSION);
            let refuses = || Some(contracts::EXECUTOR_DRAINING.to_string());
            let opened =
                contracts::greet_for_work(stream, "factory-engine", &MACHINE, &own, refuses);
            opened.unwrap().unwrap()
        };
        let drains = contracts::no_new_work(contracts::EXECUTOR_DRAINING).description;
        std::thread::scope(|scope| {
            let step =
                || scope.spawn(|| executor.run_step(request("w1"), &mut |_| panic!("a start")));
            // before the preparation, and after it
            let refused = step();
            assert!(closed(&mut refusing().1), "a preparation was ordered");
            assert_eq!(refused.join().unwrap(), Err(drains.clone()));
            let refused = step();
            let heads = Vec::new();
            send_message(&mut ordered(&listener), PrepareReport::Prepared { heads }).unwrap();
            assert!(closed(&mut refusing().1), "a session was ordered");
            assert_eq!(refused.join().unwrap(), Err(drains.clone()));

            let ended = scope.spawn(|| executor.end_work("w1", 7, &[], false, false));
            let (mut reader, mut writer) = refusing();
            let order = received(&mut reader).unwrap();
            assert!(matches!(order, Order::EndWork(_)), "{order:?}");
            let end = EndRemovedEnd::Removed;
            let removed = EndReport::Removed(EndRemoved { end });
            send_message(&mut writer, removed).unwrap();
            assert_eq!(ended.join().unwrap(), Cleanup::default());
            let read = scope.spawn(|| Machine::unfinished_files(&executor)("w1", 7, &[7], None));
            let (mut reader, mut writer) = refusing();
            let order = received(&mut reader).unwrap();
            assert!(matches!(order, Order::ReadUnfinished(_)), "{order:?}");
            let (files, asked) = (vec!["steps/plan.md".into()], None);
            send_message(&mut writer, UnfinishedReport::Found { files, asked }).unwrap();
            let files = vec!["steps/plan.md".to_string()];
            assert_eq!(read.join().unwrap(), Ok(Ok((files, None))));
        });
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn files_that_the_executor_did_not_remove_stayed_with_its_reason() {
        let (root, listener, executor) = played("files-not-removed");
        let failure = Failure {
            code: "executor-failed".into(),
            description: "a mount holds the folder".into(),
            retry_safe: true,
            problems: Vec::new(),
        };
        let end = EndRefusedEnd::Refused;
        let refused = || {
            EndReport::Refused(EndRefused {
                end,
                failure: failure.clone(),
            })
        };
        std::thread::scope(|scope| {
            let ends = || scope.spawn(|| executor.end_work("w1", 7, &[], false, false));
            let ended = ends();
            send_message(&mut ordered(&listener), refused()).unwrap();
            let stayed = ended.join().unwrap();
            assert_eq!(stayed.files_stayed.as_ref(), Some(&failure.description));
            assert!(stayed.left.is_empty());
            let ended = ends();
            drop(ordered(&listener));
            let stayed = ended.join().unwrap().files_stayed.unwrap();
            let lost = "the connection to the executor was lost, the order may still run: ";
            assert!(stayed.starts_with(lost), "{stayed}");
            let again = scope.spawn(|| Machine::remove_files(&executor, "w1", 7));
            send_message(&mut ordered(&listener), refused()).unwrap();
            assert_eq!(again.join().unwrap(), Err(failure.description.clone()));
        });
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_executor_that_is_not_there_is_told_apart_from_one_that_the_owner_stopped() {
        let (root, listener, executor) = played("not-there");
        let code = || {
            executor
                .place
                .connect(false, || false)
                .err()
                .map(|failure| failure.code)
        };
        let state = &executor.place.state;
        contracts::keep_stop_intent(state).unwrap();
        std::thread::scope(|scope| {
            let opened = scope.spawn(code);
            welcomed(&listener);
            assert_eq!(opened.join().unwrap(), None);
        });
        drop(listener);
        assert_eq!(code().as_deref(), Some("executor-stopped"));
        contracts::end_stop_intent(state).unwrap();
        assert_eq!(code().as_deref(), Some("executor-unreachable"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_session_whose_end_the_executor_cannot_confirm_is_lost_with_the_executor() {
        let by = |code: &str| {
            let failure = Failure {
                code: code.into(),
                description: "work w1: the session: processes of it are alive".into(),
                retry_safe: false,
                problems: Vec::new(),
            };
            ended_by(code, SessionReport::Refused { failure })
        };
        assert_eq!(
            by("unresolved-execution"),
            Ok(StepEnd::Unfinished {
                reason: "the executor stopped during the session".into(),
                known: true,
                usage: None,
                stop: None,
                cause: None,
            })
        );
        assert_eq!(
            by("executor-failed"),
            Ok(refused("work w1: the session: processes of it are alive")),
            "the code alone tells, not the text"
        );
    }

    #[test]
    fn a_session_its_harness_cut_ends_with_its_cause_the_reset_of_a_limit_and_its_usage() {
        let usage = SessionUsage {
            tokens: Some(1500),
            ..SessionUsage::default()
        };
        let resets_at = Some(1_788_000_000);
        for (told, cause) in [
            (
                SessionCause::Limit { resets_at: None },
                Cause::Limit { resets_at: None },
            ),
            (
                SessionCause::Limit { resets_at },
                Cause::Limit { resets_at },
            ),
            (SessionCause::Login, Cause::Login),
        ] {
            let cut = SessionReport::Unfinished {
                reason: "said".into(),
                known: true,
                cause: Some(told),
                usage: usage.clone(),
            };
            assert_eq!(
                ended_by("cut", cut),
                Ok(StepEnd::Unfinished {
                    reason: "said".into(),
                    known: true,
                    usage: Some(recorded(usage.clone())),
                    stop: None,
                    cause: Some(cause),
                })
            );
        }
    }

    #[test]
    fn a_login_that_a_preparation_misses_ends_the_turn_by_its_cause_before_a_session_starts() {
        let (root, listener, executor) = played("held");
        let end = std::thread::scope(|scope| {
            let step = scope.spawn(|| executor.run_step(request("w1"), &mut |_| panic!("started")));
            let reason = "Fake has no login".into();
            send_message(&mut ordered(&listener), PrepareReport::Held { reason }).unwrap();
            step.join().unwrap()
        });
        let _ = std::fs::remove_dir_all(root);
        assert_eq!(
            end,
            Ok(StepEnd::Unfinished {
                reason: "Fake has no login".into(),
                known: true,
                usage: None,
                stop: None,
                cause: Some(Cause::Login),
            })
        );
    }

    fn repository(name: &str, start: Option<&str>) -> StepRepository {
        StepRepository {
            name: name.into(),
            writable: true,
            address: format!("github:owner/{name}"),
            base: "main".into(),
            start: start.map(String::from),
            commit: None,
            recorded: Vec::new(),
            pushed: false,
            pull_request: None,
            reopen: false,
            reviews: Vec::new(),
            closed: None,
        }
    }

    #[test]
    fn a_closed_repository_is_read_at_the_head_after_its_merge_which_is_asked_for_once() {
        let closed_at = |name: &str, head: Option<&str>| StepRepository {
            commit: Some("4444".into()),
            closed: Some(Closed {
                url: "https://github.com/owner/web/pull/9".into(),
                head: head.map(String::from),
                remerges: false,
            }),
            ..repository(name, Some("1111"))
        };
        let mut request = request("w1");
        request.repositories = vec![
            repository("api", Some("1111")),
            closed_at("web", None),
            closed_at("docs", Some("5555")),
        ];
        let (root, listener, executor) = played("closed-repository");
        let learned = Mutex::new(Learned::default());
        let [prepared, session] = std::thread::scope(|scope| {
            scope.spawn(|| {
                executor.run_step(request.clone(), &mut |found| {
                    *lock(&learned) = found.clone();
                    Ok(request.clone())
                })
            });
            let mut stream = welcomed(&listener);
            let prepared = received(&mut BufReader::new(&stream)).unwrap();
            let heads = vec![RepositoryCommit {
                repository: "web".into(),
                commit: "7777".into(),
            }];
            send_message(&mut stream, PrepareReport::Prepared { heads }).unwrap();
            let stream = welcomed(&listener);
            [prepared, received(&mut BufReader::new(&stream)).unwrap()]
        });
        let _ = std::fs::remove_dir_all(root);
        let (Order::PrepareWork(prepared), Order::RunSession(session)) = (prepared, session) else {
            panic!("other orders");
        };
        let bases = prepared.repositories.into_iter().map(|of| of.base);
        assert_eq!(
            bases.collect::<Vec<_>>(),
            [None, Some("main".to_string()), None]
        );
        let found = session.repositories.iter();
        let found = found.map(|of| (of.writable, of.start.as_str(), of.merged));
        assert_eq!(
            found.collect::<Vec<_>>(),
            [
                (true, "1111", None),
                (false, "7777", Some(true)),
                (false, "5555", Some(true))
            ]
        );
        let heads = vec![RecordedCommit {
            repository: "web".into(),
            commit: "7777".into(),
        }];
        assert_eq!(
            learned.into_inner().unwrap(),
            Learned {
                heads,
                ..Learned::default()
            }
        );
    }

    #[test]
    fn a_preparation_asks_for_the_head_of_a_base_only_where_no_start_commit_is_recorded() {
        let (root, listener, executor) = played("bases");
        let mut request = request("w1");
        request.repositories = vec![repository("api", Some("1111")), repository("web", None)];
        let bases: Vec<_> = std::thread::scope(|scope| {
            let step = scope.spawn(|| executor.run_step(request, &mut |_| panic!("started")));
            let mut stream = welcomed(&listener);
            let order = received(&mut BufReader::new(&stream)).unwrap();
            let reason = "Fake has no login".into();
            send_message(&mut stream, PrepareReport::Held { reason }).unwrap();
            step.join().unwrap().unwrap();
            let Order::PrepareWork(order) = order else {
                panic!("{order:?}");
            };
            order.repositories.into_iter().map(|of| of.base).collect()
        });
        let _ = std::fs::remove_dir_all(root);
        assert_eq!(bases, [None, Some("main".to_string())]);
    }

    #[test]
    fn a_handover_the_engine_cannot_take_ends_the_session_with_its_usage() {
        let usage = SessionUsage {
            tokens: Some(1500),
            ..SessionUsage::default()
        };
        let handed_over = SessionReport::HandedOver {
            result: Bytes(br#"{"verdict":"passed"}"#.to_vec()),
            files: vec![SentFile::new(
                "factory/request.md\nstatus: ended".into(),
                Vec::new(),
            )],
            removed: Vec::new(),
            commits: Vec::new(),
            usage: usage.clone(),
        };
        assert_eq!(
            ended_by("handover", handed_over),
            Ok(StepEnd::Unfinished {
                reason:
                    "the executor handed back `factory/request.md\\u{a}status: ended`, not a file of steps"
                        .into(),
                known: true,
                usage: Some(recorded(usage)),
                stop: None,
                cause: None,
            })
        );
    }

    #[test]
    fn a_list_the_executor_let_through_is_judged_by_the_step_and_the_repositories_of_the_work() {
        let listed = SessionReport::HandedOver {
            result: Bytes(
                br#"{"verdict":"child-works","children":[{"request":"Fix it.","repositories":[{"name":"web","writable":true}]}]}"#
                    .to_vec(),
            ),
            files: Vec::new(),
            removed: Vec::new(),
            commits: Vec::new(),
            usage: SessionUsage::default(),
        };
        let ended = |names_flow: bool, writable| {
            let mut request = request("w1");
            if let StepKind::Session { child_works, .. } = &mut request.kind {
                *child_works = names_flow.then(|| ChildWorks {
                    flow: "fix".into(),
                    collected: false,
                });
            }
            request.repositories = vec![StepRepository {
                name: "web".into(),
                writable,
                address: "github:owner/web".into(),
                base: "main".into(),
                start: Some("1111".into()),
                commit: None,
                recorded: Vec::new(),
                pushed: false,
                pull_request: None,
                reopen: false,
                reviews: Vec::new(),
                closed: None,
            }];
            reported("listed", request, listed.clone())
        };
        assert_eq!(
            ended(false, true),
            Ok(refused(
                "the result file is not valid: the step names no flow for child works"
            ))
        );
        assert_eq!(
            ended(true, false),
            Ok(refused(
                "the result file is not valid: child work 1 names the repository `web`, which this work holds read-only"
            ))
        );
        assert!(matches!(ended(true, true), Ok(StepEnd::Handed(_))));
    }

    #[test]
    fn a_refresh_that_fails_for_a_while_ends_the_turn_before_a_session_starts() {
        let (root, listener, mut executor) = played("refresh");
        let after = Duration::from_millis(1);
        executor.waiting.interval = after;
        let end = std::thread::scope(|scope| {
            let step = scope.spawn(|| executor.run_step(request("w1"), &mut |_| panic!("started")));
            let reason = "api: the network is down".into();
            send_message(&mut ordered(&listener), PrepareReport::Failed { reason }).unwrap();
            // a turn that orders the refresh once more finds no executor
            drop(listener);
            step.join().unwrap()
        });
        let _ = std::fs::remove_dir_all(root);
        assert_eq!(end, Ok(StepEnd::NotYet { after }));
    }

    #[test]
    fn a_push_that_failed_for_a_while_or_that_the_executor_refused_is_no_refusal_of_the_hosting() {
        let (root, listener, executor) = played("push");
        let repository = HostedRepository {
            name: "api".into(),
            slug: "owner/api".into(),
            base: "main".into(),
            branch: executor.branch("w1"),
        };
        let mut publisher = ExecutorPublisher(&executor.place);
        let mut pushed = |report: PushReport| {
            std::thread::scope(|scope| {
                let push = scope.spawn(|| publisher.push(&request("w1"), &repository, "1111"));
                send_message(&mut ordered(&listener), report).unwrap();
                push.join().unwrap()
            })
        };
        let reason = || "the remote end hung up".to_string();
        assert_eq!(
            pushed(PushReport::Failed { reason: reason() }),
            Ok(Err(HostingError::Transient(
                "the push failed for a while: the remote end hung up".into()
            )))
        );
        // a refusal of Git reads as one of the hosting, and what the machine lost as none
        for (lost, told) in [
            (None, HostingError::Refused(reason())),
            (Some(false), HostingError::Refused(reason())),
            (Some(true), HostingError::Lost(reason())),
        ] {
            let reason = reason();
            let report = PushReport::Rejected { reason, lost };
            assert_eq!(pushed(report), Ok(Err(told)));
        }
        // by this error the work waits for an executor
        let failure = Failure {
            code: "executor-failed".into(),
            description: reason(),
            retry_safe: false,
            problems: Vec::new(),
        };
        assert_eq!(pushed(PushReport::Refused { failure }), Err(reason()));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_step_whose_thread_dies_leaves_no_session_running_on_the_executor() {
        let (root, listener, executor) = played("dead");
        std::thread::scope(|scope| {
            let step = scope.spawn(|| executor.run_step(request("w1"), &mut |_| panic!("died")));
            let heads = Vec::new();
            send_message(&mut ordered(&listener), PrepareReport::Prepared { heads }).unwrap();
            let mut session = welcomed(&listener);
            assert!(step.join().is_err(), "the thread of the step lives on");
            assert!(closed(&mut session), "the session runs on");
        });
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_stop_and_a_running_total_reach_the_session_of_their_work_alone() {
        let (root, listener, executor) = played("sessions");
        let total = Machine::running_total(&executor);
        let shows = |first, second| {
            let mut shown = (total("w1"), total("w2"));
            for _ in 0..500 {
                if shown == (first, second) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
                shown = (total("w1"), total("w2"));
            }
            panic!("w1 and w2 show {shown:?} and not {:?}", (first, second));
        };
        std::thread::scope(|scope| {
            // a session that runs: the thread of its step and the executor's end of its connection
            let session = |work| {
                let (executor, request) = (&executor, request(work));
                let step = scope.spawn(move || {
                    executor.run_step(request.clone(), &mut |_| Ok(request.clone()))
                });
                let heads = Vec::new();
                send_message(&mut ordered(&listener), PrepareReport::Prepared { heads }).unwrap();
                (step, ordered(&listener))
            };
            let ((first, mut of_first), (second, mut of_second)) = (session("w1"), session("w2"));
            send_message(&mut of_first, SessionReport::Progress { tokens: 1500 }).unwrap();
            send_message(&mut of_second, SessionReport::Progress { tokens: 900 }).unwrap();
            shows(Some(1500), Some(900));

            Machine::stopper(&executor)("w1");
            assert!(closed(&mut of_first), "the session of w1 is not stopped");
            // the step ends with the word of the executor that the session has ended, and no sooner
            let killed = SessionReport::Unfinished {
                reason: "killed by SIGKILL".into(),
                known: false,
                cause: None,
                usage: SessionUsage::default(),
            };
            send_message(&mut of_first, killed).expect("the step of w1 ended before its session");
            let end = first.join().unwrap().unwrap();
            assert!(
                matches!(end, StepEnd::Unfinished { known: false, .. }),
                "{end:?}"
            );
            // the session of w1 is over, and that of w2 runs on until its own stop
            send_message(&mut of_second, SessionReport::Progress { tokens: 1000 }).unwrap();
            shows(None, Some(1000));
            Machine::stopper(&executor)("w2");
            assert!(closed(&mut of_second), "the session of w2 is not stopped");
            // an executor that goes away before it has said so ends the step too
            drop(of_second);
            second.join().unwrap().unwrap();
        });
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_stop_that_comes_before_the_order_is_out_waits_for_its_last_content() {
        let mut request = request("w1");
        // more than the connection takes while nobody reads it
        let content = vec![b'a'; 4_000_000];
        request.folder = vec![FileEntry {
            path: "steps/plan.md".into(),
            content: content.clone(),
        }];
        let (root, listener, executor) = played("stop-early");
        std::thread::scope(|scope| {
            let step = scope.spawn(|| {
                executor.run_step(request.clone(), &mut |_| {
                    // the connection is there, and the order is not begun
                    Machine::stopper(&executor)("w1");
                    Ok(request.clone())
                })
            });
            let heads = Vec::new();
            send_message(&mut ordered(&listener), PrepareReport::Prepared { heads }).unwrap();
            let mut session = welcomed(&listener);
            std::thread::sleep(Duration::from_millis(200));
            // and once more in the middle of it
            Machine::stopper(&executor)("w1");
            let mut reader = BufReader::new(session.try_clone().unwrap());
            let Some(Order::RunSession(order)) = received(&mut reader) else {
                panic!("another order came");
            };
            assert_eq!(order.folder[0].content, content);
            assert_eq!((order.parent, order.children), (None, None));
            assert!(closed(&mut session), "the session is not stopped");
            let report = SessionReport::Unfinished {
                reason: "stopped".into(),
                known: true,
                cause: None,
                usage: SessionUsage::default(),
            };
            send_message(&mut session, report).unwrap();
            assert_eq!(step.join().unwrap(), Ok(refused("stopped")));
        });
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_stop_during_a_preparation_closes_its_connection_and_waits_for_no_report() {
        let (root, listener, executor) = played("stop-prepare");
        std::thread::scope(|scope| {
            let step = scope.spawn(|| executor.run_step(request("w1"), &mut |_| panic!("started")));
            let mut preparation = ordered(&listener);
            Machine::stopper(&executor)("w2");
            preparation
                .set_read_timeout(Some(Duration::from_millis(100)))
                .unwrap();
            let read = preparation.read(&mut [0]).map_err(|error| error.kind());
            assert_eq!(read, Err(io::ErrorKind::WouldBlock), "w2 stopped w1");
            Machine::stopper(&executor)("w1");
            // before the thread of the step is waited for, which would wait on with the preparation
            assert!(closed(&mut preparation), "the preparation goes on");
            let end = step.join().unwrap();
            assert!(end.is_err(), "{end:?}");
        });
        let _ = std::fs::remove_dir_all(root);
    }

    // the commit `one` in api of w1, filed at 5, which w2, filed at 7, is to have
    fn bringing(start: Option<&str>) -> Bringing {
        let commit = RecordedCommit {
            repository: "api".into(),
            commit: "one".into(),
        };
        Bringing {
            work: "w2".into(),
            filed_at: 7,
            from: "w1".into(),
            from_filed_at: 5,
            commits: vec![(commit, start.map(String::from))],
        }
    }

    fn refuses_to_bring() -> BringReport {
        BringReport::Refused {
            failure: Failure {
                code: "executor-failed".into(),
                description: "api is damaged".into(),
                retry_safe: true,
                problems: Vec::new(),
            },
        }
    }

    // takes the order that brings the commit and gives the connection on which it came
    fn asked_to_bring(listener: &UnixListener, start: Option<&str>) -> UnixStream {
        asked_to_bring_of(listener, "api", start)
    }

    fn asked_to_bring_of(
        listener: &UnixListener,
        repository: &str,
        start: Option<&str>,
    ) -> UnixStream {
        let stream = welcomed(listener);
        let order = received(&mut BufReader::new(&stream));
        let expected = Order::BringCommits(BringCommits {
            order: BringCommitsOrder::BringCommits,
            work: "w2".into(),
            filed_at: 7,
            branch: "factory/main/w2".into(),
            from: "w1".into(),
            from_filed_at: 5,
            repositories: vec![CommitToBring {
                repository: repository.into(),
                start: start.map(String::from),
                commit: "one".into(),
            }],
        });
        assert_eq!(order, Some(expected));
        stream
    }

    #[test]
    fn a_collection_tells_a_commit_that_lacks_its_start_from_an_order_that_failed() {
        let lacks = BringReport::LacksStart {
            repository: "api".into(),
        };
        for (report, end) in [
            (Some(BringReport::Brought), Ok(true)),
            (Some(lacks), Ok(false)),
            (Some(refuses_to_bring()), Err("api is damaged")),
            (None, Err("the connection to the executor was lost")),
        ] {
            let (root, listener, executor) = played("collected-report");
            let collection = bringing(Some("audit"));
            let brought = std::thread::scope(|scope| {
                let brings = scope.spawn(|| executor.bring_commits(&collection));
                let mut stream = asked_to_bring(&listener, Some("audit"));
                if let Some(report) = report {
                    send_message(&mut stream, report).unwrap();
                }
                drop(stream);
                brings.join().unwrap()
            });
            std::fs::remove_dir_all(root).unwrap();
            match (&brought, &end) {
                (Err(told), Err(starts)) => assert!(told.starts_with(starts), "{told}"),
                _ => assert_eq!(brought.as_ref().ok(), end.as_ref().ok(), "{brought:?}"),
            }
            assert!(lock(&executor.preparing).is_empty());
        }
    }

    #[test]
    fn the_commits_of_a_parent_are_asked_for_before_the_preparation_which_tells_those_that_are_lost()
     {
        let mut from_parent = bringing(None);
        let web = RecordedCommit {
            repository: "web".into(),
            commit: "one".into(),
        };
        from_parent.commits.push((web, None));
        let child = StepRequest {
            from_parent: Some(from_parent),
            ..request("w2")
        };
        // a preparation that ends the turn, behind each answer that lets it come
        let reason = String::from("no login");
        let lacks = BringReport::LacksStart {
            repository: "api".into(),
        };
        for report in [BringReport::Brought, lacks] {
            let (root, listener, executor) = played("collected-from-parent");
            let end = std::thread::scope(|scope| {
                let step = scope.spawn(|| executor.run_step(child.clone(), &mut |_| panic!()));
                send_message(&mut asked_to_bring(&listener, None), report).unwrap();
                // one that is lost in a repository holds up none of another
                let mut web = asked_to_bring_of(&listener, "web", None);
                send_message(&mut web, BringReport::Brought).unwrap();
                let held = PrepareReport::Held {
                    reason: reason.clone(),
                };
                send_message(&mut ordered(&listener), held).unwrap();
                step.join().unwrap()
            });
            std::fs::remove_dir_all(root).unwrap();
            assert!(matches!(end, Ok(StepEnd::Unfinished { .. })), "{end:?}");
        }

        // a refusal and a lost executor bring the work back later, and a stop gives the order up
        for ends in ["refused", "lost", "stopped"] {
            let (root, listener, executor) = played("collected-from-parent-fails");
            std::thread::scope(|scope| {
                let step = scope.spawn(|| executor.run_step(child.clone(), &mut |_| panic!()));
                let mut stream = asked_to_bring(&listener, None);
                match ends {
                    "refused" => send_message(&mut stream, refuses_to_bring()).unwrap(),
                    "lost" => drop(stream),
                    _ => {
                        Machine::stopper(&executor)("w2");
                        assert!(closed(&mut stream), "the order goes on");
                    }
                }
                let end = step.join().unwrap();
                assert!(end.is_err(), "{ends}: {end:?}");
            });
            // nothing else was ordered
            listener.set_nonblocking(true).unwrap();
            assert!(listener.accept().is_err(), "{ends}");
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn a_stop_before_the_executor_welcomed_the_engine_orders_no_preparation() {
        let (root, listener, executor) = played("stop-unwelcomed");
        std::thread::scope(|scope| {
            let step = scope.spawn(|| executor.run_step(request("w1"), &mut |_| panic!("started")));
            // the executor has taken the connection and says nothing yet
            let (stream, _) = listener.accept().unwrap();
            Machine::stopper(&executor)("w1");
            let own = MACHINE.hello("factory-executor", VERSION);
            let opened = contracts::greet(stream, "factory-engine", &MACHINE, &own).unwrap();
            let (_, mut preparation) = opened.expect("the engine is welcome");
            assert!(closed(&mut preparation), "the preparation is ordered");
            assert!(step.join().unwrap().is_err());
        });
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn what_a_turn_leaves_is_that_of_its_work_step_and_visit_until_the_cleanup_of_the_work() {
        let channel = PathBuf::from("/nonexistent/executor.sock");
        let executor = machine(channel, PathBuf::new());
        let visits = [
            ("w1", "wait-for-checks", 1),
            ("w1", "wait-for-checks", 2),
            ("w1", "wait-for-merge", 2),
            ("w2", "wait-for-checks", 1),
        ]
        .map(|(work, step, visit)| (work.to_string(), step.to_string(), visit));
        for (work, step, visit) in visits.clone() {
            // with no repository a turn passes and asks the hosting for nothing
            let turn = StepRequest {
                step,
                visit,
                ..request(&work)
            };
            executor.operate(Operation::WaitForMerge, &turn).unwrap();
        }
        assert!(lock(&executor.remembered).keys().eq(&visits));

        executor.end_work("w1", 7, &[], false, false);
        assert!(lock(&executor.remembered).keys().eq(&visits[3..]));
    }
}
