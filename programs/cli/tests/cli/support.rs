use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::thread;
use std::time::Duration;

use domain::{Asked, StepKind, Usage, Verdict};
use workflow::{
    Budget, FileEntry, Machine, RunningTotal, StepEnd, StepOutcome, StepRepository, StepRequest,
    Stopper,
};

#[derive(Clone, Default)]
pub struct StandIn {
    script: Arc<Mutex<VecDeque<(String, StepEnd)>>>,
    seen: Arc<Mutex<Vec<StepRequest>>>,
    // each work the engine had cleaned up, with the `cancelled` of the order
    cleaned: Arc<Mutex<Vec<(String, bool)>>>,
    left: Arc<Mutex<Vec<String>>>,
    stopped: Arc<Mutex<Vec<String>>>,
    held: Arc<AtomicBool>,
    running_total: Arc<Mutex<Option<u64>>>,
    budget: Arc<Mutex<Option<u64>>>,
}

impl StandIn {
    pub fn then(&self, step: &str, outcome: StepOutcome) -> &StandIn {
        self.then_end(step, StepEnd::Handed(outcome))
    }

    pub fn then_end(&self, step: &str, end: StepEnd) -> &StandIn {
        self.script
            .lock()
            .unwrap()
            .push_back((step.to_string(), end));
        self
    }

    // a step that starts while the stand-in is held runs until it is released
    pub fn hold(&self) {
        self.held.store(true, Ordering::SeqCst);
    }

    // the running total the held session reports
    pub fn progress(&self, tokens: u64) {
        *self.running_total.lock().unwrap() = Some(tokens);
    }

    // the reset of a spent request budget the held step waits out
    pub fn spend_budget(&self, resets_at: u64) {
        *self.budget.lock().unwrap() = Some(resets_at);
    }

    pub fn release(&self) {
        self.held.store(false, Ordering::SeqCst);
    }

    // what the cleanup of every work leaves
    pub fn leave(&self, sentence: &str) {
        self.left.lock().unwrap().push(sentence.to_string());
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
        self.seen.lock().unwrap().clone()
    }

    pub fn last_seen(&self, step: &str) -> StepRequest {
        self.seen()
            .into_iter()
            .rev()
            .find(|request| request.step == step)
            .unwrap()
    }

    pub fn script_is_spent(&self) -> bool {
        self.script.lock().unwrap().is_empty()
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
}

impl Machine for StandIn {
    fn run_step(
        &mut self,
        request: StepRequest,
        started: &mut dyn FnMut(&[domain::RecordedCommit]) -> Result<(), String>,
    ) -> Result<StepEnd, String> {
        if matches!(request.kind, StepKind::Session { .. }) {
            started(&[])?;
        }
        self.seen.lock().unwrap().push(request.clone());
        while self.held.load(Ordering::SeqCst) && !self.stopped(&request.work) {
            thread::sleep(Duration::from_millis(10));
        }
        if self.stopped(&request.work) {
            return Ok(StepEnd::Unfinished {
                reason: "the session was stopped".into(),
                known: true,
                usage: None,
                stop: None,
            });
        }
        match self.script.lock().unwrap().pop_front() {
            Some((step, end)) if step == request.step => Ok(end),
            Some((step, _)) => Err(format!(
                "the stand-in expected {step}, the engine ran {}",
                request.step
            )),
            None => Err(format!("the stand-in has no result for {}", request.step)),
        }
    }

    fn end_work(&mut self, work: &str, _: &[StepRepository], cancelled: bool) -> Vec<String> {
        let ordered = (work.to_string(), cancelled);
        self.cleaned.lock().unwrap().push(ordered);
        self.left.lock().unwrap().clone()
    }

    fn running_total(&self) -> RunningTotal {
        let total = Arc::clone(&self.running_total);
        Arc::new(move |_| *total.lock().unwrap())
    }

