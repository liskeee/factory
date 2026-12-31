use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{MetadataExt, symlink};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once, mpsc};
use std::thread;
use std::time::Duration;

use contracts::{CLIENT, Request, Response, SentRequest};
use domain::{Asked, Cleanup, Event, ListedWork, RecordedCommit, State, StepKind, Usage, Verdict};
use serde_json::Value;
use workflow::{
    Bringing, Budget, FileEntry, Learned, Machine, RunningTotal, StepEnd, StepOutcome,
    StepRepository, StepRequest, Stopper,
};

// What the stand-in does with the order of a step.
enum Answer {
    // refuses it before the session starts, as where no executor takes it
    Refuses(String),
    // ends it before the session starts
    Unstarted(Box<StepEnd>),
    Ends(Box<StepEnd>),
    // fails once the start of the session is recorded
    Fails(String),
    // the thread of the step dies, once the start of the session is recorded
    Dies,
}

// The steps the engine is to run, in turn, each with its answer.
type Script = VecDeque<(String, Answer)>;

#[derive(Clone, Default)]
pub struct StandIn {
    // the work whose script, hold and running total this one sets and whose steps it shows; with none it sets the
    // script and the running total of every work that has none of its own, and holds every work
    work: Option<String>,
    script: Arc<Mutex<BTreeMap<Option<String>, Script>>>,
    seen: Arc<Mutex<Vec<StepRequest>>>,
    // each work the engine had cleaned up, with the `cancelled` of the order
    cleaned: Arc<Mutex<Vec<(String, bool)>>>,
    left: Arc<Mutex<Vec<String>>>,
    stopped: Arc<Mutex<Vec<String>>>,
    held: Arc<Mutex<BTreeSet<Option<String>>>>,
    running_total: Arc<Mutex<BTreeMap<Option<String>, u64>>>,
    budget: Arc<Budget>,
    // the works whose step runs
    running: Arc<Mutex<BTreeSet<String>>>,
    cleanups_held: Arc<AtomicBool>,
    dies_at_cleanup: Arc<AtomicBool>,
    dies_at_collection: Arc<AtomicBool>,
    collections_held: Arc<AtomicBool>,
    // each collection the engine asked for, and the works whose commits lack their start
    collections: Arc<Mutex<Vec<Bringing>>>,
    lacking: Arc<Mutex<BTreeSet<String>>>,
    // what the engine did that it never may
    faults: Arc<Mutex<Vec<String>>>,
}

impl StandIn {
    // the stand-in as one work meets it
    pub fn of(&self, work: &str) -> StandIn {
        StandIn {
            work: Some(work.to_string()),
            ..self.clone()
        }
    }

    pub fn then(&self, step: &str, outcome: StepOutcome) -> &StandIn {
        self.then_end(step, StepEnd::Handed(outcome))
    }

    pub fn then_end(&self, step: &str, end: StepEnd) -> &StandIn {
        self.script(step, Answer::Ends(Box::new(end)))
    }

    pub fn then_unstarted(&self, step: &str, end: StepEnd) -> &StandIn {
        self.script(step, Answer::Unstarted(Box::new(end)))
    }

    pub fn then_refusal(&self, step: &str, reason: &str) -> &StandIn {
        self.script(step, Answer::Refuses(reason.to_string()))
    }

    pub fn then_failure(&self, step: &str, reason: &str) -> &StandIn {
        self.script(step, Answer::Fails(reason.to_string()))
    }

    pub fn then_death(&self, step: &str) -> &StandIn {
        self.script(step, Answer::Dies)
    }

    fn script(&self, step: &str, answer: Answer) -> &StandIn {
        let mut script = self.script.lock().unwrap();
        let queue = script.entry(self.work.clone()).or_default();
        queue.push_back((step.to_string(), answer));
        self
    }

    // a step that starts while the stand-in is held runs until it is released, and its answer is read then
    pub fn hold(&self) {
        self.held.lock().unwrap().insert(self.work.clone());
    }

    // the running total the held session reports
    pub fn progress(&self, tokens: u64) {
        let mut totals = self.running_total.lock().unwrap();
        totals.insert(self.work.clone(), tokens);
    }

    // the hosting has no request left for any work until this reset
    pub fn spend_budget(&self, resets_at: u64) {
        self.budget.spend(resets_at);
    }

    pub fn release(&self) {
        self.held.lock().unwrap().remove(&self.work);
    }

    // what the cleanup of every work leaves
    pub fn leave(&self, sentence: &str) {
        self.left.lock().unwrap().push(sentence.to_string());
    }

    // a cleanup that starts while the cleanups are held runs until they are held no more
    pub fn hold_cleanups(&self, held: bool) {
        self.cleanups_held.store(held, Ordering::SeqCst);
    }

    // the thread of every cleanup dies
    pub fn die_at_cleanup(&self) {
        self.dies_at_cleanup.store(true, Ordering::SeqCst);
    }

    // the thread of every collection dies until they die no more
    pub fn die_at_collection(&self, dies: bool) {
        self.dies_at_collection.store(dies, Ordering::SeqCst);
    }

    // a collection that starts while the collections are held brings its commits once they are held no more
    pub fn hold_collections(&self, held: bool) {
        self.collections_held.store(held, Ordering::SeqCst);
    }

    // the commits of this child work do not contain those that it started from
    pub fn lacks_start(&self) {
        let work = self.work.clone().unwrap();
        self.lacking.lock().unwrap().insert(work);
    }