    fn budget(&self) -> Budget {
        let budget = Arc::clone(&self.budget);
        Arc::new(move |_| *budget.lock().unwrap())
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
        verdict: Verdict::Passed,
        files,
        removed: Vec::new(),
        commits: Vec::new(),
        conflicts: Vec::new(),
        usage: None,
    }
}

pub fn not_passed(report: &str, files: Vec<FileEntry>) -> StepOutcome {
    StepOutcome {
        verdict: Verdict::NotPassed {
            report: Some(report.into()),
        },
        files,
        removed: Vec::new(),
        commits: Vec::new(),
        conflicts: Vec::new(),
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
        usage: None,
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
    // the instance the programs and the CLI run as, `None` for the default one
    pub instance: Option<String>,
}

// a program the test runs, with what it takes to start it again
struct Process {
    name: String,
    variables: Vec<(String, PathBuf)>,
    channel: String,
    child: Child,
}

impl Drop for Factory {
    fn drop(&mut self) {
        for process in &mut self.processes {
            let _ = process.child.kill();
            let _ = process.child.wait();
        }
        // a failed scenario keeps its root with the logs of its programs
        // shortcut: the engine of `start` runs on in the test process, and what it writes while its root is
        // removed stays; stop it first once an engine can be stopped
        if !thread::panicking() {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

fn program(name: &str) -> PathBuf {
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

fn wait_for(channel: &Path, log: &Path) {
    for _ in 0..500 {
        if channel.exists() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("no process listens at {}: {}", channel.display(), read(log));
}

impl Factory {
    pub fn start(name: &str) -> Factory {
        let root = fresh_root(name);
        let stand_in = StandIn::default();
        let options = factory_engine::Options {
            workspace: root.join("data/factory/workspace"),
            channel: root.join("run/factory/engine.sock"),
        };
        factory_engine::start(options, stand_in.clone()).unwrap();
        Factory {
            root,
            stand_in,
            transcript: transcript(name),
            processes: Vec::new(),
            instance: None,
        }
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
        if !Path::new("/usr/bin/bwrap").is_file() {
            eprintln!("skipped: sessions run only under bubblewrap, and /usr/bin/bwrap is missing");
            return None;
        }
        let root = fresh_root(name);
        fs::create_dir_all(root.join("scenes")).unwrap();
        let mut factory = Factory {
            root,
            stand_in: StandIn::default(),
            transcript: transcript(name),
            processes: Vec::new(),
            instance: instance.map(str::to_string),
        };
        let directory = factory.directory();
        factory.note("The test starts factory-executor with the stand-in harness, then factory-engine, as processes.");
        factory.spawn(
            "factory-executor",
            &[
                ("XDG_STATE_HOME", "state"),
                ("XDG_DATA_HOME", "data"),
                ("STAND_IN_SCENES", "scenes"),
            ],
            executor,
            &format!("run/{directory}/executor.sock"),
        );
        factory.spawn(
            "factory-engine",
            &[("XDG_DATA_HOME", "data")],
            engine,
            &format!("run/{directory}/engine.sock"),
        );
        Some(factory)
    }

    fn spawn(
        &mut self,
        name: &str,
        directories: &[(&str, &str)],
        settings: &[(&str, String)],
        channel: &str,
    ) {
        let variables: Vec<(String, PathBuf)> = directories
            .iter()
            .map(|(variable, directory)| (variable.to_string(), self.root.join(directory)))
            .chain(
                settings
                    .iter()
                    .map(|(variable, value)| (variable.to_string(), PathBuf::from(value))),
            )
            .collect();
        let child = self.launch(name, &variables, channel);
        self.processes.push(Process {
            name: name.into(),
            variables,
            channel: channel.into(),
            child,
        });
    }

    // kills the program at once, as a crash would
    pub fn kill(&mut self, name: &str) {
        let process = self.process(name);
        process.child.kill().unwrap();
        process.child.wait().unwrap();
    }

    pub fn start_again(&mut self, name: &str) {
        let process = self.process(name);
        let (variables, channel) = (process.variables.clone(), process.channel.clone());
        let _ = fs::remove_file(self.root.join(&channel));
        let child = self.launch(name, &variables, &channel);
        self.process(name).child = child;
    }

    // a setting of the program from its next start on; with none it starts as in every scenario
    pub fn set(&mut self, name: &str, variable: &str, value: Option<&str>) {
        let variables = &mut self.process(name).variables;
        variables.retain(|(known, _)| known != variable);
        variables.extend(value.map(|value| (variable.to_string(), PathBuf::from(value))));
    }

    fn process(&mut self, name: &str) -> &mut Process {
        self.processes
            .iter_mut()
            .find(|process| process.name == name)
            .unwrap()
    }

    fn launch(&self, name: &str, variables: &[(String, PathBuf)], channel: &str) -> Child {
        let log = self.root.join(format!("{name}.log"));
        // the Git identity of the machine, which the commits of a session carry
        let identity = self.root.join("gitconfig");
        fs::write(
            &identity,
            "[user]\n\tname = owner\n\temail = owner@localhost\n",
        )
        .unwrap();
        let mut command = Command::new(program(name));
        command
            .current_dir(&self.root)
            .env("GIT_CONFIG_GLOBAL", identity)
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env(
                "FACTORY_STAND_IN_HARNESS",
                concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stand-in-harness"),
            )
            // no login of `gh` unless a scenario names the machine's own: no scenario reaches the hosting by chance
            .env("GH_CONFIG_DIR", self.root.join("gh"))
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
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
        self.as_instance(&mut command);
        let child = command.spawn().unwrap();
        wait_for(&self.root.join(channel), &log);
        child
    }

    pub fn git(&self, directory: &str, arguments: &[&str]) -> String {
        let output = host_git(&self.root.join(directory))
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

    fn as_instance(&self, command: &mut Command) {
        match &self.instance {
            Some(instance) => command.env("FACTORY_INSTANCE", instance),
            None => command.env_remove("FACTORY_INSTANCE"),
        };
    }

    pub fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_factory"));
        command
            .args(arguments)
            .current_dir(&self.root)
            .env("XDG_RUNTIME_DIR", self.root.join("run"));
        self.as_instance(&mut command);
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
    let root = std::env::temp_dir().join(format!("factory-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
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