    pub fn collections(&self) -> Vec<Bringing> {
        self.collections.lock().unwrap().clone()
    }

    pub fn stopped(&self, work: &str) -> bool {
        self.stopped.lock().unwrap().iter().any(|w| w == work)
    }

    pub fn wait_running(&self, step: &str) {
        for _ in 0..500 {
            if self.seen().iter().any(|request| request.step == step) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("{step} never ran");
    }

    pub fn seen(&self) -> Vec<StepRequest> {
        let seen = self.seen.lock().unwrap();
        let of_work =
            |request: &&StepRequest| self.work.as_ref().is_none_or(|w| *w == request.work);
        seen.iter().filter(of_work).cloned().collect()
    }

    pub fn last_seen(&self, step: &str) -> StepRequest {
        self.seen()
            .into_iter()
            .rev()
            .find(|request| request.step == step)
            .unwrap()
    }

    pub fn script_is_spent(&self) -> bool {
        let script = self.script.lock().unwrap();
        script.values().all(VecDeque::is_empty)
    }

    pub fn cleaned(&self, work: &str) -> bool {
        self.cancelled(work).is_some()
    }

    // whether the engine ordered the cleanup of the work as that of a work the owner ended;
    // the cleanup runs after the command that ended the work returned
    pub fn cancelled(&self, work: &str) -> Option<bool> {
        for _ in 0..500 {
            let cleaned = self.cleaned.lock().unwrap();
            if let Some((_, cancelled)) = cleaned.iter().find(|(id, _)| id == work) {
                return Some(*cancelled);
            }
            drop(cleaned);
            thread::sleep(Duration::from_millis(10));
        }
        None
    }

    // the works whose cleanup has begun, in that order
    pub fn cleaned_up(&self) -> Vec<String> {
        let cleaned = self.cleaned.lock().unwrap();
        cleaned.iter().map(|(work, _)| work.clone()).collect()
    }

    // a second step of a work whose step still runs, a cleanup beside a step of its work, a second cleanup, a step
    // after the cleanup and the collection of a work after its cleanup, which took its commits away
    pub fn faults(&self) -> Vec<String> {
        self.faults.lock().unwrap().clone()
    }

    fn fault(&self, fault: String) -> String {
        self.faults.lock().unwrap().push(fault.clone());
        fault
    }

    // The answer the script has for the order; an order it refuses or has nothing for is an error. A held step has
    // no answer before its release, but an order that starts no session does not wait for one.
    fn next_answer(&self, request: &StepRequest, held: bool) -> Result<Option<Answer>, String> {
        let own = Some(request.work.clone());
        let mut script = self.script.lock().unwrap();
        // a work with no script of its own takes the next entry of the one queue
        let queue = if script.contains_key(&own) { own } else { None };
        let queue = script.entry(queue).or_default();
        let unstarted =
            |answer: &Answer| matches!(answer, Answer::Refuses(_) | Answer::Unstarted(_));
        match queue.pop_front_if(|(_, answer)| !held || unstarted(answer)) {
            Some((step, _)) if step != request.step => Err(format!(
                "the stand-in expected {step}, the engine ran {}",
                request.step
            )),
            Some((_, Answer::Refuses(reason))) => Err(reason),
            Some((_, answer)) => Ok(Some(answer)),
            None if held => Ok(None),
            None => Err(format!("the stand-in has no result for {}", request.step)),
        }
    }

    fn scripted(
        &self,
        request: &StepRequest,
        started: &mut dyn FnMut(&Learned) -> Result<StepRequest, String>,
    ) -> Result<Answer, String> {
        let own = Some(request.work.clone());
        let held = || {
            let held = self.held.lock().unwrap();
            held.contains(&None) || held.contains(&own)
        };
        // no session starts for an order that is refused or ended before its start, nor in a turn that ends as not yet
        let mut answer = self.next_answer(request, held())?;
        let not_yet = |end: &StepEnd| matches!(end, StepEnd::NotYet { .. });
        let seen = match (&request.kind, &answer) {
            (_, Some(Answer::Unstarted(_))) => request.clone(),
            (_, Some(Answer::Ends(end))) if not_yet(end) => request.clone(),
            (StepKind::Session { .. }, _) => started(&Learned::default())?,
            _ => request.clone(),
        };
        self.seen.lock().unwrap().push(seen);
        while answer.is_none() && !self.stopped(&request.work) {
            thread::sleep(Duration::from_millis(10));
            if !held() {
                answer = self.next_answer(request, false)?;
            }
        }
        match answer {
            Some(answer) if !self.stopped(&request.work) => Ok(answer),
            _ => {
                // a stopped session takes a while to end, and no cleanup of its work begins before it has
                thread::sleep(Duration::from_millis(50));
                Ok(Answer::Ends(Box::new(StepEnd::Unfinished {
                    reason: "the session was stopped".into(),
                    known: true,
                    usage: None,
                    stop: None,
                    cause: None,
                })))
            }
        }
    }
}

impl Machine for StandIn {
    fn run_step(
        &self,
        request: StepRequest,
        started: &mut dyn FnMut(&Learned) -> Result<StepRequest, String>,
    ) -> Result<StepEnd, String> {
        let (work, step) = (request.work.clone(), request.step.clone());
        let cleaned = self.cleaned.lock().unwrap().clone();
        if cleaned.iter().any(|(id, _)| *id == work) {
            return Err(self.fault(format!("the engine ran {step} of {work} after its cleanup")));
        }
        if !self.running.lock().unwrap().insert(work.clone()) {
            return Err(self.fault(format!(
                "the engine ran {step} of {work} while a step of {work} ran"
            )));
        }
        let answer = self.scripted(&request, started);
        self.running.lock().unwrap().remove(&work);
        match answer? {
            Answer::Ends(end) | Answer::Unstarted(end) => Ok(*end),
            Answer::Refuses(reason) | Answer::Fails(reason) => Err(reason),
            Answer::Dies => panic!("the stand-in died at {step} of {work}"),
        }
    }

    fn end_work(
        &self,
        work: &str,
        _: u64,
        _: &[StepRepository],
        cancelled: bool,
        _: bool,
    ) -> Cleanup {
        if self.running.lock().unwrap().contains(work) {
            self.fault(format!(
                "the engine cleaned {work} up while a step of it ran"
            ));
        }
        let mut cleaned = self.cleaned.lock().unwrap();
        if cleaned.iter().any(|(id, _)| id == work) {
            self.fault(format!("the engine cleaned {work} up twice"));
        }
        cleaned.push((work.to_string(), cancelled));
        drop(cleaned);
        while self.cleanups_held.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(10));
        }
        if self.dies_at_cleanup.load(Ordering::SeqCst) {
            panic!("the stand-in died at the cleanup of {work}");
        }
        Cleanup {
            left: self.left.lock().unwrap().clone(),
            files_stayed: None,
        }
    }

    fn bring_commits(&self, collection: &Bringing) -> Result<bool, String> {
        let child = &collection.from;
        let cleaned = self.cleaned.lock().unwrap().clone();
        if cleaned.iter().any(|(id, _)| id == child) {
            return Err(self.fault(format!("the engine collected {child} after its cleanup")));
        }
        if self.dies_at_collection.load(Ordering::SeqCst) {
            panic!("the stand-in died at the collection of {child}");
        }
        self.collections.lock().unwrap().push(collection.clone());
        while self.collections_held.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(10));
        }
        Ok(!self.lacking.lock().unwrap().contains(child))
    }

    fn running_total(&self) -> RunningTotal {
        let totals = Arc::clone(&self.running_total);
        Arc::new(move |work| {
            let totals = totals.lock().unwrap();
            let own = totals.get(&Some(work.to_string()));
            own.or(totals.get(&None)).copied()
        })
    }

    fn budget(&self) -> Arc<Budget> {
        Arc::clone(&self.budget)
    }

    fn stopper(&self) -> Stopper {
        let stopped = Arc::clone(&self.stopped);
        Arc::new(move |work| stopped.lock().unwrap().push(work.to_string()))
    }
}

pub fn file(path: &str, content: &str) -> FileEntry {
    FileEntry {
        path: path.into(),
        content: content.as_bytes().to_vec(),
    }
}

pub fn passed(files: Vec<FileEntry>) -> StepOutcome {
    StepOutcome {
        verdict: Verdict::Passed { report: None },
        files,
        removed: Vec::new(),
        commits: Vec::new(),
        conflicts: Vec::new(),
        reviews: Vec::new(),
        pull_requests: Vec::new(),
        usage: None,
    }
}

pub fn not_passed(report: &str, files: Vec<FileEntry>) -> StepOutcome {
    StepOutcome {
        verdict: Verdict::NotPassed {
            report: report.into(),
        },
        files,
        removed: Vec::new(),
        commits: Vec::new(),
        conflicts: Vec::new(),
        reviews: Vec::new(),
        pull_requests: Vec::new(),
        usage: None,
    }
}

pub fn question(text: &str, recommendation: &str) -> StepOutcome {
    questions(&[(text, Some(recommendation))])
}

pub fn questions(asked: &[(&str, Option<&str>)]) -> StepOutcome {
    StepOutcome {
        verdict: Verdict::Question {
            questions: asked
                .iter()
                .map(|(question, recommendation)| Asked {
                    question: question.to_string(),
                    recommendation: recommendation.map(str::to_string),
                })
                .collect(),
        },
        files: Vec::new(),
        removed: Vec::new(),
        commits: Vec::new(),
        conflicts: Vec::new(),
        reviews: Vec::new(),
        pull_requests: Vec::new(),
        usage: None,
    }
}

pub fn proposal(report: &str, files: Vec<FileEntry>) -> StepOutcome {
    StepOutcome {
        verdict: Verdict::FlowProposal {
            report: report.into(),
        },
        files,
        removed: Vec::new(),
        commits: Vec::new(),
        conflicts: Vec::new(),
        reviews: Vec::new(),
        pull_requests: Vec::new(),
        usage: None,
    }
}

// the outcome of a session that ended with a list of child works, each with this request and every repository
pub fn listed(requests: &[&str], files: Vec<FileEntry>) -> StepOutcome {
    StepOutcome {
        verdict: Verdict::ChildWorks {
            children: requests
                .iter()
                .map(|request| ListedWork {
                    request: request.to_string(),
                    repositories: Vec::new(),
                })
                .collect(),
        },
        ..passed(files)
    }
}

// the outcome of a session that handed this commit of api over
pub fn committed(outcome: StepOutcome, commit: &str) -> StepOutcome {
    let commit = RecordedCommit {
        repository: "api".into(),
        commit: commit.into(),
    };
    StepOutcome {
        commits: vec![commit],
        ..outcome
    }
}

// the outcome of a session whose report carried this usage
pub fn used(outcome: StepOutcome, tokens: Option<u64>, context: Option<u64>) -> StepOutcome {
    StepOutcome {
        usage: Some(Usage {
            model: Some("claude-haiku-5-5".into()),
            harness_version: None,
            tokens,
            context_at_start: context,
            limits: Vec::new(),
        }),
        ..outcome
    }
}

pub fn holds(files: &[FileEntry], path: &str) -> Option<String> {
    files
        .iter()
        .find(|file| file.path == path)
        .map(|file| String::from_utf8_lossy(&file.content).into_owned())
}

pub struct Run {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

pub struct Waiting {
    shown: String,
    child: Child,
    stdout: BufReader<ChildStdout>,
    printed: String,
}

impl Waiting {
    // the sentence of the command, printed once the engine has accepted it
    pub fn accepted(&mut self) -> &str {
        self.stdout.read_line(&mut self.printed).unwrap();
        &self.printed
    }

    // Returns once a command that prints nothing takes Ctrl-C as the end of its waiting, for which it blocks SIGINT.
    pub fn takes_ctrl_c(&self) {
        let timeout = self.child.id();
        let blocks = || {
            let children = format!("/proc/{timeout}/task/{timeout}/children");
            let command = fs::read_to_string(children).ok()?;
            let status = fs::read_to_string(format!("/proc/{}/status", command.trim())).ok()?;
            let status = status.strip_prefix("Name:\tfactory\n")?;
            let mask = status
                .lines()
                .find_map(|line| line.strip_prefix("SigBlk:\t"))?;
            Some(u64::from_str_radix(mask, 16).unwrap() & (1 << (libc::SIGINT - 1)) != 0)
        };
        for _ in 0..500 {
            if blocks() == Some(true) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("the command never waited");
    }

    pub fn interrupt(&self) {
        let pid = self.child.id().to_string();
        let sent = Command::new("kill").args(["-INT", &pid]).status().unwrap();
        assert!(sent.success());
    }

    pub fn finish(mut self, factory: &Factory) -> Run {
        self.stdout.read_to_string(&mut self.printed).unwrap();
        let mut stderr = String::new();
        let _ = self
            .child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr);
        let status = self.child.wait().unwrap();
        let run = Run {
            status: status.code().unwrap_or(-1),
            stdout: self.printed,
            stderr,
        };
        factory.record(&self.shown, &run);
        run
    }
}

pub struct Factory {
    pub root: PathBuf,
    pub stand_in: StandIn,
    transcript: Option<PathBuf>,
    processes: Vec<Process>,
    // the engine of `start`, which runs in the test process
    engine: Option<factory_engine::Engine>,
    // the instance the programs and the CLI run as, `None` for the default one
    pub instance: Option<String>,
    // the CLI that the commands of the scenario run
    pub cli: PathBuf,
    // where the local channels are, and the service manager of the user where the scenario needs the real one
    pub runtime: PathBuf,
}

// a program the test runs, with what it takes to start it again
struct Process {
    name: String,
    variables: Vec<(String, String)>,
    channel: String,
    child: Child,
}

impl Drop for Factory {
    fn drop(&mut self) {
        for process in &mut self.processes {
            let _ = process.child.kill();
            let _ = process.child.wait();
        }
        // the engine of a scenario with services calls `systemctl` up to its end
        let expects_calls = self.path("services").exists();
        if expects_calls {
            self.end_services();
        }
        // a failed scenario keeps its root with the logs of its programs
        if thread::panicking() {
            return;
        }
        if let Some(engine) = &self.engine {
            // what the scenario still holds ends first, since the stop waits for it
            self.stand_in.held.lock().unwrap().clear();
            self.stand_in.hold_cleanups(false);
            self.stand_in.hold_collections(false);
            engine.stop();
            let (says, heard) = mpsc::channel();
            let engine = engine.clone();
            thread::spawn(move || says.send(engine.wait()));
            let ended = heard.recv_timeout(Duration::from_secs(30));
            ended.expect("the engine of the scenario runs on").unwrap();
        }
        // a scenario that expects calls takes the file away once it has read them
        let calls = fs::read_to_string(self.root.join("systemctl.log")).unwrap_or_default();
        assert!(
            calls.is_empty() || expects_calls,
            "the scenario called systemctl:\n{calls}"
        );
        // an engine starts on no log with an event that does not apply, so one that recorded such an event would shut
        // the owner out of his store
        let store = self.path(&format!("data/{}/workspace", self.directory()));
        let log = host_git(&store)
            .args(["cat-file", "blob", "HEAD:events.jsonl"])
            .output();
        if let Some(log) = log.ok().filter(|log| log.status.success()) {
            let mut events: Vec<Event> = Vec::new();
            for record in serde_json::Deserializer::from_slice(&log.stdout).into_iter::<Value>() {
                let recorded = record.unwrap()["events"].take();
                events.extend(serde_json::from_value::<Vec<Event>>(recorded).unwrap());
            }
            let state = State::fold(events.iter().map(|event| (0, 0, event)));
            assert_eq!(state.fault, None, "no engine would start on the store");
        }
        // The Git of an engine that was killed above may still write a record. What it writes while the root is removed
        // stays, and once the root is gone it writes nothing: the root is removed until it stays away.
        for _ in 0..100 {
            let _ = fs::remove_dir_all(&self.root);
            thread::sleep(Duration::from_millis(20));
            if !self.root.exists() {
                return;
            }
        }
    }
}

pub fn program(name: &str) -> PathBuf {
    static BUILT: Once = Once::new();
    BUILT.call_once(|| {
        let status = Command::new(env!("CARGO"))
            .args([
                "build",
                "--quiet",
                "--package",
                "factory-engine",
                "--package",
                "factory-executor",
            ])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .status()
            .unwrap();
        assert!(status.success(), "cannot build the engine and the executor");
    });
    Path::new(env!("CARGO_BIN_EXE_factory")).with_file_name(name)
}

// the socket that stands at the path, if any
fn socket_at(channel: &Path) -> Option<u64> {
    Some(fs::metadata(channel).ok()?.ino())
}

// The socket of a program that was killed stays until the new one puts its own in the place, and a child that the killed
// one was just starting may still take a connection there. So the new one listens once another socket than `before`
// takes one.
fn wait_for(channel: &Path, before: Option<u64>, log: &Path) {
    for _ in 0..500 {
        if socket_at(channel) != before && UnixStream::connect(channel).is_ok() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    // a scenario may give its program a device for a log, which never ends
    let told = if log.is_file() {
        read(log)
    } else {
        String::new()
    };
    panic!("no process listens at {}: {told}", channel.display());
}

impl Factory {
    // This engine runs in the test process and has the home, the PATH and the bus of the person who runs the tests. It
    // calls no `systemctl`: that is for the machine of an engine to do, and here the stand-in is the machine.
    pub fn start(name: &str) -> Factory {
        let mut factory = Factory::without_programs(name);
        let options = factory_engine::Options {
            instance: "main".into(),
            workspace: factory.path("data/factory/workspace"),
            works: factory.path("state/factory/works"),
            configuration: factory.path("config/factory"),
            channel: factory.path("run/factory/engine.sock"),
        };
        let engine = factory_engine::start(options, factory.stand_in.clone()).unwrap();
        factory.engine = Some(engine);
        factory
    }

    pub fn start_processes(name: &str) -> Option<Factory> {
        Factory::start_processes_with(name, &[], &[])
    }

    pub fn start_processes_with(
        name: &str,
        executor: &[(&str, String)],
        engine: &[(&str, String)],
    ) -> Option<Factory> {
        Factory::start_instance(name, None, executor, engine)
    }

    pub fn start_instance(
        name: &str,
        instance: Option<&str>,
        executor: &[(&str, String)],
        engine: &[(&str, String)],
    ) -> Option<Factory> {
        let mut factory = Factory::for_sessions(name)?;
        factory.instance = instance.map(str::to_string);
        let directory = factory.directory();
        factory.note("The test starts factory-executor with the stand-in harness, then factory-engine, as processes.");
        factory.spawn(
            "factory-executor",
            executor,
            &format!("run/{directory}/executor.sock"),
        );
        factory.spawn(
            "factory-engine",
            engine,
            &format!("run/{directory}/engine.sock"),
        );
        Some(factory)
    }

    // the same as `without_programs` for a scenario whose sessions run
    pub fn for_sessions(name: &str) -> Option<Factory> {
        if !Path::new("/usr/bin/bwrap").is_file() {
            eprintln!("skipped: sessions run only under bubblewrap, and /usr/bin/bwrap is missing");
            return None;
        }
        let factory = Factory::without_programs(name);
        fs::create_dir_all(factory.path("scenes")).unwrap();
        Some(factory)
    }

    // a root in which no program of the factory runs
    pub fn without_programs(name: &str) -> Factory {
        let root = fresh_root(name);
        Factory {
            cli: env!("CARGO_BIN_EXE_factory").into(),
            runtime: root.join("run"),
            root,
            stand_in: StandIn::default(),
            transcript: transcript(name),
            processes: Vec::new(),
            engine: None,
            instance: None,
        }
    }

    // starts the program and gives its process id once it listens
    pub fn spawn(&mut self, name: &str, settings: &[(&str, String)], channel: &str) -> u32 {
        let variables: Vec<(String, String)> = settings
            .iter()
            .map(|(variable, value)| (variable.to_string(), value.clone()))
            .collect();
        let child = self.launch(&[], name, &variables, channel);
        let pid = child.id();
        self.processes.push(Process {
            name: name.into(),
            variables,
            channel: channel.into(),
            child,
        });
        pid
    }

    // starts a program of the installation in the scenario and does not wait for it, as it is to end by itself
    pub fn spawn_installed(&mut self, name: &str) -> u32 {
        let mut command = Command::new(self.path(&format!("data/factory/components/{name}")));
        self.apart(&mut command);
        let log = fs::File::create(self.path(&format!("{name}.log"))).unwrap();
        let child = command.stdin(Stdio::null()).stderr(log).spawn().unwrap();
        let pid = child.id();
        self.processes.push(Process {
            name: name.into(),
            variables: Vec::new(),
            channel: String::new(),
            child,
        });
        pid
    }

    // kills the program at once, as a crash would; a program that ended before gives the status it ended with
    pub fn kill(&mut self, name: &str) -> Option<i32> {
        let process = self.process(name);
        process.child.kill().unwrap();
        process.child.wait().unwrap().code()
    }

    // sends the program SIGTERM, as the service manager does at a stop
    pub fn terminate(&mut self, name: &str) {
        let pid = self.process(name).child.id() as libc::pid_t;
        assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    }

    // the time the program has had a processor, in ticks of 10 ms
    pub fn processor_time(&mut self, name: &str) -> u64 {
        let stat = format!("/proc/{}/stat", self.process(name).child.id());
        let stat = fs::read_to_string(stat).unwrap();
        // the fields after the name, which may hold a space: the times are the 14th and the 15th of the line
        let fields = stat.rsplit_once(')').unwrap().1.split_whitespace();
        let times = fields.skip(11).take(2);
        times.map(|time| time.parse::<u64>().unwrap()).sum()
    }

    // how many files the program has open
    pub fn open_files(&mut self, name: &str) -> usize {
        let files = format!("/proc/{}/fd", self.process(name).child.id());
        fs::read_dir(files).unwrap().count()
    }

    // waits until the program has ended by itself and gives the status it ended with
    pub fn ended(&mut self, name: &str) -> Option<i32> {
        let child = &mut self.process(name).child;
        for _ in 0..500 {
            if let Some(ended) = child.try_wait().unwrap() {
                return ended.code();
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("{name} runs on");
    }

    // the program stands still, as one that hangs, until `thaw`; gives its process id
    pub fn freeze(&mut self, name: &str) -> libc::pid_t {
        let pid = self.process(name).child.id() as libc::pid_t;
        let mut status = 0;
        // the system tells of the stop once every thread of the program stands
        unsafe {
            assert_eq!(libc::kill(pid, libc::SIGSTOP), 0);
            assert_eq!(libc::waitpid(pid, &mut status, libc::WUNTRACED), pid);
        }
        assert!(libc::WIFSTOPPED(status), "{name} ended before: {status}");
        pid
    }

    pub fn thaw(&mut self, name: &str) {
        let pid = self.process(name).child.id() as libc::pid_t;
        assert_eq!(unsafe { libc::kill(pid, libc::SIGCONT) }, 0);
    }

    pub fn start_again(&mut self, name: &str) {
        self.start_again_behind(name, &[]);
    }

    // the same with the words of another program in front, which starts it, as bubblewrap does on a changed machine
    pub fn start_again_behind(&mut self, name: &str, front: &[&str]) {
        let process = self.process(name);
        let (variables, channel) = (process.variables.clone(), process.channel.clone());
        let child = self.launch(front, name, &variables, &channel);
        self.process(name).child = child;
    }

    // the program starts again with a log that takes no line, as on a full disk
    pub fn start_again_with_full_log(&mut self, name: &str) {
        self.kill(name);
        let log = self.path(&format!("{name}.log"));
        fs::remove_file(&log).unwrap();
        std::os::unix::fs::symlink("/dev/full", &log).unwrap();
        self.start_again(name);
    }

    // The program gets one more thread or process only while its user has fewer than this many; gives the limit it had.
    pub fn limit_threads(&mut self, name: &str, most: u64) -> u64 {
        let pid = self.process(name).child.id() as libc::pid_t;
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        let exchange = |new, old| unsafe { libc::prlimit(pid, libc::RLIMIT_NPROC, new, old) };
        assert_eq!(exchange(std::ptr::null(), &mut limit), 0);
        let before = std::mem::replace(&mut limit.rlim_cur, most);
        assert_eq!(exchange(&limit, std::ptr::null_mut()), 0);
        before
    }

    fn process(&mut self, name: &str) -> &mut Process {
        self.processes
            .iter_mut()
            .find(|process| process.name == name)
            .unwrap()
    }

    // Gives the scenario the service of the engine or of the executor, which runs the built program with these variables
    // too once `systemctl` starts it.
    pub fn serve(&self, name: &str, variables: &[(&str, &str)]) {
        self.serve_program(name, &program(name), variables);
    }

    // the same with the program that stands at the place
    pub fn serve_program(&self, name: &str, place: &Path, variables: &[(&str, &str)]) {
        let mut command = Command::new(place);
        self.on_machine(&mut command);
        command.envs(variables.iter().copied());
        let mut script = String::new();
        for (variable, value) in command.get_envs() {
            let variable = variable.to_str().unwrap();
            script += &match value {
                Some(value) => format!("export {variable}={}\n", quoted(value.to_str().unwrap())),
                None => format!("unset {variable}\n"),
            };
        }
        let program = command.get_program().to_str().unwrap();
        script += &format!("exec {} 2>> {name}.log\n", quoted(program));
        self.serve_with(name, &script);
    }

    // the same service with a script of the scenario, which a shell reads
    pub fn serve_with(&self, name: &str, script: &str) {
        let unit = self.unit(name);
        fs::create_dir_all(self.path("services")).unwrap();
        let root = quoted(self.root.to_str().unwrap());
        let script = format!("cd {root}\n{script}");
        self.write(&format!("services/{unit}"), &script);
        self.write_unit(name);
    }

    // the unit alone, which is all that the factory itself looks at, and which starts nothing
    pub fn write_unit(&self, name: &str) {
        let units = "home/.config/systemd/user";
        fs::create_dir_all(self.path(units)).unwrap();
        self.write(&format!("{units}/{}", self.unit(name)), "");
    }

    pub fn unit(&self, name: &str) -> String {
        let program = name.strip_prefix("factory").unwrap();
        format!("{}{program}.service", self.directory())
    }

    // the process of the service, if it runs
    pub fn served(&self, name: &str) -> Option<libc::pid_t> {
        self.service_process(&format!("{}.pid", self.unit(name)))
    }

    // Every service runs in the root, so a process with the same id that stands elsewhere is another one.
    fn service_process(&self, file: &str) -> Option<libc::pid_t> {
        let pid = fs::read_to_string(self.path(&format!("services/{file}"))).ok()?;
        let runs = fs::read_link(format!("/proc/{}/cwd", pid.trim())).ok()? == self.root;
        runs.then(|| pid.trim().parse().unwrap())
    }

    // waits until the service has ended by itself, or by a signal of the scenario
    pub fn service_ended(&self, name: &str) {
        for _ in 0..500 {
            if self.served(name).is_none() {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("the service of {name} runs on");
    }

    // ends the service as a crash would, after which the stand-in starts it at the next call alone
    pub fn kill_service(&self, name: &str) {
        let pid = self.served(name).unwrap();
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
        self.service_ended(name);
    }

    // how often the stand-in for `systemctl` has started the program
    pub fn starts(&self, name: &str) -> usize {
        let started = fs::read_to_string(self.path("services.log")).unwrap_or_default();
        started
            .lines()
            .filter(|unit| *unit == self.unit(name))
            .count()
    }

    // Ends what the stand-in for `systemctl` started, by the process ids it wrote down, and lets it start nothing more:
    // an engine that is ended here may just have called it.
    fn end_services(&self) {
        let lock = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path("systemctl.lock"));
        let lock = lock.unwrap();
        lock.lock().unwrap();
        for entry in fs::read_dir(self.path("services")).unwrap() {
            let file = entry.unwrap().file_name().into_string().unwrap();
            if !file.ends_with(".pid") {
                continue;
            }
            for _ in 0..500 {
                let Some(pid) = self.service_process(&file) else {
                    break;
                };
                unsafe { libc::kill(pid, libc::SIGKILL) };
                thread::sleep(Duration::from_millis(10));
            }
        }
        fs::remove_dir_all(self.path("services")).unwrap();
    }

    fn launch(
        &self,
        front: &[&str],
        name: &str,
        variables: &[(String, String)],
        channel: &str,
    ) -> Child {
        let log = self.root.join(format!("{name}.log"));
        let program = program(name);
        let mut words = front.iter().map(Path::new).chain([program.as_path()]);
        let mut command = Command::new(words.next().unwrap());
        self.on_machine(&mut command);
        command
            .args(words)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&log)
                    .unwrap(),
            )
            .envs(variables.iter().map(|(variable, value)| (variable, value)));
        let channel = self.root.join(channel);
        let before = socket_at(&channel);
        let child = command.spawn().unwrap();
        wait_for(&channel, before, &log);
        child
    }

    // what the engine and the executor of a scenario find on their machine
    pub fn on_machine(&self, command: &mut Command) {
        // the Git identity of the machine, which the commits of a session carry
        let identity = self.root.join("gitconfig");
        fs::write(
            &identity,
            "[user]\n\tname = owner\n\temail = owner@localhost\n",
        )
        .unwrap();
        self.apart(command);
        command
            .env("GIT_CONFIG_GLOBAL", identity)
            .env(
                "FACTORY_STAND_IN_HARNESS",
                concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stand-in-harness"),
            )
            .env("FACTORY_STAND_IN_SCENES", self.root.join("scenes"));
    }

    pub fn git(&self, directory: &str, arguments: &[&str]) -> String {
        let output = host_git(&self.root.join(directory))
            // Git reads these two files of the person who runs the tests whatever the variables below say. An
            // XDG_CONFIG_HOME of the scenario would keep them out too, and with them the login of `gh`, which Git asks
            // for it in a scenario of the hosting.
            .args(["-c", "core.excludesFile=/dev/null"])
            .args(["-c", "core.attributesFile=/dev/null"])
            .args(arguments)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "owner")
            .env("GIT_AUTHOR_EMAIL", "owner@localhost")
            .env("GIT_COMMITTER_NAME", "owner")
            .env("GIT_COMMITTER_EMAIL", "owner@localhost")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    pub fn write(&self, name: &str, content: &str) {
        fs::write(self.root.join(name), content).unwrap();
    }

    // adds a skill of one line to the owner's library for each name
    pub fn add_skills(&self, skills: &[&str]) {
        for skill in skills {
            let directory = format!("skills/{skill}");
            fs::create_dir_all(self.path(&directory)).unwrap();
            self.write(&format!("{directory}/SKILL.md"), &format!("# {skill}\n"));
            self.ok(&["skill", "add", &directory]);
        }
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    pub fn note(&self, text: &str) {
        self.append(&format!("# {text}\n\n"));
    }

    pub fn attach(&self, title: &str, text: &str) {
        self.append(&format!("# {title}\n\n{text}\n"));
    }

    // the directory of the instance under `run`, `state` and `data`
    pub fn directory(&self) -> String {
        match &self.instance {
            Some(instance) => format!("factory-{instance}"),
            None => "factory".into(),
        }
    }

    // Whatever a scenario starts as a process has a home and the directories of an installation in the root, no bus of
    // the person who runs the tests, and the stand-in for `systemctl` first on its PATH, so it reaches nothing that
    // person has installed. A scenario with a PATH of its own begins it with `bin` too.
    pub fn apart(&self, command: &mut Command) {
        for (variable, directory) in [
            ("HOME", "home"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_CONFIG_HOME", "config"),
        ] {
            command.env(variable, self.root.join(directory));
        }
        command.env("XDG_RUNTIME_DIR", &self.runtime);
        let machine = std::env::var("PATH").unwrap();
        command
            .current_dir(&self.root)
            .env("PATH", format!("{}:{machine}", self.path("bin").display()))
            // no login of `gh` unless a scenario names the machine's own: no scenario reaches the hosting by chance
            .env("GH_CONFIG_DIR", self.path("gh"))
            // else it sends its telemetry, and writes into the state directory after the scenario has removed it
            .env("GH_TELEMETRY", "0")
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .env_remove("DBUS_SESSION_BUS_ADDRESS");
        match &self.instance {
            Some(instance) => command.env("FACTORY_INSTANCE", instance),
            None => command.env_remove("FACTORY_INSTANCE"),
        };
    }

    pub fn command(&self, arguments: &[&str]) -> Command {
        // a command that still waits after this time fails its scenario and does not hold the run for good; a gated
        // scenario waits for minutes on the hosting, and on a harness whose usage limit is spent it would for hours
        let seconds = if self.processes.is_empty() {
            "60"
        } else {
            "1800"
        };
        let mut command = Command::new("timeout");
        self.apart(&mut command);
        command.arg(seconds).arg(&self.cli).args(arguments);
        command
    }

    // a program of the factory that is to end by itself: one that runs on is ended after 10 s, with the status 124
    pub fn program(&self, name: &str) -> Command {
        let mut command = Command::new("timeout");
        self.apart(&mut command);
        command.arg("10").arg(program(name));
        command
    }

    pub fn run(&self, arguments: &[&str]) -> Run {
        let output = self.command(arguments).output().unwrap();
        let run = Run {
            status: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        self.record(&shown(arguments), &run);
        run
    }

    // the recorded events, each on a line, without the receipts that every command leaves
    pub fn changes(&self) -> String {
        let log = read(&self.path("data/factory/workspace/events.jsonl"));
        let records = log
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap());
        let events = records.flat_map(|record| record["events"].as_array().unwrap().clone());
        let changes = events.filter(|event| event["event"] != "command-received");
        changes.map(|event| format!("{event}\n")).collect()
    }

    // the answer of the engine to a request that no command of the CLI sends
    pub fn exchange(&self, request: Request) -> Response {
        self.send(SentRequest::new(request).unwrap())
    }

    // the same with the identity and the time that the test gave it
    pub fn send(&self, sent: SentRequest) -> Response {
        let own = CLIENT.hello("factory", env!("CARGO_PKG_VERSION"));
        let channel = self.path("run/factory/engine.sock");
        let opened = contracts::connect(&channel, "engine", &CLIENT, &own);
        let (mut reader, mut writer) = opened.unwrap();
        contracts::send_message(&mut writer, sent).unwrap();
        contracts::receive_message(&CLIENT, &mut reader).unwrap()
    }

    // a command that goes on in the background while the test runs others
    pub fn begin(&self, arguments: &[&str]) -> Waiting {
        let mut child = self
            .command(arguments)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        Waiting {
            shown: shown(arguments),
            stdout: BufReader::new(child.stdout.take().unwrap()),
            child,
            printed: String::new(),
        }
    }

    fn record(&self, shown: &str, run: &Run) {
        let mut entry = format!("$ factory {shown}\n{}{}", run.stdout, run.stderr);
        if run.status != 0 {
            entry.push_str(&format!("[exit status {}]\n", run.status));
        }
        self.append(&format!("{entry}\n"));
    }

    pub fn ok(&self, arguments: &[&str]) -> String {
        self.exits(0, arguments)
    }

    pub fn exits(&self, status: i32, arguments: &[&str]) -> String {
        let run = self.run(arguments);
        assert_eq!(
            run.status, status,
            "factory {arguments:?}: {}{}",
            run.stdout, run.stderr
        );
        run.stdout
    }

    fn append(&self, text: &str) {
        if let Some(path) = &self.transcript {
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .unwrap();
            file.write_all(text.as_bytes()).unwrap();
        }
    }
}

// Git of the test itself, which works in the repository at `directory` and never in one that the environment of
// the test names: Git sets these for a hook and for `rebase --exec`, and the Git of both programs leaves the same out
pub fn host_git(directory: &Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(directory);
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
}

fn fresh_root(name: &str) -> PathBuf {
    // all scenarios run in one process, so a second of the same name would remove the root of the first as it runs
    static NAMES: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    let first = NAMES.lock().unwrap().insert(name.into());
    assert!(first, "two scenarios are named {name}");
    let root = std::env::temp_dir().join(format!("factory-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("bin")).unwrap();
    let systemctl = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stand-in-systemctl");
    symlink(systemctl, root.join("bin/systemctl")).unwrap();
    root
}

fn transcript(name: &str) -> Option<PathBuf> {
    std::env::var_os("FACTORY_TRANSCRIPT").map(|directory| {
        let path = PathBuf::from(directory).join(format!("{name}.txt"));
        let _ = fs::remove_file(&path);
        path
    })
}

fn shown(arguments: &[&str]) -> String {
    let shown: Vec<String> = arguments.iter().map(|argument| quoted(argument)).collect();
    shown.join(" ")
}

fn quoted(argument: &str) -> String {
    if argument.is_empty()
        || argument.contains(|c: char| c.is_whitespace() || "'\"$&|;<>()".contains(c))
    {
        format!("'{}'", argument.replace('\'', "'\\''"))
    } else {
        argument.to_string()
    }
}

pub fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

// Whether a command that moves a work printed its identity in its second line: gives it with the output without that line.
pub fn identified(stdout: &str) -> (String, String) {
    let told = stdout.split_once('\n').and_then(|(sentence, rest)| {
        let (identity, rest) = rest.strip_prefix("command ")?.split_once('\n')?;
        let digits = |digit: char| matches!(digit, '0'..='9' | 'a'..='f');
        let whole = identity.len() == 32 && identity.chars().all(digits);
        whole.then(|| (identity.to_string(), format!("{sentence}\n{rest}")))
    });
    told.unwrap_or_else(|| panic!("no identity in the second line: {stdout}"))
}
