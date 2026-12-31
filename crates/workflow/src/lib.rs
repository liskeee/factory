mod operations;

pub use operations::{
    Budget, Checks, HostedRepository, Hosting, HostingError, Operations, PULL_REQUESTS_FILE,
    Published, PublishedPullRequest, Publisher, PullRequest, PullState, RedCheck, Remembered,
    Review, ReviewComment, Waiting,
};

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sessions::AcpConfiguration;

use domain::{
    CHILDREN_FILE, CLASSES, Cause, ChildWorks, ClassEntry, Cleanup, Command, CommandFailure,
    CommandProblem, Conflict, DefinedFlow, Entry, Event, FACTORY_PART, Flow, OUTCOME_UNKNOWN,
    Operation, Project, ProjectData, ProjectRepository, REQUEST_FILE, Receipt, RecordedCommit,
    RecordedPullRequest, RecordedReview, STEPS_PART, StartReason, State, Status, Step, StepKind,
    StepRun, StopReason, Usage, Verdict, Work, WorkRepository,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    pub path: String,
    pub content: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepRepository {
    pub name: String,
    pub writable: bool,
    pub address: String,
    pub base: String,
    // the start commit, once the first session of the work started
    pub start: Option<String>,
    pub commit: Option<String>,
    // every commit that a step of the work recorded for it, without the start commit
    pub recorded: Vec<String>,
    // whether a push of the work is known to have passed there
    pub pushed: bool,
    // the number of the pull request of the work, once an operation recorded it
    pub pull_request: Option<u64>,
    // the owner answered the stop at a closed pull request, so the operation opens this one again if it is closed
    pub reopen: bool,
    // the numbers of the reviews on the hosting that were handed back to the work before
    pub reviews: Vec<u64>,
    // its pull request was merged, so nothing more of the work goes into it
    pub closed: Option<Closed>,
}

// The merge that closed a repository for a work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Closed {
    // the address of the pull request
    pub url: String,
    // the head of the base branch after the merge, once a session was prepared with it
    pub head: Option<String>,
    // the work stands at its Merge step by the `retry` of an incomplete merge, to which this one may belong
    pub remerges: bool,
}

impl StepRepository {
    pub fn of(work: &Work, repository: &WorkRepository) -> StepRepository {
        let start = work.starts.get(&repository.name);
        let moves = work.moves();
        // Red checks beside a review may stop the visit, and the owner who answers that stop answers no review: it went
        // back only where a session ran next, which finds the remarks in the folder, and not where he passed the step.
        let went_back = |index: usize, run: &StepRun| {
            let next = moves[index + 1..].iter().find_map(|entry| match entry {
                Entry::Command {
                    command: Command::Pass,
                    step,
                    ..
                } if *step == run.step => Some(false),
                Entry::Step(next) => Some(next.session.is_some()),
                _ => None,
            });
            (!run.uses_round() && !run.spared) || next == Some(true)
        };
        StepRepository {
            name: repository.name.clone(),
            writable: repository.writable,
            address: repository.address.clone(),
            base: repository.base.clone(),
            start: start.cloned(),
            commit: work.commits.get(&repository.name).cloned(),
            recorded: work
                .recorded_commits()
                .filter(|known| known.repository == repository.name && Some(&known.commit) != start)
                .map(|known| known.commit.clone())
                .collect(),
            pushed: work.pushed.contains(&repository.name),
            pull_request: work
                .pull_requests
                .get(&repository.name)
                .map(|pull| pull.number),
            reopen: reopens(work, &repository.name),
            reviews: moves
                .iter()
                .enumerate()
                .filter_map(|(index, entry)| match entry {
                    Entry::Step(run) if went_back(index, run) => Some(&run.reviews),
                    _ => None,
                })
                .flatten()
                .filter(|review| review.repository == repository.name)
                .map(|review| review.review)
                .collect(),
            closed: work.closed.get(&repository.name).map(|head| Closed {
                url: work
                    .pull_requests
                    .get(&repository.name)
                    .map(|pull| pull.url.clone())
                    .unwrap_or_default(),
                head: head.clone(),
                remerges: remerges(work),
            }),
        }
    }

    // whether a session of the work may write to it
    pub fn is_open(&self) -> bool {
        self.writable && self.closed.is_none()
    }

    // where a session that only reads it finds it: at its start commit, and once it is closed at the head after the merge
    pub fn read_at(&self) -> Option<&String> {
        match &self.closed {
            Some(closed) => closed.head.as_ref(),
            None => self.start.as_ref(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    First,
    Fresh { interrupted: String },
}

// Recorded commits of the work `from` that the executor is to bring to the work `work`, which was filed at `filed_at`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bringing {
    pub work: String,
    pub filed_at: u64,
    pub from: String,
    pub from_filed_at: u64,
    // each with the commit that it has to contain, where one is asked for
    pub commits: Vec<(RecordedCommit, Option<String>)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepRequest {
    pub work: String,
    // it tells the work from one that another store gave the same number
    pub filed_at: u64,
    pub project: String,
    pub harness: String,
    // the text of the configuration of a harness the owner added
    pub configuration: Option<String>,
    // what the class of a session step means on the harness; none: the default of the harness
    pub model: Option<String>,
    pub effort: Option<String>,
    pub step: String,
    pub kind: StepKind,
    pub visit: u32,
    pub start: Start,
    pub start_reason: StartReason,
    // the time of each start of a session of the work, in order; in the request that `started` gives back the last one
    // is that of this start
    pub sessions: Vec<u64>,
    // of a collected child work: the commits on which it goes on and which the files of its parent may be the only ones
    // to hold
    pub from_parent: Option<Bringing>,
    // how long the work has waited at the step since the event in the store that set it there
    pub waited: Duration,
    pub reason: Option<String>,
    pub answered: Vec<String>,
    pub repositories: Vec<StepRepository>,
    // the toolchains the work recorded, and the tools of the host its project names now
    pub toolchains: Vec<String>,
    pub host_tools: Vec<String>,
    pub folder: Vec<FileEntry>,
    pub standing_answers: String,
    pub instructions: Vec<FileEntry>,
    pub earlier: Vec<FileEntry>,
    // the folder of the parent of a child work, and those of the child works of a parent, each under `<work>/`; none for
    // an operation
    pub parent: Vec<FileEntry>,
    pub children: Vec<FileEntry>,
    // the files of the skills the step delivers, each under `<skill>/`
    pub skills: Vec<FileEntry>,
    // whether the hosting is asked before the session which open pull requests of the work were merged
    pub asks_merges: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepOutcome {
    pub verdict: Verdict,
    pub files: Vec<FileEntry>,
    // files of steps the session deleted: the files of steps it hands back are their whole new state
    pub removed: Vec<String>,
    pub commits: Vec<RecordedCommit>,
    // the conflicts that an operation which did not pass hands back, also beside red checks
    pub conflicts: Vec<Conflict>,
    // the requests for changes that an operation which did not pass hands back, also beside red checks
    pub reviews: Vec<RecordedReview>,
    // those the operation found open or merged, with the checks that Wait for checks read; none of a session
    pub pull_requests: Vec<RecordedPullRequest>,
    // what the report of a session carried; none for an operation
    pub usage: Option<Usage>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepEnd {
    Handed(StepOutcome),
    Unfinished {
        reason: String,
        known: bool,
        usage: Option<Usage>,
        // a session the step cannot start again stops the work with this in place of `unfinished` and `unknown-end`
        stop: Option<StopReason>,
        // why the harness ended the session, where the work waits for the harness and uses no fresh start
        cause: Option<Cause>,
    },
    // an operation met a cause outside the change, or the machine before a session
    Stopped {
        reason: StopReason,
        // those the operation had found open or merged before
        pull_requests: Vec<RecordedPullRequest>,
        // the repositories in which a push of the visit passed
        pushed: Vec<String>,
    },
    // the aim of an operation does not hold yet, no request is left for it, or the hosting failed for a while at an
    // operation or before a session: the engine comes back to the step after this long
    NotYet {
        after: Duration,
    },
}

// What a machine learned while it prepared a session, which the record of its start holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Learned {
    // the start commits, where the request had none
    pub starts: Vec<RecordedCommit>,
    // the pull requests that the hosting showed merged
    pub merged: Vec<RecordedPullRequest>,
    // the head of the base branch of each repository closed for the work, where the request had none
    pub heads: Vec<RecordedCommit>,
}

// The steps and the cleanups of several works run on the one machine at once, each on a thread of its own.
pub trait Machine: Send + Sync {
    // a session step calls `started` with what it learned, as the start commits if the request had none,
    // before it sends the order, and sends nothing if it fails; the session gets the request that
    // `started` gives back, which holds what the owner added while the step was prepared; an error
    // before `started` leaves the work to its next try, and one after it ends the session; an end
    // for the cause `login` before `started` holds the harness and records no session
    fn run_step(
        &self,
        request: StepRequest,
        started: &mut dyn FnMut(&Learned) -> Result<StepRequest, String>,
    ) -> Result<StepEnd, String>;

    // the built-in cleanup of a work that ended, either way; gives what stayed and why; that of a work which had ended
    // `before_restore` asks the hosting for nothing
    fn end_work(
        &self,
        _work: &str,
        _filed_at: u64,
        _repositories: &[StepRepository],
        _cancelled: bool,
        _before_restore: bool,
    ) -> Cleanup {
        Cleanup::default()
    }

    // Brings the commits, and gives whether each contains the one that it has to. It may be asked again. An error leaves
    // them for the next try.
    fn bring_commits(&self, _bringing: &Bringing) -> Result<bool, String> {
        Ok(true)
    }

    // the part of a cleanup that the executor did not do, once more, or why it did not again
    fn remove_files(&self, _work: &str, _filed_at: u64) -> Result<(), String> {
        Ok(())
    }

    // The engine sets this as it is asked to stop. From then on the machine starts no program and waits for none.
    fn stopping(&self) -> Arc<AtomicBool> {
        Arc::default()
    }

    // stops the running session of a work the owner ended, from another thread; that step then returns once the session
    // has ended, and only what the session used is taken of its end
    fn stopper(&self) -> Stopper {
        Arc::new(|_| {})
    }

    fn running_total(&self) -> RunningTotal {
        Arc::new(|_| None)
    }

    fn budget(&self) -> Arc<Budget> {
        Arc::default()
    }

    // how long to wait between two tries of a request to the hosting that failed for a while
    fn interval(&self) -> Duration {
        Duration::from_secs(30)
    }

    fn unfinished_files(&self) -> UnfinishedFiles {
        Arc::new(|_, _, _, _| Err("this machine keeps no files of an unfinished step".into()))
    }

    // what the machine holds of each work, also of one that the store does not know
    fn held_works(&self) -> Result<Vec<HeldWork>, String> {
        Ok(Vec::new())
    }

    // The branches of works in the repository at this address on the hosting, and the pull requests that were opened from
    // such a branch at this time, written as `2026-12-01T10:15:00Z`, or later.
    fn published(&self, _address: &str, _since: &str) -> Result<Published, HostingError> {
        Ok(Published::default())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldWork {
    pub work: String,
    // the time of the filing whose files these are and that of the last start of a session there, where they are told
    pub filed_at: Option<u64>,
    pub started: Option<u64>,
}

pub type Stopper = Arc<dyn Fn(&str) + Send + Sync>;
// the last running total of tokens of the running session of a work, as the machine last heard it
pub type RunningTotal = Arc<dyn Fn(&str) -> Option<u64> + Send + Sync>;

// the files of steps an unfinished step of a work, filed at this time, left on the machine, where the last session there
// is one of these starts, and the content of the one named, if it is there; the outer error is a machine that cannot be
// reached
pub type UnfinishedFiles = Arc<
    dyn Fn(
            &str,
            u64,
            &[u64],
            Option<&str>,
        ) -> Result<Result<(Vec<String>, Option<Vec<u8>>), String>, String>
        + Send
        + Sync,
>;

pub trait Store {
    // each event with the number and the time of its record
    fn records(&self) -> Result<Vec<(u64, u64, Event)>, String>;
    fn read(&self, path: &str) -> Result<Option<Vec<u8>>, String>;
    fn read_at(&self, record: u64, path: &str) -> Result<Option<Vec<u8>>, String>;
    fn list(&self, directory: &str) -> Result<Vec<String>, String>;
    fn record(
        &self,
        files: &[(String, Vec<u8>)],
        removed: &[String],
        events: &[Event],
        message: &str,
    ) -> Result<(), String>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub code: &'static str,
    pub field: Option<&'static str>,
    // what it repeats of a request stands in backticks or quotation marks: a receipt leaves out what these hold
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    Problems(Vec<Problem>),
    Store(String),
}

impl Refusal {
    fn one(code: &'static str, field: &'static str, description: String) -> Refusal {
        Refusal::Problems(vec![Problem {
            code,
            field: Some(field),
            description,
        }])
    }
}

impl From<Problem> for Refusal {
    fn from(problem: Problem) -> Refusal {
        Refusal::Problems(vec![problem])
    }
}

impl From<String> for Refusal {
    fn from(error: String) -> Refusal {
        Refusal::Store(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    Project,
    All,
}

// A filing names no flow and no harness where the project's defaults are to apply.
pub struct Filing {
    pub project: String,
    pub flow: Option<String>,
    pub harness: Option<String>,
    pub earlier: Option<String>,
    pub repositories: Vec<ChosenRepository>,
    pub request: String,
    // each under its name, as the owner attached it
    pub attachments: Vec<FileEntry>,
}

// A repository a filing names, with the base branch that replaces the project's default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChosenRepository {
    pub name: String,
    pub writable: bool,
    pub base: Option<String>,
}

// One command that states a part of the data of a project; the engine records the data whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectChange {
    Repository(ProjectRepository),
    // the names of all its repositories
    Order(Vec<String>),
    Forbidden(Vec<String>),
    Toolchains(Vec<String>),
    HostTools(Vec<String>),
    // both at once: with no checking harness here the project names none
    Harness {
        harness: String,
        checking: Option<String>,
    },
    DefaultFlow(Option<String>),
}

// The branch of a work in every repository it writes to, apart for each instance of the factory.
pub fn work_branch(instance: &str, work: &str) -> String {
    format!("factory/{instance}/{work}")
}

pub fn work_path(work: &str, path: &str) -> String {
    format!("works/{work}/{path}")
}

pub fn instructions_path(project: &str, repository: &str) -> String {
    format!("projects/{project}/instructions/{repository}.md")
}

// The place of a skill in the store: in the owner's library, or with a project in the project's.
pub fn skill_path(project: Option<&str>, skill: &str) -> String {
    match project {
        Some(project) => format!("projects/{project}/skills/{skill}"),
        None => format!("skills/{skill}"),
    }
}

// the largest file of a skill, which an order carries whole
pub const SKILL_FILE_LIMIT: usize = 20_000_000;

// the largest attachment of the owner, like a file of steps
const ATTACHMENT_LIMIT: usize = 20_000_000;

pub struct Factory<S> {
    store: S,
    // the receipt of the command that is carried out now: the record of its change takes it along
    pub receipt: RefCell<Option<Receipt>>,
}

impl<S: Store> Factory<S> {
    pub fn new(store: S) -> Factory<S> {
        Factory {
            store,
            receipt: RefCell::default(),
        }
    }

    // shortcut: every request reads the whole log and folds it, to which each command adds a receipt of 300 bytes; at
    // 10 MB, about 30 000 commands, this takes 40 ms, so keep the folded state in memory once a log grows to that
    pub fn state(&self) -> Result<State, Refusal> {
        let records = self.store.records()?;
        Ok(State::fold(
            records
                .iter()
                .map(|(record, at, event)| (*record, *at, event)),
        ))
    }

    pub fn add_project(&self, data: ProjectData) -> Result<(), Refusal> {
        if self.state()?.projects.contains_key(&data.project) {
            return Err(Refusal::one(
                "project-exists",
                "project",
                format!("project `{}` exists", data.project),
            ));
        }
        // The name is a directory of the store, which keeps nothing under a `.git`, in any case of its letters. It is
        // checked here alone, so that a project which has such a name already still takes every change.
        if !component(&data.project) || data.project.eq_ignore_ascii_case(".git") {
            let mut problems = vec![Problem {
                code: "project-invalid",
                field: Some("project"),
                description: format!(
                    "the project name `{}` is not one plain path component",
                    data.project.escape_debug()
                ),
            }];
            problems.extend(project_problems(&data));
            return Err(Refusal::Problems(problems));
        }
        let message = format!("add project {}", data.project);
        self.set_project(data, &message)
    }

    pub fn change_project(&self, project: &str, change: ProjectChange) -> Result<(), Refusal> {
        let state = self.state()?;
        let mut data = known_project(&state, project)?.data.clone();
        match change {
            ProjectChange::Repository(repository) => {
                match data
                    .repositories
                    .iter_mut()
                    .find(|kept| kept.name == repository.name)
                {
                    Some(kept) => *kept = repository,
                    None => data.repositories.push(repository),
                }
            }
            ProjectChange::Order(names) => {
                let problems = order_problems(&data, &names);
                if !problems.is_empty() {
                    return Err(Refusal::Problems(problems));
                }
                data.repositories
                    .sort_by_key(|kept| names.iter().position(|name| *name == kept.name));
            }
            ProjectChange::Forbidden(forbidden) => data.forbidden = forbidden,
            ProjectChange::Toolchains(toolchains) => data.toolchains = toolchains,
            ProjectChange::HostTools(tools) => data.host_tools = tools,
            ProjectChange::Harness { harness, checking } => {
                let checked_on = checking.iter().map(|name| ("checking_harness", name));
                let problems: Vec<Problem> = [("harness", &harness)]
                    .into_iter()
                    .chain(checked_on)
                    .filter_map(|(field, name)| known_harness(&state, field, name).err())
                    .collect();
                if !problems.is_empty() {
                    return Err(Refusal::Problems(problems));
                }
                data.harness = Some(harness);
                data.checking_harness = checking;
            }
            ProjectChange::DefaultFlow(flow) => data.default_flow = flow,
        }
        self.set_project(data, &format!("set project {project}"))
    }

    fn set_project(&self, data: ProjectData, message: &str) -> Result<(), Refusal> {
        let problems = project_problems(&data);
        if !problems.is_empty() {
            return Err(Refusal::Problems(problems));
        }
        self.record(&[], &[Event::ProjectSet(data)], message)
    }

    pub fn add_flow(&self, project: Option<&str>, text: &str) -> Result<String, Refusal> {
        let flow = Flow::parse(text)
            .map_err(|error| Refusal::one("flow-invalid", "flow", error.to_string()))?;
        if let Some(project) = project {
            let state = self.state()?;
            let problems = forbidden_operations(known_project(&state, project)?, &flow);
            if !problems.is_empty() {
                return Err(Refusal::Problems(problems));
            }
        }
        let event = Event::FlowAdded {
            project: project.map(str::to_string),
            text: text.to_string(),
        };
        self.record(&[], &[event], &format!("add flow {}", flow.name))?;
        Ok(flow.name)
    }

    // A configuration of the owner, kept as its text; one of the same name is replaced as a whole.
    pub fn add_harness(&self, text: &str) -> Result<String, Refusal> {
        let configuration = AcpConfiguration::read(text).map_err(|faults| {
            Refusal::Problems(
                faults
                    .into_iter()
                    .map(|fault| Problem {
                        code: "harness-invalid",
                        field: Some(fault.field),
                        description: fault.description,
                    })
                    .collect(),
            )
        })?;
        let name = configuration.name;
        if sessions::BUILT_IN.contains(&name.as_str()) {
            return Err(Refusal::one(
                "harness-exists",
                "name",
                format!("the name `{name}` belongs to a harness built into the factory"),
            ));
        }
        let event = Event::HarnessAdded {
            harness: name.clone(),
            text: text.to_string(),
        };
        self.record(&[], &[event], &format!("add harness {name}"))?;
        Ok(name)
    }

    // Ends the hold on the owner's word: a login that still does not work holds the harness again.
    pub fn resume_harness(&self, harness: &str) -> Result<(), Refusal> {
        let state = self.state()?;
        known_harness(&state, "harness", harness)?;
        if !state.held.contains_key(harness) {
            return Err(Refusal::one(
                "not-held",
                "harness",
                format!("the harness `{harness}` is not held"),
            ));
        }
        let event = Event::HarnessResumed {
            harness: harness.to_string(),
        };
        self.record(&[], &[event], &format!("resume harness {harness}"))
    }

    // Suspends factory work, or resumes it. What holds already is not recorded again.
    pub fn suspend(&self, suspended: bool) -> Result<(), Refusal> {
        if self.state()?.suspended == suspended {
            return Ok(());
        }
        let (event, message) = match suspended {
            true => (Event::FactorySuspended, "suspend factory work"),
            false => (Event::FactoryResumed, "resume factory work"),
        };
        self.record(&[], &[event], message)
    }

    // The session limit of a harness in place of that of its configuration; `None` returns it to that one.
    pub fn set_harness_limit(&self, harness: &str, limit: Option<u32>) -> Result<(), Refusal> {
        let state = self.state()?;
        known_harness(&state, "harness", harness)?;
        // what the owner set already is not recorded again
        if state.session_limits.get(harness) == limit.as_ref() {
            return Ok(());
        }
        let message = match limit {
            Some(limit) => format!("set the session limit of {harness} to {limit}"),
            None => format!("return the session limit of {harness} to its default"),
        };
        let event = Event::HarnessLimitSet {
            harness: harness.to_string(),
            limit,
        };
        self.record(&[], &[event], &message)
    }

    // What a class means on a harness in place of the entry of its configuration; `None` returns it to that one.
    pub fn set_harness_class(
        &self,
        harness: &str,
        class: &str,
        entry: Option<ClassEntry>,
    ) -> Result<(), Refusal> {
        let state = self.state()?;
        let known = known_harness(&state, "harness", harness);
        let mut problems = Vec::from_iter(known.as_ref().err().cloned());
        let mut problem = |code, field, description| {
            problems.push(Problem {
                code,
                field: Some(field),
                description,
            })
        };
        if !CLASSES.contains(&class) {
            problem(
                "unknown-class",
                "class",
                format!("no model class `{class}`"),
            );
        }
        let effort = entry.as_ref().and_then(|entry| entry.effort.as_ref());
        for (field, text) in [
            ("model", entry.as_ref().map(|entry| &entry.model)),
            ("effort", effort),
        ] {
            if text.is_some_and(|text| text.trim().is_empty()) {
                problem(
                    "empty-text",
                    field,
                    format!("the {field} of a class needs a text"),
                );
            }
        }
        // no effort is recorded that no session gets
        if effort.is_some() && known.is_ok_and(|known| !known.sets_effort) {
            problem(
                "effort-unsupported",
                "effort",
                format!("the harness `{harness}` takes no effort"),
            );
        }
        if !problems.is_empty() {
            return Err(Refusal::Problems(problems));
        }
        let of = (harness.to_string(), class.to_string());
        // what the owner set already is not recorded again
        if state.class_entries.get(&of) == entry.as_ref() {
            return Ok(());
        }
        let message = match entry {
            Some(_) => format!("set class {class} of {harness}"),
            None => format!("return class {class} of {harness} to its default"),
        };
        let event = Event::HarnessClassSet {
            harness: of.0,
            class: of.1,
            entry,
        };
        self.record(&[], &[event], &message)
    }

    pub fn set_default_flow(&self, flow: &str) -> Result<(), Refusal> {
        if !self.state()?.owner_flows.contains_key(flow) {
            return Err(Refusal::one(
                "unknown-flow",
                "flow",
                format!("no flow `{flow}` in the owner's library"),
            ));
        }
        let event = Event::DefaultFlowSet {
            flow: flow.to_string(),
        };
        self.record(&[], &[event], &format!("set the default flow to {flow}"))
    }

    // Adds a skill whole: files of an earlier skill of that name at that level leave the store.
    pub fn add_skill(
        &self,
        project: Option<&str>,
        skill: &str,
        files: Vec<FileEntry>,
    ) -> Result<(), Refusal> {
        let state = self.state()?;
        if let Some(project) = project {
            known_project(&state, project)?;
        }
        let invalid =
            |description: String| Err(Refusal::one("skill-invalid", "skill", description));
        // Git keeps no file under a `.git`, in any case of its letters
        let plain = |path: &str| {
            !path.is_empty()
                && path.split('/').all(|part| {
                    !part.is_empty()
                        && part != "."
                        && part != ".."
                        && !part.eq_ignore_ascii_case(".git")
                })
        };
        if !plain(skill) || skill.contains('/') {
            return invalid(format!("`{skill}` is not the name of a skill"));
        }
        if !files.iter().any(|file| file.path == "SKILL.md") {
            return invalid(format!("skill `{skill}` has no SKILL.md at its top"));
        }
        if let Some(file) = files.iter().find(|file| !plain(&file.path)) {
            return invalid(format!("`{}` is not a path inside the skill", file.path));
        }
        if let Some(file) = files
            .iter()
            .find(|file| file.content.len() > SKILL_FILE_LIMIT)
        {
            return invalid(format!(
                "`{}` is over the limit of {SKILL_FILE_LIMIT} bytes",
                file.path
            ));
        }
        let root = skill_path(project, skill);
        let removed: Vec<String> = self
            .store
            .list(&root)?
            .into_iter()
            .filter(|path| !files.iter().any(|file| &file.path == path))
            .map(|path| format!("{root}/{path}"))
            .collect();
        let written: Vec<(String, Vec<u8>)> = files
            .into_iter()
            .map(|file| (format!("{root}/{}", file.path), file.content))
            .collect();
        let event = Event::SkillAdded {
            project: project.map(str::to_string),
            skill: skill.to_string(),
        };
        self.record_files(&written, &removed, &[event], &format!("add skill {skill}"))
    }

    pub fn set_instructions(
        &self,
        project: &str,
        repository: &str,
        content: Vec<u8>,
    ) -> Result<(), Refusal> {
        let state = self.state()?;
        if known_project(&state, project)?
            .repository(repository)
            .is_none()
        {
            return Err(Refusal::one(
                "unknown-repository",
                "repository",
                format!("project `{project}` has no repository `{repository}`"),
            ));
        }
        let file = (instructions_path(project, repository), content);
        let event = Event::InstructionsSet {
            project: project.to_string(),
            repository: repository.to_string(),
        };
        self.record(
            &[file],
            &[event],
            &format!("set instructions of {project}/{repository}"),
        )
    }

    pub fn add_standing_answer(&self, project: Option<&str>, text: &str) -> Result<u32, Refusal> {
        let state = self.state()?;
        if let Some(project) = project {
            known_project(&state, project)?;
        }
        if text.trim().is_empty() {
            return Err(Refusal::one(
                "empty-text",
                "text",
                "a standing answer needs a text".into(),
            ));
        }
        let id = state.next_standing_answer_id();
        let event = Event::StandingAnswerAdded {
            id,
            project: project.map(str::to_string),
            text: text.to_string(),
        };
        self.record(&[], &[event], &format!("add standing answer {id}"))?;
        Ok(id)
    }

    pub fn remove_standing_answer(&self, id: u32) -> Result<(), Refusal> {
        let state = self.state()?;
        if !state.standing_answers.iter().any(|answer| answer.id == id) {
            return Err(Refusal::one(
                "unknown-standing-answer",
                "id",
                format!("no standing answer {id}"),
            ));
        }
        let event = Event::StandingAnswerRemoved { id };
        self.record(&[], &[event], &format!("remove standing answer {id}"))
    }

    pub fn file_work(&self, filing: Filing) -> Result<String, Refusal> {
        let state = self.state()?;
        let mut problems = Vec::new();
        let mut problem = |code, field, description: String| {
            problems.push(Problem {
                code,
                field: Some(field),
                description,
            })
        };
        let project = state.projects.get(&filing.project);
        if project.is_none() {
            problem(
                "unknown-project",
                "project",
                format!("no project `{}`", filing.project),
            );
        }
        let flow_name = filing
            .flow
            .or_else(|| project.and_then(|project| project.data.default_flow.clone()))
            .or_else(|| state.default_flow.clone());
        let flow = flow_name
            .as_deref()
            .and_then(|name| state.flow(&filing.project, name));
        match &flow_name {
            None if project.is_some() => problem(
                "no-flow",
                "flow",
                "the work names no flow, and neither the project nor the owner has a default flow"
                    .into(),
            ),
            Some(name) if flow.is_none() => problem(
                "unknown-flow",
                "flow",
                format!("no flow `{name}` for project `{}`", filing.project),
            ),
            _ => {}
        }
        let harness = filing
            .harness
            .filter(|harness| !harness.trim().is_empty())
            .or_else(|| project.and_then(|project| project.data.harness.clone()));
        match &harness {
            None if project.is_some() => {
                problem("no-harness", "harness", "a work needs a harness".into())
            }
            None => {}
            Some(name) => {
                if let Err(unknown) = known_harness(&state, "harness", name) {
                    problem(unknown.code, "harness", unknown.description)
                }
            }
        }
        if filing.request.trim().is_empty() {
            problem("empty-request", "request", "a work needs a request".into());
        }
        if let Some(earlier) = &filing.earlier {
            match state.work(earlier) {
                None => problem("unknown-work", "earlier", format!("no work `{earlier}`")),
                Some(work) if !work.status.is_ended() => problem(
                    "earlier-not-ended",
                    "earlier",
                    format!("work `{earlier}` has not ended"),
                ),
                Some(_) => {}
            }
        }
        let mut repositories = Vec::new();
        if let Some(project) = project {
            let mut chosen = filing.repositories;
            if chosen.is_empty() {
                chosen = project
                    .data
                    .repositories
                    .iter()
                    .map(|repository| ChosenRepository {
                        name: repository.name.clone(),
                        writable: true,
                        base: None,
                    })
                    .collect();
            }
            for (at, choice) in chosen.iter().enumerate() {
                if chosen[..at]
                    .iter()
                    .any(|earlier| earlier.name == choice.name)
                {
                    problem(
                        "repository-twice",
                        "repositories",
                        format!("repository `{}` is named twice", choice.name),
                    );
                    continue;
                }
                match project.repository(&choice.name) {
                    Some(repository) => {
                        let base = choice.base.as_ref().unwrap_or(&repository.base);
                        if let Some(fault) = base_fault(base) {
                            problem("base-invalid", "repositories", fault);
                        }
                        let repository = WorkRepository {
                            name: choice.name.clone(),
                            writable: choice.writable,
                            address: repository.address.clone(),
                            base: base.clone(),
                        };
                        if let Some(fault) = address_fault(&repositories, &repository) {
                            problem("repository-twice", "repositories", fault);
                        }
                        repositories.push(repository);
                    }
                    None => problem(
                        "unknown-repository",
                        "repositories",
                        format!(
                            "project `{}` has no repository `{}`",
                            project.name(),
                            choice.name
                        ),
                    ),
                }
            }
            repositories.sort_by_key(|repository| project.place(&repository.name));
        }
        problems.extend(attachment_problems(&filing.attachments));
        if let (Some(project), Some(flow)) = (project, flow) {
            problems.extend(flow_problems(
                &state,
                project,
                &flow.flow,
                harness.as_deref(),
                project.data.checking_harness.as_deref(),
            ));
        }
        let (Some(flow), Some(harness), true) = (flow, harness, problems.is_empty()) else {
            return Err(Refusal::Problems(problems));
        };
        let work = state.next_work_id();
        let child_flows = child_flow_texts(&state, &filing.project, &flow.flow);
        let event = Event::WorkFiled {
            work: work.clone(),
            project: filing.project,
            flow: flow.text.clone(),
            harness,
            checking_harness: project.and_then(|project| project.data.checking_harness.clone()),
            earlier: filing.earlier,
            repositories,
            toolchains: project
                .map(|project| project.data.toolchains.clone())
                .unwrap_or_default(),
            child_flows,
            parent: None,
        };
        self.record_with(
            &work,
            REQUEST_FILE,
            filing.request.into_bytes(),
            filing.attachments,
            vec![event],
            &format!("file {work}"),
        )?;
        Ok(work)
    }

    // Records what one of `State::owed_parents` is owed next and what asks nothing of the executor: that its collected
    // child work has no commit for it, the filing of the next entry of its list as a work, which inherits what the parent
    // holds, or, once there is none left, that the parent goes on.
    // shortcut: a merge by hand since the hosting was asked last, as while the parent stands at the consent behind its
    // list, is not seen here, so a child work may write to a repository that is closed for the parent, and what it
    // commits there stops the parent once collected; ask before the first entry is filed, with an event that records the
    // merge, once an owner meets it
    pub fn serve_parent(&self, state: &State, parent: &Work) -> Result<(), Refusal> {
        if let Some(child) = state.to_collect(parent) {
            return self.collect(parent, &child.id, Vec::new());
        }
        let Some(entry) = parent.listed.first() else {
            let event = Event::ChildrenEnded {
                work: parent.id.clone(),
            };
            let list = self.children_list(state, parent)?;
            let message = format!("the child works of {} have ended", parent.id);
            return self.record(&[list], &[event], &message);
        };
        let named = listing(parent);
        let mut flows = parent.child_flows.iter();
        let flow = flows
            .find(|known| named.is_some_and(|named| named.flow == known.flow.name))
            .ok_or_else(|| format!("work `{}` holds no flow for its child works", parent.id))?;
        // In the order of the parent, which the operations follow. The list was refused where it named one that the parent
        // lacks, and no command takes one away. An entry that names none gets every one.
        let repositories = parent.repositories.iter().filter_map(|held| {
            let mut listed = entry.repositories.iter();
            let listed = listed.find(|listed| listed.name == held.name);
            let gets = listed.is_some() || entry.repositories.is_empty();
            gets.then(|| WorkRepository {
                writable: parent.writes_to(held) && listed.is_none_or(|listed| listed.writable),
                ..held.clone()
            })
        });
        let repositories = repositories.collect();
        let work = state.next_work_id();
        let event = Event::WorkFiled {
            work: work.clone(),
            project: parent.project.clone(),
            flow: flow.text.clone(),
            harness: parent.harness.clone(),
            checking_harness: parent.checking_harness.clone(),
            earlier: None,
            repositories,
            toolchains: parent.toolchains.clone(),
            child_flows: Vec::new(),
            parent: Some(parent.id.clone()),
        };
        let request = entry.request.clone().into_bytes();
        let message = format!("file {work}, a child work of {}", parent.id);
        self.record(
            &[(work_path(&work, REQUEST_FILE), request)],
            &[event],
            &message,
        )
    }

    // The file that tells how each child work of every list ended, with its pull requests, for the steps of the parent.
    // One that has not ended is ended by the owner in the record that brings the file.
    fn children_list(&self, state: &State, parent: &Work) -> Result<(String, Vec<u8>), Refusal> {
        let mut list = String::new();
        for child in state.children(&parent.id) {
            let request = self.store.read(&work_path(&child.id, REQUEST_FILE))?;
            let request = String::from_utf8_lossy(&request.unwrap_or_default()).into_owned();
            let ended = match child.status {
                Status::Ended { by_owner: false } => "finished",
                _ => "cancelled",
            };
            // the first line that says anything, as an agent wrote the request
            let first = request.trim().lines().next().unwrap_or_default();
            list += &format!("{} {ended}: {first}\n", child.id);
            for repository in &child.repositories {
                if let Some(pull) = child.pull_requests.get(&repository.name) {
                    list += &format!("  {}: {}\n", repository.name, pull.url);
                }
            }
        }
        Ok((work_path(&parent.id, CHILDREN_FILE), list.into_bytes()))
    }

    fn collect(
        &self,
        parent: &Work,
        child: &str,
        commits: Vec<RecordedCommit>,
    ) -> Result<(), Refusal> {
        let event = Event::ChildCollected {
            work: parent.id.clone(),
            child: child.into(),
            commits,
        };
        let message = format!("collect {child}, a child work of {}", parent.id);
        self.record(&[], &[event], &message)
    }

    // Records what became of a `collection`: the commits are those of the parent from now on, or, where one of them does
    // not contain its start, the parent stops with none of them. Nothing is recorded where the owner ended the parent
    // meanwhile.
    pub fn record_collection(&self, collection: &Bringing, contained: bool) -> Result<(), Refusal> {
        let state = self.state()?;
        let parent = known_work(&state, &collection.work)?;
        let child = &collection.from;
        let step = parent.status.step();
        let owed = state
            .to_collect(parent)
            .is_some_and(|owed| owed.id == *child);
        let Some(step) = step.filter(|_| owed) else {
            return Ok(());
        };
        if contained {
            let commits = collection.commits.iter();
            let commits = commits.map(|(commit, _)| commit.clone()).collect();
            return self.collect(parent, child, commits);
        }
        let reason = StopReason::ChildLacksStart {
            child: child.clone(),
        };
        let name = &parent.flow.steps[step].name;
        let message = stop_message(&parent.id, name, parent.visit(step), &reason);
        let event = Event::StepStopped {
            work: parent.id.clone(),
            step,
            reason,
            pull_requests: Vec::new(),
            pushed: Vec::new(),
        };
        let list = self.children_list(&state, parent)?;
        self.record(&[list], &[event], &message)
    }

    pub fn answer(
        &self,
        work_id: &str,
        text: &str,
        keep: Option<Keep>,
        attached: Vec<FileEntry>,
    ) -> Result<(), Refusal> {
        let state = self.state()?;
        let work = known_work(&state, work_id)?;
        let asked = match &work.status {
            Status::WaitingAnswer { questions, .. } => {
                format!("Question: {}", domain::numbered(questions))
            }
            // an answer at a proposal to change the flow declines it
            Status::WaitingProposal { proposal, .. } => format!("Proposal: {proposal}"),
            _ => {
                return Err(stale(work, "no-question", "work", "waits for no answer"));
            }
        };
        if text.trim().is_empty() {
            return Err(Refusal::one(
                "empty-text",
                "text",
                "an answer needs a text".into(),
            ));
        }
        let number = count(work, |entry| matches!(entry, Entry::Answer { .. })) + 1;
        let file = format!("{FACTORY_PART}answers/{number}.md");
        let content = format!("{asked}\n\nAnswer: {text}\n");
        let mut events = vec![Event::QuestionAnswered {
            work: work_id.to_string(),
            file: file.clone(),
        }];
        if let Some(keep) = keep {
            events.push(Event::StandingAnswerAdded {
                id: state.next_standing_answer_id(),
                project: (keep == Keep::Project).then(|| work.project.clone()),
                text: text.to_string(),
            });
        }
        self.record_with(
            work_id,
            &file,
            content.into_bytes(),
            attached,
            events,
            &format!("answer {work_id}"),
        )
    }

    pub fn retry(&self, work_id: &str, rounds: Option<u32>) -> Result<(), Refusal> {
        let state = self.state()?;
        let work = known_work(&state, work_id)?;
        let limited = stop_that_takes(work, Command::Retry, "no-retry")? == StopReason::RoundLimit;
        if rounds.is_some() && !limited {
            let is = "is not stopped at its round limit";
            return Err(stale(work, "rounds-without-limit", "rounds", is));
        }
        // counted from the rounds used, which can lie above the limit of a flow the owner changed to
        let limit = limited.then(|| work.rounds_used.saturating_add(rounds.unwrap_or(1)));
        let event = Event::WorkRetried {
            work: work_id.to_string(),
            rounds,
            limit,
        };
        self.record(&[], &[event], &format!("retry {work_id}"))
    }

    pub fn back(
        &self,
        work_id: &str,
        to: &str,
        remark: &str,
        attached: Vec<FileEntry>,
    ) -> Result<(), Refusal> {
        let state = self.state()?;
        let work = known_work(&state, work_id)?;
        let reason = stop_that_takes(work, Command::Back, "no-back")?;
        let Some(to) = work.flow.steps.iter().position(|step| step.name == to) else {
            return Err(Refusal::one(
                "unknown-step",
                "to",
                format!("the flow of work `{work_id}` has no step `{to}`"),
            ));
        };
        // a step behind the list would pass over what its child works were to do
        if let (StopReason::ChildLacksStart { .. }, Some(listed)) = (reason, work.status.step())
            && to > listed
        {
            let steps = &work.flow.steps;
            let (listed, to) = (&steps[listed].name, &steps[to].name);
            return Err(Refusal::one(
                "no-back",
                "to",
                format!(
                    "work `{work_id}` is stopped at {listed}, which lists its child works, and goes back to it or to a step before it, not to {to}"
                ),
            ));
        }
        if remark.trim().is_empty() {
            return Err(Refusal::one(
                "remark-required",
                "remark",
                "a work is sent back with a remark".into(),
            ));
        }
        let (file, content) = remark_file(work, remark);
        let event = Event::WorkSentBack {
            work: work_id.to_string(),
            to,
            remark: file.clone(),
        };
        self.record_with(
            work_id,
            &file,
            content,
            attached,
            vec![event],
            &format!("send {work_id} back to {}", work.flow.steps[to].name),
        )
    }

    // A remark sent to a work that has not ended: a file for its next session, which moves nothing.
    pub fn remark(
        &self,
        work_id: &str,
        text: &str,
        attached: Vec<FileEntry>,
    ) -> Result<(), Refusal> {
        let state = self.state()?;
        let work = known_work(&state, work_id)?;
        if work.status.is_ended() {
            return Err(already_ended(work_id));
        }
        if text.trim().is_empty() {
            return Err(Refusal::one(
                "empty-text",
                "text",
                "a remark needs a text".into(),
            ));
        }
        let (file, content) = remark_file(work, text);
        let event = Event::RemarkSent {
            work: work_id.to_string(),
            file: file.clone(),
        };
        self.record_with(
            work_id,
            &file,
            content,
            attached,
            vec![event],
            &format!("remark on {work_id}"),
        )
    }

    pub fn pass(&self, work_id: &str) -> Result<(), Refusal> {
        let state = self.state()?;
        stop_that_takes(known_work(&state, work_id)?, Command::Pass, "no-pass")?;
        let event = Event::StepPassedByOwner {
            work: work_id.to_string(),
        };
        self.record(
            &[],
            &[event],
            &format!("pass the stopped step of {work_id}"),
        )
    }

    pub fn record_cleanup(&self, work_id: &str, cleanup: Cleanup) -> Result<(), Refusal> {
        let event = Event::WorkCleanedUp {
            work: work_id.to_string(),
            left: cleanup.left,
            files_stayed: cleanup.files_stayed,
        };
        self.record(&[], &[event], &format!("{work_id} cleaned up"))
    }

    // the executor removed the files that stayed there when the work was cleaned up
    pub fn record_files_removed(&self, work_id: &str) -> Result<(), Refusal> {
        let state = self.state()?;
        let cleanup = known_work(&state, work_id)?.cleanup.clone();
        let cleanup = Cleanup {
            files_stayed: None,
            ..cleanup.unwrap_or_default()
        };
        self.record_cleanup(work_id, cleanup)
    }

    // Ends the work and, of a parent, each child work that has not ended, in one record, and gives the works it ended.
    pub fn end(&self, work_id: &str) -> Result<Vec<String>, Refusal> {
        let state = self.state()?;
        let work = known_work(&state, work_id)?;
        if work.status.is_ended() {
            return Err(already_ended(work_id));
        }
        let files = match work.listing_step() {
            // the wait ends with the child works, and a later work may read the folder
            Some(_) => vec![self.children_list(&state, work)?],
            None => Vec::new(),
        };
        let open = state.children(work_id);
        let open = open.filter(|child| !child.status.is_ended());
        let mut ended = vec![work_id.to_string()];
        ended.extend(open.map(|child| child.id.clone()));
        let events = ended.iter().cloned();
        let events: Vec<_> = events.map(|work| Event::WorkEnded { work }).collect();
        self.record(&files, &events, &format!("end {work_id}"))?;
        Ok(ended)
    }

    pub fn change_flow(&self, work_id: &str, flow: &str, at: Option<&str>) -> Result<(), Refusal> {
        let state = self.state()?;
        let work = known_work(&state, work_id)?;
        let stood = waiting_step(work)?;
        let mut files = Vec::new();
        // a restore stopped it as it waited for its child works
        if work.listing_step().is_some() {
            // what an open one does would be left behind, and so would the commits that the work has yet to take
            let mut children = state.children(work_id);
            if children.any(|child| !child.status.is_ended() || child.uncollected) {
                let is = "keeps its flow until its child works have ended and their commits are collected";
                return Err(stale(work, "not-waiting", "work", is));
            }
            files.push(self.children_list(&state, work)?);
        }
        let Some(defined) = state.flow(&work.project, flow) else {
            return Err(Refusal::one(
                "unknown-flow",
                "flow",
                format!("no flow `{flow}` for project `{}`", work.project),
            ));
        };
        let steps = &defined.flow.steps;
        let place = |name: &str| steps.iter().position(|step| step.name == name);
        let mut problems = Vec::new();
        if let Some(name) = at.filter(|name| place(name).is_none()) {
            problems.push(Problem {
                code: "unknown-step",
                field: Some("at"),
                description: format!("flow `{flow}` has no step `{name}`"),
            });
        }
        problems.extend(flow_problems(
            &state,
            known_project(&state, &work.project)?,
            &defined.flow,
            Some(&work.harness),
            work.checking_harness.as_deref(),
        ));
        problems.extend(child_problems(&state, work, &defined.flow));
        if !problems.is_empty() {
            return Err(Refusal::Problems(problems));
        }
        // without `--at` the step of the same name as the one the work stood at, or else the first
        let at = place(at.unwrap_or(&work.flow.steps[stood].name)).unwrap_or(0);
        let event = Event::FlowChanged {
            work: work_id.to_string(),
            flow: defined.text.clone(),
            at,
            child_flows: child_flow_texts(&state, &work.project, &defined.flow),
        };
        self.record(
            &files,
            &[event],
            &format!("change the flow of {work_id} to {flow}"),
        )
    }

    // Adds a repository of the project to a waiting work, or lets the work write to one that it holds read-only. A child
    // work gets one of its parent, as the parent recorded it.
    pub fn give_repository(
        &self,
        work_id: &str,
        name: &str,
        writable: bool,
    ) -> Result<(), Refusal> {
        let state = self.state()?;
        let work = known_work(&state, work_id)?;
        waiting_step(work)?;
        let project = known_project(&state, &work.project)?;
        let parent = work.parent.as_ref().and_then(|id| state.work(id));
        let known = match parent {
            Some(parent) => {
                let mut held = parent.repositories.iter();
                held.find(|held| held.name == name).cloned()
            }
            None => project.repository(name).map(|known| WorkRepository {
                name: name.into(),
                writable,
                address: known.address.clone(),
                base: known.base.clone(),
            }),
        };
        let Some(known) = known else {
            let lacks = match parent {
                Some(parent) => format!(
                    "work `{}`, the parent of `{work_id}`, has no repository `{name}`, and a child work gets none that its parent lacks",
                    parent.id
                ),
                None => format!("project `{}` has no repository `{name}`", work.project),
            };
            return Err(Refusal::one("unknown-repository", "repository", lacks));
        };
        // the commits of one that stands alone go into a pull request of its own
        if let Some(parent) = parent
            && writable
            && work.uncollected
            && !parent.writes_to(&known)
        {
            return Err(Refusal::one(
                "not-writable",
                "repository",
                format!(
                    "work `{}`, the parent of `{work_id}`, only reads the repository `{name}`, so it cannot take what `{work_id}` commits there",
                    parent.id
                ),
            ));
        }
        let held = &work.repositories;
        let (repository, place) = match held.iter().position(|held| held.name == name) {
            Some(_) if !writable => {
                return Err(Refusal::one(
                    "already-held",
                    "repository",
                    format!("work `{work_id}` holds the repository `{name}` already"),
                ));
            }
            Some(_) if work.closed.contains_key(name) => {
                let url = &work.pull_requests[name].url;
                return Err(Refusal::one(
                    "already-writable",
                    "repository",
                    format!(
                        "the pull request {url} of work `{work_id}` was merged, so the repository `{name}` is closed for it, and a further change there goes into a new work"
                    ),
                ));
            }
            Some(place) if held[place].writable => {
                return Err(Refusal::one(
                    "already-writable",
                    "repository",
                    format!("work `{work_id}` writes to the repository `{name}` already"),
                ));
            }
            // it keeps the address and the base branch that the work recorded
            Some(place) => {
                let writable = WorkRepository {
                    writable,
                    ..held[place].clone()
                };
                (writable, place)
            }
            None => {
                let added = WorkRepository { writable, ..known };
                // the work keeps its own order, which may be another one: ahead of the first that the project has behind
                // it, and that a child work has from its parent
                let order = |name: &str| match parent {
                    Some(parent) => {
                        let mut held = parent.repositories.iter();
                        held.position(|held| held.name == name)
                    }
                    None => project.place(name),
                };
                let behind = |held: &WorkRepository| order(&held.name) > order(name);
                let place = held.iter().position(behind);
                (added, place.unwrap_or(held.len()))
            }
        };
        if let Some(fault) = address_fault(held, &repository) {
            return Err(Refusal::one("repository-twice", "repository", fault));
        }
        let event = Event::RepositoryGiven {
            work: work_id.to_string(),
            repository,
            place,
        };
        self.record(
            &[],
            &[event],
            &format!("give {work_id} the repository {name}"),
        )
    }

    // Puts every step of the work on the harness, the checking ones too. `in_session` says that a thread carries out a
    // session step of the work, which may have recorded no start yet.
    pub fn change_harness(
        &self,
        work_id: &str,
        harness: &str,
        in_session: bool,
    ) -> Result<(), Refusal> {
        let state = self.state()?;
        let work = known_work(&state, work_id)?;
        let stands = match work.listing_step() {
            // each entry is a work of its own by now, and the step that listed them is behind this one
            Some(step) if work.listed.is_empty() => Some(work.behind_children(step)),
            _ => work.status.step(),
        };
        let Some(stands) = stands else {
            return Err(already_ended(work_id));
        };
        // a session is recorded at its end under the harness of its step, so none may be open, with a thread or without
        if in_session || work.session.is_some() {
            return Err(Refusal::one(
                "session-running",
                "work",
                format!("a session of work `{work_id}` runs"),
            ));
        }
        known_harness(&state, "harness", harness)?;
        let remaining = remaining_steps(&work.flow, stands);
        let mut problems = missing_capabilities(&state, remaining, harness, None, None);
        for DefinedFlow { flow, .. } in &work.child_flows {
            let mut named = remaining.iter().filter_map(Step::child_works);
            if named.any(|child_works| child_works.flow == flow.name) {
                let (steps, name) = (&flow.steps, Some(flow.name.as_str()));
                problems.extend(missing_capabilities(&state, steps, harness, None, name));
            }
        }
        if !problems.is_empty() {
            return Err(Refusal::Problems(problems));
        }
        let event = Event::HarnessChanged {
            work: work_id.to_string(),
            harness: harness.to_string(),
        };
        self.record(
            &[],
            &[event],
            &format!("change the harness of {work_id} to {harness}"),
        )
    }

    pub fn consent(
        &self,
        work_id: &str,
        passed: bool,
        remark: Option<&str>,
        attached: Vec<FileEntry>,
        strike: &[u32],
    ) -> Result<(), Refusal> {
        let state = self.state()?;
        let work = known_work(&state, work_id)?;
        let Status::WaitingConsent { step } = work.status else {
            return Err(stale(work, "no-consent", "work", "waits for no consent"));
        };
        // a consent not passed starts none of the entries, so it has none to strike
        let entries = if passed { work.listed.len() } else { 0 };
        let struck: BTreeSet<u32> = strike.iter().copied().collect();
        let unknown = struck
            .iter()
            .filter(|entry| !(1..=entries).contains(&(**entry as usize)));
        let problems: Vec<_> = unknown
            .map(|entry| Problem {
                code: "unknown-entry",
                field: Some("strike"),
                description: format!(
                    "the consent at `{}` shows no entry `{entry}` to strike",
                    work.flow.steps[step].name
                ),
            })
            .collect();
        if !problems.is_empty() {
            return Err(Refusal::Problems(problems));
        }
        let remark = remark.filter(|text| !text.trim().is_empty());
        if remark.is_none() && (!passed || !attached.is_empty()) {
            let needs = if passed {
                "an attachment of a consent goes with a remark"
            } else {
                "a consent not passed needs a remark"
            };
            return Err(Refusal::one("remark-required", "remark", needs.into()));
        }
        let remark = remark.map(|text| remark_file(work, text));
        let event = Event::ConsentGiven {
            work: work_id.to_string(),
            step,
            passed,
            remark: remark.as_ref().map(|(file, _)| file.clone()),
            struck: struck.into_iter().collect(),
        };
        let verdict = if passed { "passed" } else { "not passed" };
        let message = format!("consent of {work_id} {verdict}");
        match remark {
            Some((file, content)) => {
                self.record_with(work_id, &file, content, attached, vec![event], &message)
            }
            None => self.record(&[], &[event], &message),
        }
    }

    pub fn folder(&self, work_id: &str) -> Result<Vec<FileEntry>, Refusal> {
        let root = format!("works/{work_id}");
        let mut entries = Vec::new();
        for path in self.store.list(&root)? {
            let content = self
                .store
                .read(&format!("{root}/{path}"))?
                .unwrap_or_default();
            entries.push(FileEntry { path, content });
        }
        Ok(entries)
    }

    pub fn read_file(
        &self,
        work_id: &str,
        path: &str,
        step: Option<&str>,
        visit: Option<u32>,
    ) -> Result<Vec<u8>, Refusal> {
        let state = self.state()?;
        let work = known_work(&state, work_id)?;
        let stored = work_path(work_id, path);
        let content = match step {
            None => self.store.read(&stored)?,
            Some(name) => {
                let run = work.last_run_of(name, visit).ok_or_else(|| {
                    Refusal::one(
                        "unknown-step-run",
                        "step",
                        format!("work `{work_id}` has no such run of `{name}`"),
                    )
                })?;
                let record = match run.children_file {
                    // the visit led to it, though it came behind the end of the visit
                    Some((brought, _)) if path == CHILDREN_FILE => brought,
                    _ => run.record,
                };
                self.store.read_at(record, &stored)?
            }
        };
        content.ok_or_else(|| {
            Refusal::one(
                "unknown-file",
                "path",
                format!("work `{work_id}` has no file `{path}` there"),
            )
        })
    }

    // The request of the work whose step starts next at `now`, or that work and why its request cannot be made. `skip`
    // names the works that start nothing now, and `taken` the harness of each place that is taken.
    pub fn next_request(
        &self,
        state: &State,
        skip: &[String],
        taken: &[String],
        now: u64,
    ) -> Result<Option<StepRequest>, (String, Refusal)> {
        next_work(state, skip, taken, now)
            .map(|(work, step)| {
                self.request(state, work, step)
                    .map_err(|refusal| (work.id.clone(), refusal))
            })
            .transpose()
    }

    // The request of the step a work is ready at, with its inputs as the store holds them now.
    fn request(&self, state: &State, work: &Work, step: usize) -> Result<StepRequest, Refusal> {
        let standing_answers = state
            .standing_answers_for(&work.project)
            .iter()
            .map(|answer| match &answer.project {
                Some(project) => format!("- ({project}) {}\n", answer.text),
                None => format!("- {}\n", answer.text),
            })
            .collect();
        let project = &state.projects[&work.project];
        let mut instructions = Vec::new();
        for repository in &work.repositories {
            if project.instructions.contains(&repository.name) {
                let content = self
                    .store
                    .read(&instructions_path(&work.project, &repository.name))?
                    .unwrap_or_default();
                instructions.push(FileEntry {
                    path: format!("{}.md", repository.name),
                    content,
                });
            }
        }
        let earlier = match &work.earlier {
            Some(earlier) => self.folder(earlier)?,
            None => Vec::new(),
        };
        let definition = &work.flow.steps[step];
        // The folders of the parent and of the child works are for sessions alone: an operation has no use for them, and
        // its request is made at every poll.
        // shortcut: they have no limit together, and the engine and the executor hold an order whole in memory, so very
        // many child works with folders of up to 200 MB each may not fit; bound them, and tell the session what is left
        // out, once an owner meets that
        let (mut parent, mut children) = (Vec::new(), Vec::new());
        if matches!(definition.kind, StepKind::Session { .. }) {
            if let Some(of) = &work.parent {
                parent = self.folder(of)?;
            }
            for child in state.children(&work.id) {
                for file in self.folder(&child.id)? {
                    children.push(FileEntry {
                        path: format!("{}/{}", child.id, file.path),
                        ..file
                    });
                }
            }
        }
        let mut skills = Vec::new();
        for skill in definition.delivered_skills() {
            // a skill removed from the store since the filing reaches the session as none
            let Some(level) = state.skill_level(&work.project, skill) else {
                continue;
            };
            let root = skill_path(level, skill);
            for path in self.store.list(&root)? {
                let content = self
                    .store
                    .read(&format!("{root}/{path}"))?
                    .unwrap_or_default();
                skills.push(FileEntry {
                    path: format!("{skill}/{path}"),
                    content,
                });
            }
        }
        let moves = work.moves();
        let (began, answers) = visit(&moves, &definition.name);
        let mut answered = Vec::new();
        for file in answers {
            answered.push(format!("{}\n", self.said(work, file)?));
        }
        let reason = match began {
            Some(Entry::Remark { file, .. }) => Some(format!(
                "The owner sent the work back to this step and remarked:\n{}",
                self.said(work, file)?
            )),
            // the remark of a passed consent is a file for the later steps and no reason
            Some(Entry::Consent {
                step: consent,
                passed: false,
                remark: Some(file),
            }) => Some(format!(
                "The owner did not pass the consent step {consent} and remarked:\n{}",
                self.said(work, file)?
            )),
            Some(Entry::Step(run)) => sent_back(run, &definition.name),
            _ => None,
        };
        let start = match moves.last() {
            Some(Entry::Unfinished { reason, .. }) => Start::Fresh {
                interrupted: reason.clone(),
            },
            _ => Start::First,
        };
        // an operation runs on no harness, and its request names that of the work
        let harness = work.harness_at(step).unwrap_or(&work.harness);
        let entry = match &definition.kind {
            StepKind::Session { class, .. } => known_harness(state, "harness", harness)
                .ok()
                .and_then(|known| known.models?.remove(class)),
            _ => None,
        };
        Ok(StepRequest {
            work: work.id.clone(),
            filed_at: work.filed_at,
            project: work.project.clone(),
            harness: harness.into(),
            configuration: state.harnesses.get(harness).cloned(),
            model: entry.as_ref().map(|entry| entry.model.clone()),
            effort: entry.and_then(|entry| entry.effort),
            step: definition.name.clone(),
            kind: definition.kind.clone(),
            visit: work.visit(step),
            start,
            start_reason: work.start_reason(step),
            sessions: work.sessions.clone(),
            from_parent: from_parent(state, work),
            waited: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .saturating_sub(Duration::from_secs(work.ready_at)),
            reason,
            answered,
            repositories: work
                .repositories
                .iter()
                .map(|repository| StepRepository::of(work, repository))
                .collect(),
            toolchains: work.toolchains.clone(),
            host_tools: project.data.host_tools.clone(),
            folder: self.folder(&work.id)?,
            standing_answers,
            instructions,
            earlier,
            parent,
            children,
            skills,
            asks_merges: asks_merges(work),
        })
    }

    pub fn hand_over(&self, request: &StepRequest, outcome: StepOutcome) -> Result<(), Refusal> {
        let state = self.state()?;
        let work = known_work(&state, &request.work)?;
        let step = running_step(work, request)?;
        for recorded in &outcome.commits {
            let writable = work
                .repositories
                .iter()
                .any(|repository| repository.name == recorded.repository && repository.writable);
            if !writable || work.closed.contains_key(&recorded.repository) {
                return Err(Refusal::one(
                    "commit-not-writable",
                    "commits",
                    format!(
                        "work `{}` does not write into repository `{}`",
                        request.work, recorded.repository
                    ),
                ));
            }
        }
        let commits = if work.flow.steps[step].is_checking() {
            Vec::new()
        } else {
            outcome.commits
        };
        let part = match request.kind {
            StepKind::Operation(_) => FACTORY_PART,
            _ => STEPS_PART,
        };
        let changed: Vec<String> = outcome
            .files
            .iter()
            .map(|file| format!("{part}{}", file.path))
            .collect();
        let files: Vec<(String, Vec<u8>)> = changed
            .iter()
            .zip(outcome.files)
            .map(|(path, file)| (work_path(&request.work, path), file.content))
            .collect();
        // what an operation leaves in its places is their whole new state: an earlier report it did not write again leaves the folder
        let places = match request.kind {
            StepKind::Operation(operation) => operations::report_places(operation),
            _ => &[],
        };
        let deleted: Vec<String> = outcome
            .removed
            .iter()
            .map(|path| format!("{part}{path}"))
            .collect();
        let mut removed = Vec::new();
        if !places.is_empty() || !deleted.is_empty() {
            for path in self.store.list(&format!("works/{}", request.work))? {
                let report = path
                    .strip_prefix(FACTORY_PART)
                    .is_some_and(|rest| places.iter().any(|place| rest.starts_with(place)));
                if (report || deleted.contains(&path)) && !changed.contains(&path) {
                    removed.push(path);
                }
            }
        }
        let stored: Vec<String> = removed
            .iter()
            .map(|path| work_path(&request.work, path))
            .collect();
        let verdict = match outcome.verdict {
            Verdict::Passed { report } => Verdict::Passed {
                report: report.map(|path| format!("{part}{path}")),
            },
            Verdict::NotPassed { report } => Verdict::NotPassed {
                report: format!("{part}{report}"),
            },
            Verdict::FlowProposal { report } => Verdict::FlowProposal {
                report: format!("{part}{report}"),
            },
            verdict @ (Verdict::Question { .. } | Verdict::ChildWorks { .. }) => verdict,
        };
        let summary = match &verdict {
            Verdict::Passed { .. } => "passed",
            Verdict::NotPassed { .. } => "not passed",
            Verdict::Question { .. } => "asked a question",
            Verdict::FlowProposal { .. } => "proposed a change of the flow",
            Verdict::ChildWorks { .. } => "listed child works",
        };
        let message = format!(
            "{} {} visit {} {summary}",
            request.work, request.step, request.visit
        );
        let event = Event::StepEnded {
            work: request.work.clone(),
            step,
            verdict,
            files: changed,
            removed,
            commits,
            conflicts: outcome.conflicts,
            reviews: outcome.reviews,
            pull_requests: outcome.pull_requests,
            usage: outcome.usage,
        };
        Ok(self.store.record(&files, &stored, &[event], &message)?)
    }

    pub fn stop_step(
        &self,
        request: &StepRequest,
        reason: StopReason,
        pull_requests: Vec<RecordedPullRequest>,
        pushed: Vec<String>,
    ) -> Result<(), Refusal> {
        let state = self.state()?;
        let step = running_step(known_work(&state, &request.work)?, request)?;
        let message = stop_message(&request.work, &request.step, request.visit, &reason);
        let event = Event::StepStopped {
            work: request.work.clone(),
            step,
            reason,
            pull_requests,
            pushed,
        };
        self.record(&[], &[event], &message)
    }

    // gives the request of the session that starts at `now`, with its inputs in the state of this moment
    pub fn record_start(
        &self,
        request: &StepRequest,
        learned: &Learned,
        now: u64,
    ) -> Result<StepRequest, Refusal> {
        let state = self.state()?;
        let work = known_work(&state, &request.work)?;
        let step = running_step(work, request)?;
        let prepared = &request.configuration;
        let request = self.request(&state, work, step)?;
        // the owner suspended factory work while this one was prepared
        if state.suspended {
            return Err(Refusal::Problems(vec![Problem {
                code: "factory-suspended",
                field: None,
                description: "factory work is suspended".into(),
            }]));
        }
        // another session met the dead login or the limit while this one was prepared
        if state.held.contains_key(&request.harness) || state.limit(&request.harness, now).is_some()
        {
            return Err(Refusal::one(
                "harness-limited",
                "harness",
                format!("the harness `{}` is held or in its limit", request.harness),
            ));
        }
        // the owner replaced the configuration meanwhile, and the tools that the new one names may be missing
        if request.configuration != *prepared {
            return Err(Refusal::one(
                "harness-replaced",
                "harness",
                format!("the harness `{}` was configured anew", request.harness),
            ));
        }
        let event = Event::SessionStarted {
            work: request.work.clone(),
            step,
            reason: request.start_reason,
            // a start commit does not move
            starts: learned
                .starts
                .iter()
                .filter(|start| !work.starts.contains_key(&start.repository))
                .cloned()
                .collect(),
            merged: learned.merged.clone(),
            heads: learned.heads.clone(),
        };
        let message = format!(
            "{} {} visit {} session started",
            request.work, request.step, request.visit
        );
        self.record(&[], &[event], &message)?;
        // the record gave this start its time
        let sessions = known_work(&self.state()?, &request.work)?.sessions.clone();
        Ok(StepRequest {
            sessions,
            ..request
        })
    }

    pub fn record_unfinished(
        &self,
        request: &StepRequest,
        reason: &str,
        known: bool,
        usage: Option<Usage>,
        stop: Option<StopReason>,
        cause: Option<Cause>,
    ) -> Result<(), Refusal> {
        let state = self.state()?;
        let work = known_work(&state, &request.work)?;
        let step = running_step(work, request)?;
        let no_login = cause == Some(Cause::Login);
        // a session older than the last resume may know only the login the owner replaced since: the next one tells
        // shortcut: a preparation has no start to compare, so one that found no login before the resume and ends after
        // it holds the harness anew, until one more resume; let the request say when it was handed out once that is met
        let outdated = work
            .session
            .is_some_and(|session| state.resumed.get(&request.harness) > Some(&session.record));
        let holds = no_login && !outdated && !state.held.contains_key(&request.harness);
        let hold = holds.then(|| Event::HarnessHeld {
            harness: request.harness.clone(),
            reason: reason.to_string(),
        });
        // the login was found not to work before the session started, so none ended
        if no_login && work.session.is_none() {
            let message = format!("hold harness {}", request.harness);
            return hold.map_or(Ok(()), |hold| self.record(&[], &[hold], &message));
        }
        let mut events = vec![Event::StepUnfinished {
            work: request.work.clone(),
            step,
            reason: reason.to_string(),
            known,
            usage,
            stop,
            cause,
            lost: false,
        }];
        events.extend(hold);
        let message = format!(
            "{} {} visit {} did not finish",
            request.work, request.step, request.visit
        );
        self.record(&[], &events, &message)
    }

    // Records the session that was stopped as the owner ended its work, with what it used. Nothing else comes of its
    // end, neither for the work nor for the harness. A step that ran no session has nothing to record.
    pub fn record_stopped_session(
        &self,
        request: &StepRequest,
        usage: Option<Usage>,
    ) -> Result<(), Refusal> {
        let state = self.state()?;
        let work = known_work(&state, &request.work)?;
        let mut steps = work.flow.steps.iter();
        let ran = steps.position(|step| step.name == request.step);
        let Some(step) = ran.filter(|_| work.session.is_some()) else {
            return Ok(());
        };
        let event = Event::StepUnfinished {
            work: request.work.clone(),
            step,
            reason: "the owner ended the work".into(),
            known: true,
            usage,
            stop: None,
            cause: None,
            lost: false,
        };
        let message = format!(
            "{} {} visit {} did not finish",
            request.work, request.step, request.visit
        );
        self.record(&[], &[event], &message)
    }

    // Records that the store is the backup `file`, restored at `at`, and stops each step it holds as in progress: every
    // one that a work is at or ready for, since the log does not tell whether it ran after the backup. A session that
    // started by itself would also take away what a newer one left. A parent that would file its next child work or go on
    // now stops too, since a session would follow; one that waits for a child work alone goes on by what the owner says
    // of that.
    pub fn record_restore(&self, at: u64, file: &str, last_work: u64) -> Result<(), Refusal> {
        let state = self.state()?;
        let mut events = vec![Event::Restored {
            at,
            file: file.into(),
            last_work,
        }];
        let ready = |work: &&Work| matches!(work.status, Status::Ready { .. });
        let ready = state.works.iter().filter(ready);
        events.extend(ready.chain(state.owed_parents()).filter_map(|work| {
            let step = work.status.step()?;
            let (work, session) = (work.id.clone(), work.session.is_some());
            Some(if session {
                Event::StepUnfinished {
                    work,
                    step,
                    reason: "the backup was made during the session".into(),
                    known: true,
                    usage: None,
                    stop: Some(StopReason::Restored),
                    cause: None,
                    lost: true,
                }
            } else {
                Event::StepStopped {
                    work,
                    step,
                    reason: StopReason::Restored,
                    pull_requests: Vec::new(),
                    pushed: Vec::new(),
                }
            })
        }));
        self.record(&[], &events, "the store was restored from a backup")
    }

    // At its start the engine ends each session whose start has no end: the engine stopped during it. That of a work
    // the owner ended stays without one. Of a backup whose receipt says that it is still made nobody knows the end: the
    // file is complete before its record is made, and no record holds its path.
    pub fn close_lost_sessions(&self) -> Result<(), Refusal> {
        let state = self.state()?;
        let mut lost: Vec<Event> = state
            .works
            .iter()
            .filter(|work| work.session.is_some())
            .filter_map(|work| {
                Some(Event::StepUnfinished {
                    work: work.id.clone(),
                    step: work.status.step()?,
                    reason: "the engine stopped during the session".into(),
                    known: true,
                    usage: None,
                    stop: None,
                    cause: None,
                    lost: true,
                })
            })
            .collect();
        let executing = state
            .receipts
            .values()
            .filter(|(_, receipt)| receipt.executing);
        lost.extend(executing.map(|(_, receipt)| {
            let code = String::from(OUTCOME_UNKNOWN);
            let description = String::from(
                "the engine did not record how the backup ended: a file that stands at its path may be complete or cut short, and a directory of the same name with the ending .partial is what the making left",
            );
            Event::CommandEnded {
                identity: receipt.identity.clone(),
                failure: Some(CommandFailure {
                    code: code.clone(),
                    description: description.clone(),
                    retry_safe: false,
                    problems: vec![CommandProblem {
                        code,
                        field: None,
                        description,
                    }],
                }),
            }
        }));
        if lost.is_empty() {
            return Ok(());
        }
        self.record(&[], &lost, "what the last engine left open is closed")
    }

    // An answer or a remark of the owner in its text, and the path of each file attached to it.
    fn said(&self, work: &Work, file: &str) -> Result<String, Refusal> {
        let content = self.store.read(&work_path(&work.id, file))?;
        let text = String::from_utf8_lossy(&content.unwrap_or_default())
            .trim_end()
            .to_string();
        Ok(match work.attachments.get(file) {
            Some(attached) => format!(
                "{text}\nThe owner attached to it: {} in the work folder.",
                attached.join(", ")
            ),
            None => text,
        })
    }

    // Records the events of a command with the file of the factory it writes and the attachments that came with it.
    fn record_with(
        &self,
        work: &str,
        file: &str,
        content: Vec<u8>,
        attached: Vec<FileEntry>,
        mut events: Vec<Event>,
        message: &str,
    ) -> Result<(), Refusal> {
        let problems = attachment_problems(&attached);
        if !problems.is_empty() {
            return Err(Refusal::Problems(problems));
        }
        let mut files = vec![(work_path(work, file), content)];
        let place = attachments_of(file);
        let mut paths = Vec::new();
        for attachment in attached {
            let path = format!("{place}{}", attachment.path);
            files.push((work_path(work, &path), attachment.content));
            paths.push(path);
        }
        if !paths.is_empty() {
            events.push(Event::FilesAttached {
                work: work.to_string(),
                to: file.to_string(),
                files: paths,
            });
        }
        self.record(&files, &events, message)
    }

    fn record(
        &self,
        files: &[(String, Vec<u8>)],
        events: &[Event],
        message: &str,
    ) -> Result<(), Refusal> {
        self.record_files(files, &[], events, message)
    }

    fn record_files(
        &self,
        files: &[(String, Vec<u8>)],
        removed: &[String],
        events: &[Event],
        message: &str,
    ) -> Result<(), Refusal> {
        let mut events = events.to_vec();
        if let Some(mut receipt) = self.receipt.take() {
            // the work or the harness that the command brought is known only here
            for event in &events {
                if let Event::WorkFiled { work: made, .. }
                | Event::HarnessAdded { harness: made, .. } = event
                {
                    receipt.target = Some(made.clone());
                }
            }
            events.insert(0, Event::CommandReceived(receipt));
        }
        Ok(self.store.record(files, removed, &events, message)?)
    }

    // Records the receipt of a command that was refused, found nothing to change or goes on beside other records.
    pub fn record_receipt(&self, receipt: Receipt) -> Result<(), Refusal> {
        let became = match receipt.failure {
            Some(_) => "refused",
            None if receipt.executing => "began",
            None => "changed nothing",
        };
        let message = format!("{} {became}", receipt.command);
        self.record(&[], &[Event::CommandReceived(receipt)], &message)
    }

    // Records what became of the backup that the command with this identity asked for: the time up to which it holds the
    // store, or why there is none.
    pub fn record_backup(
        &self,
        identity: &str,
        made: Result<String, CommandFailure>,
    ) -> Result<(), Refusal> {
        let ended = |failure| Event::CommandEnded {
            identity: identity.into(),
            failure,
        };
        match made {
            Ok(at) => {
                let events = [ended(None), Event::BackupMade { at }];
                self.record(&[], &events, "a backup was made")
            }
            Err(failure) => self.record(&[], &[ended(Some(failure))], "a backup failed"),
        }
    }
}

fn stop_message(work: &str, step: &str, visit: u32, reason: &StopReason) -> String {
    format!("{work} {step} visit {visit} stopped: {}", reason.id())
}

// The commits that a waiting parent takes next, those of its collected child work that walked to its end, each where it
// contains the one that the child work started from. None where there is no such child work or it committed nothing.
pub fn collection(state: &State, parent: &Work) -> Option<Bringing> {
    let child = state.to_collect(parent)?;
    let commits = child.written().into_iter();
    let commits = commits.map(|commit| {
        let start = child.starts.get(&commit.repository).cloned();
        (commit, start)
    });
    bringing(parent, child, commits.collect())
}

// The commits on which a collected child work goes on and which the files of its parent may be the only ones to hold:
// where it committed, its own, which the parent took if the store was restored to a time before that, and elsewhere its
// start, where the parent recorded that. A start that is one of the parent too stands in the mirror, and so does the head
// after a merge. They are asked for before each session, which costs little where the child work has them.
fn from_parent(state: &State, child: &Work) -> Option<Bringing> {
    let parent = child.parent.as_deref().filter(|_| child.uncollected)?;
    let parent = state.work(parent)?;
    let commits = child.starts.iter().filter_map(|(repository, start)| {
        let commit = child.commits.get(repository).unwrap_or(start);
        let asks = commit != start || parent.commits.get(repository) == Some(start);
        let commit = RecordedCommit {
            repository: repository.clone(),
            commit: commit.clone(),
        };
        asks.then_some((commit, None))
    });
    bringing(child, parent, commits.collect())
}

fn bringing(
    to: &Work,
    from: &Work,
    commits: Vec<(RecordedCommit, Option<String>)>,
) -> Option<Bringing> {
    (!commits.is_empty()).then(|| Bringing {
        work: to.id.clone(),
        filed_at: to.filed_at,
        from: from.id.clone(),
        from_filed_at: from.filed_at,
        commits,
    })
}

// The running visit of a step: the entry that began it and the answer files given in it, in order.
fn visit<'a>(moves: &'a [&'a Entry], step: &str) -> (Option<&'a Entry>, Vec<&'a str>) {
    // the sessions of a visit that did not finish began nothing
    fn finished<'a>(mut rest: &'a [&'a Entry]) -> &'a [&'a Entry] {
        while let [earlier @ .., Entry::Unfinished { .. }] = rest {
            rest = earlier;
        }
        rest
    }
    let mut rest = finished(moves);
    let mut answers = Vec::new();
    while let [earlier @ .., Entry::Step(run), Entry::Answer { file }] = rest
        && run.step == step
    {
        answers.push(file.as_str());
        rest = finished(earlier);
    }
    answers.reverse();
    // a stop and the retry that answered it began nothing: the visit began with what stopped, and the answers of the
    // one before stay in the files
    while let [
        earlier @ ..,
        Entry::Stop { .. }
        | Entry::Command {
            command: Command::Retry,
            ..
        },
    ]
    | [earlier @ .., Entry::Step(_), Entry::Answer { .. }] = rest
    {
        rest = finished(earlier);
    }
    (rest.last().copied(), answers)
}

// Whether the hosting is asked before the next session which open pull requests of the work were merged, since the owner
// may merge one by hand while the work stands at a consent or a stop. An operation right before the session asked
// already, but one of store format 1 may have left out a pull request that it found merged.
// shortcut: a merge by hand between two sessions of one visit, as while a question waits, is not seen, since the later
// one goes on in the clones of the one before, so a commit there stops the work; ask there too once an owner meets it.
// The same holds in a visit that an engine of store format 1 began, since that one never asked, and right behind an Open
// pull request of that format, which recorded a merged one as every other
pub fn asks_merges(work: &Work) -> bool {
    // the moves leave out a stop before the session, where the work may have stood since the operation
    let mut latest = work.history.iter().rev();
    let latest = latest.find(|entry| matches!(entry, Entry::Step(_) | Entry::Stop { .. }));
    let first = match work.moves().last() {
        Some(Entry::Step(run)) if asked_hosting(run) && !run.untold => {
            matches!(latest, Some(Entry::Stop { .. }))
        }
        Some(Entry::Unfinished { .. } | Entry::Answer { .. }) => false,
        _ => true,
    };
    let mut known = work.pull_requests.keys();
    first
        && work.session.is_none()
        && work.writes_to_several()
        && known.any(|repository| !work.closed.contains_key(repository))
}

// Whether the work stands at its step by the `retry` of an incomplete merge, also where a later stop was retried since.
fn remerges(work: &Work) -> bool {
    let moves = work.moves();
    let mut moves = &moves[..];
    while let [
        earlier @ ..,
        Entry::Stop { reason, .. },
        Entry::Command {
            command: Command::Retry,
            ..
        },
    ] = moves
    {
        if matches!(reason, StopReason::MergeIncomplete { .. }) {
            return true;
        }
        moves = earlier;
    }
    false
}

// Whether the run was one of an operation that read every pull request of the work. An Open pull request that did not
// pass asked the hosting for none.
fn asked_hosting(run: &StepRun) -> bool {
    run.session.is_none()
        && (run.step != Operation::OpenPullRequest.id()
            || matches!(run.verdict, Verdict::Passed { .. }))
}

// Whether the owner answered the stop at the closed pull request of the repository and no operation has found that one
// open since. One that ended its step has, and so has one whose checks gave no result. Another stop names those that
// its operation had found open; one of store format 1 does so for a refusal alone. The retry of an incomplete merge
// opens none again.
fn reopens(work: &Work, repository: &str) -> bool {
    let names = |names: &[String]| names.iter().any(|name| name == repository);
    let known = |entry: &Entry| match entry {
        Entry::Stop { reason, found, .. } => match reason {
            StopReason::PullRequestClosed { repository: closed } if closed == repository => {
                Some(true)
            }
            StopReason::ChecksWithoutResult { .. } | StopReason::MergeIncomplete { .. } => {
                Some(false)
            }
            StopReason::HostingRefused { open, .. } if names(open) => Some(false),
            _ => names(found).then_some(false),
        },
        Entry::Step(run) if asked_hosting(run) => Some(false),
        _ => None,
    };
    work.history.iter().rev().find_map(known).unwrap_or(false)
}

// The stop the work stands at, if it takes the command.
fn stop_that_takes(
    work: &Work,
    command: Command,
    code: &'static str,
) -> Result<StopReason, Refusal> {
    let Status::Stopped { step, reason } = &work.status else {
        return Err(stale(work, code, "work", "is not stopped"));
    };
    if !reason.takes().contains(&command) {
        let takes: Vec<&str> = reason.takes().iter().map(|taken| taken.id()).collect();
        return Err(Refusal::one(
            code,
            "work",
            format!(
                "work `{}` is stopped at {} and takes {}",
                work.id,
                work.flow.steps[*step].name,
                takes.join(", ")
            ),
        ));
    }
    Ok(reason.clone())
}

// The next remark of the owner among the files of the factory: of a consent, of a `back` or sent to the work.
fn remark_file(work: &Work, text: &str) -> (String, Vec<u8>) {
    let number = count(work, |entry| {
        matches!(
            entry,
            Entry::Remark { .. }
                | Entry::Consent {
                    remark: Some(_),
                    ..
                }
        )
    }) + 1;
    (
        format!("{FACTORY_PART}remarks/{number}.md"),
        format!("{text}\n").into_bytes(),
    )
}

// The place of what the owner attached to a file of the factory: of `factory/answers/1.md` it is
// `factory/attachments/answers/1/`.
fn attachments_of(file: &str) -> String {
    let name = file.strip_prefix(FACTORY_PART).unwrap_or(file);
    let name = name.strip_suffix(".md").unwrap_or(name);
    format!("{FACTORY_PART}attachments/{name}/")
}

// Every fault of the files the owner attached to one request, answer or remark.
fn attachment_problems(attached: &[FileEntry]) -> Vec<Problem> {
    let mut problems = Vec::new();
    let mut problem = |code, description| {
        problems.push(Problem {
            code,
            field: Some("attachments"),
            description,
        })
    };
    for (at, file) in attached.iter().enumerate() {
        let name = &file.path;
        // Git keeps no file named `.git`, in any case of its letters
        if !component(name) || name.eq_ignore_ascii_case(".git") {
            problem(
                "attachment-invalid",
                format!("`{}` is no name of an attachment", name.escape_debug()),
            );
        } else if attached[..at].iter().any(|earlier| earlier.path == *name) {
            problem(
                "attachment-invalid",
                format!("two attachments are named `{name}`"),
            );
        }
        if file.content.len() > ATTACHMENT_LIMIT {
            problem(
                "attachment-too-large",
                format!(
                    "the attachment `{}` holds more than the limit of {ATTACHMENT_LIMIT} bytes",
                    name.escape_debug()
                ),
            );
        }
    }
    problems
}

// The refusal of a command for which the work is in another state, which it tells: the work may have moved on since its
// owner saw it.
// shortcut: a command names no visit that it is meant for, so an answer to one question is taken by the next one where
// the work moved in between; take the visit from the client once an owner answers the wrong one
fn stale(work: &Work, code: &'static str, field: &'static str, is: &str) -> Refusal {
    let now = match work.status {
        // whether it runs there or waits, and for what, is not known here
        Status::Ready { step } => {
            format!("at {} {}", work.flow.steps[step].name, work.visit(step))
        }
        _ => work.precondition(),
    };
    Refusal::one(
        code,
        field,
        format!("work `{}` {is}; it is now {now}", work.id),
    )
}

// the step at which the work waits for the owner
fn waiting_step(work: &Work) -> Result<usize, Refusal> {
    let step = work.status.step().filter(|_| work.status.waits_for_owner());
    step.ok_or_else(|| stale(work, "not-waiting", "work", "does not wait for the owner"))
}

fn already_ended(work: &str) -> Refusal {
    Refusal::one("already-ended", "work", format!("work `{work}` has ended"))
}

fn running_step(work: &Work, request: &StepRequest) -> Result<usize, Refusal> {
    match work.status {
        Status::Ready { step }
            if work.flow.steps[step].name == request.step && work.visit(step) == request.visit =>
        {
            Ok(step)
        }
        _ => Err(Refusal::one(
            "stale-step",
            "step",
            format!("work `{}` is not running `{}`", request.work, request.step),
        )),
    }
}

// Every fault that refuses a flow at the filing of a work and at a change of its flow, with those of each flow that its
// steps name for child works: these run in the same project and on the harnesses of their parent.
fn flow_problems(
    state: &State,
    project: &Project,
    flow: &Flow,
    harness: Option<&str>,
    checking: Option<&str>,
) -> Vec<Problem> {
    let own = |flow: &Flow, child_flow: Option<&str>| {
        let mut problems = forbidden_operations(project, flow);
        problems.extend(unknown_skills(state, project.name(), flow, child_flow));
        if let Some(harness) = harness {
            let lacked = missing_capabilities(state, &flow.steps, harness, checking, child_flow);
            problems.extend(lacked);
        }
        problems
    };
    let mut found = own(flow, None);
    for step in &flow.steps {
        let Some(ChildWorks {
            flow: name,
            collected,
        }) = step.child_works()
        else {
            continue;
        };
        let Some(DefinedFlow { flow: named, .. }) = state.flow(project.name(), name) else {
            let project = project.name();
            found.push(Problem {
                code: "unknown-flow",
                field: Some("flow"),
                description: format!("no flow `{name}` for project `{project}`"),
            });
            continue;
        };
        let step = &step.name;
        found.extend(child_flow_problems(
            named,
            collected.then(|| format!("step `{step}` collects child works by")),
            format!("step `{step}` names for child works the"),
        ));
        found.extend(own(named, Some(name)));
    }
    // two steps may name one flow
    let mut problems = Vec::new();
    for problem in found {
        if !problems.contains(&problem) {
            problems.push(problem);
        }
    }
    problems
}

// Why no child work may run the flow: none lists child works itself, and one that is collected holds no operation.
// `collected`, where it is that, and `named` begin the sentence on each.
fn child_flow_problems(flow: &Flow, collected: Option<String>, named: String) -> Vec<Problem> {
    let problem = |code, description| Problem {
        code,
        field: Some("flow"),
        description,
    };
    let name = &flow.name;
    let mut problems = Vec::new();
    for step in &flow.steps {
        if let (Some(collected), StepKind::Operation(operation)) = (&collected, &step.kind) {
            let operation = operation.id();
            let told = format!("{collected} flow `{name}`, which holds `{operation}`");
            problems.push(problem("child-flow-operation", told));
        }
    }
    if flow.steps.iter().any(|step| step.child_works().is_some()) {
        let told = format!("{named} flow `{name}`, which lists child works itself");
        problems.push(problem("child-flow-children", told));
    }
    problems
}

// the same of a new flow for a work that is a child work
fn child_problems(state: &State, work: &Work, flow: &Flow) -> Vec<Problem> {
    let Some(parent) = work.parent.as_ref().and_then(|id| state.work(id)) else {
        return Vec::new();
    };
    let collected = listing(parent).is_some_and(|named| named.collected);
    let takes = format!("child work `{}` cannot take the", work.id);
    child_flow_problems(flow, collected.then(|| format!("collected {takes}")), takes)
}

// What the step at which the parent waits names for its child works. Each of them that has not ended comes from it.
fn listing(parent: &Work) -> Option<&ChildWorks> {
    let step = parent.flow.steps.get(parent.status.step()?)?;
    step.child_works()
}

// The text of each flow that the steps name for child works, once, as the project has it now.
fn child_flow_texts(state: &State, project: &str, flow: &Flow) -> Vec<String> {
    let mut texts = Vec::new();
    for named in flow.steps.iter().filter_map(Step::child_works) {
        if let Some(defined) = state.flow(project, &named.flow)
            && !texts.contains(&defined.text)
        {
            texts.push(defined.text.clone());
        }
    }
    texts
}

// A step in the description of a problem, with its flow where that is one for child works: it may have the name of a
// step of the work's own.
fn step_told(step: &Step, child_flow: Option<&str>) -> String {
    match child_flow {
        Some(flow) => format!("step `{}` of flow `{flow}`", step.name),
        None => format!("step `{}`", step.name),
    }
}

// Each capability a step requires that the harness it runs on lacks. A checking step runs on the checking harness, where
// there is one.
fn missing_capabilities(
    state: &State,
    steps: &[Step],
    harness: &str,
    checking: Option<&str>,
    child_flow: Option<&str>,
) -> Vec<Problem> {
    let harnesses = harness_descriptions(state);
    let mut problems = Vec::new();
    for step in steps {
        let StepKind::Session { requires, .. } = &step.kind else {
            continue;
        };
        let runs_on = checking.filter(|_| step.is_checking()).unwrap_or(harness);
        // a harness that does not exist is a problem of its own
        let Some(known) = harnesses.iter().find(|known| known.name == runs_on) else {
            continue;
        };
        for word in requires {
            if known.capabilities.iter().all(|has| has.id() != word) {
                problems.push(Problem {
                    code: "capability-missing",
                    field: Some("flow"),
                    description: format!(
                        "{} requires `{word}`, which the harness `{runs_on}` lacks",
                        step_told(step, child_flow)
                    ),
                });
            }
        }
    }
    problems
}

// The steps to which the flow can still lead a work that stands at this one: from it on, or from the earliest step a way
// back of those leads to.
// shortcut: `factory work back` sends a stopped work to a step before these too, and nothing checks what that step
// requires of the harness; check it in `back` once the owner decides so
fn remaining_steps(flow: &Flow, stands: usize) -> &[Step] {
    let mut first = stands;
    // a way back names an earlier step, so one look from the last step to the first follows each of them
    for (at, step) in flow.steps.iter().enumerate().rev() {
        if at >= first {
            first = first.min(step.back.unwrap_or(first));
        }
    }
    &flow.steps[first..]
}

// Each skill a step of the flow delivers that neither the project nor the owner's library holds.
fn unknown_skills(
    state: &State,
    project: &str,
    flow: &Flow,
    child_flow: Option<&str>,
) -> Vec<Problem> {
    let mut problems = Vec::new();
    for step in &flow.steps {
        for skill in step.delivered_skills() {
            if state.skill_level(project, skill).is_none() {
                problems.push(Problem {
                    code: "unknown-skill",
                    field: Some("flow"),
                    description: format!(
                        "{} names the skill `{skill}`, which project `{project}` does not know: add it with `factory skill add <directory>`",
                        step_told(step, child_flow)
                    ),
                });
            }
        }
    }
    problems
}

fn forbidden_operations(project: &Project, flow: &Flow) -> Vec<Problem> {
    let problem = |operation: &Operation| Problem {
        code: "operation-forbidden",
        field: Some("flow"),
        description: format!(
            "project `{}` forbids `{}`, which flow `{}` holds",
            project.name(),
            operation.id(),
            flow.name
        ),
    };
    project.forbidden_in(flow).iter().map(problem).collect()
}

fn count(work: &Work, wanted: impl Fn(&Entry) -> bool) -> usize {
    work.history.iter().filter(|entry| wanted(entry)).count()
}

// one plain path component with no control character
fn component(word: &str) -> bool {
    !["", ".", ".."].contains(&word) && !word.contains('/') && !word.contains(char::is_control)
}

// Whether Git takes the name for a branch, by the rules of `git check-ref-format --branch`, as the executor asks again
// before the name reaches its Git.
pub fn branch_name(name: &str) -> bool {
    let part = |part: &str| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock");
    name.split('/').all(part)
        && !name.starts_with('-')
        && !name.ends_with('.')
        && name != "HEAD"
        && !name.contains("..")
        && !name.contains("@{")
        && !name.contains(|letter: char| letter.is_control() || " ~^:?*[\\".contains(letter))
}

// The fault of a base that no repository can have, which would come back at every preparation of a work.
fn base_fault(base: &str) -> Option<String> {
    (!branch_name(base)).then(|| {
        let shown = base.escape_debug();
        format!("the base `{shown}` is no name that Git takes for a branch")
    })
}

// The fault of a repository beside another one of the work with the same address, where the work writes to both: its
// branch has one name everywhere. The hosting tells no case of the letters apart.
fn address_fault(held: &[WorkRepository], repository: &WorkRepository) -> Option<String> {
    let other = held.iter().find(|held| {
        held.name != repository.name
            && held.writable
            && repository.writable
            && held.address.eq_ignore_ascii_case(&repository.address)
    })?;
    Some(format!(
        "the repositories `{}` and `{}` have one address, `{}`, and a work writes to an address under one name alone",
        other.name, repository.name, repository.address
    ))
}

// Every fault of a new order of the repositories of a project, which names each of them once.
fn order_problems(data: &ProjectData, names: &[String]) -> Vec<Problem> {
    let known = |name: &String| data.repositories.iter().any(|kept| kept.name == *name);
    let faults = names.iter().enumerate().filter_map(|(at, name)| {
        match names[..at]
            .iter()
            .filter(|earlier| *earlier == name)
            .count()
        {
            0 if known(name) => None,
            0 => Some(format!("names `{name}`, which it does not have")),
            1 => Some(format!("names `{name}` twice")),
            // told already
            _ => None,
        }
    });
    let kept = data.repositories.iter().map(|kept| &kept.name);
    let left_out = kept.filter(|name| !names.contains(name));
    faults
        .chain(left_out.map(|name| format!("leaves out `{name}`")))
        .map(|fault| Problem {
            code: "order-incomplete",
            field: Some("repositories"),
            description: format!("the order of project `{}` {fault}", data.project),
        })
        .collect()
}

// Every fault of the data of a project at once, as the engine refuses them.
fn project_problems(data: &ProjectData) -> Vec<Problem> {
    let mut problems = Vec::new();
    let mut problem = |code, field, description: String| {
        problems.push(Problem {
            code,
            field: Some(field),
            description,
        })
    };
    // ASCII letters, digits, `.`, `_` and `-`, not `.` or `..`
    let part = |word: &str| {
        !word.is_empty()
            && word != "."
            && word != ".."
            && word
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    };
    if data.repositories.is_empty() {
        problem(
            "no-repository",
            "repositories",
            "a project needs a repository".into(),
        );
    }
    for (at, repository) in data.repositories.iter().enumerate() {
        if !component(&repository.name) {
            problem(
                "repository-invalid",
                "repositories",
                format!(
                    "the repository name `{}` is not one plain path component",
                    repository.name.escape_debug()
                ),
            );
        } else if data.repositories[..at]
            .iter()
            .any(|earlier| earlier.name == repository.name)
        {
            problem(
                "repository-twice",
                "repositories",
                format!("repository `{}` is named twice", repository.name),
            );
        }
        let valid = repository
            .address
            .strip_prefix("github:")
            .and_then(|slug| slug.split_once('/'))
            .is_some_and(|(owner, name)| part(owner) && part(name));
        if !valid {
            problem(
                "address-invalid",
                "repositories",
                format!(
                    "`{}` is no address of the form github:<owner>/<repository>",
                    repository.address
                ),
            );
        }
        if let Some(fault) = base_fault(&repository.base) {
            problem("base-invalid", "repositories", fault);
        }
    }
    for word in &data.forbidden {
        if Operation::from_id(word).is_none() {
            problem(
                "unknown-operation",
                "forbidden",
                format!("`{word}` is not an operation of the factory"),
            );
        }
    }
    for (at, entry) in data.toolchains.iter().enumerate() {
        let plain = |word: &str| part(word) && !word.starts_with('.');
        match entry.split_once('@') {
            Some((name, version)) if plain(name) && plain(version) => {
                if data.toolchains[..at]
                    .iter()
                    .any(|earlier| earlier.split_once('@').map(|(n, _)| n) == Some(name))
                {
                    problem(
                        "toolchain-invalid",
                        "toolchains",
                        format!("`{name}` is named twice"),
                    );
                }
            }
            _ => problem(
                "toolchain-invalid",
                "toolchains",
                format!("`{entry}` is no name@version"),
            ),
        }
    }
    for tool in &data.host_tools {
        if !component(tool) {
            problem(
                "host-tool-invalid",
                "host_tools",
                format!("`{}` is no file name of a program", tool.escape_default()),
            );
        }
    }
    problems
}

// The harness that `field` of a request names, with what is in force for it, or the problem of a name that is none.
pub fn known_harness(
    state: &State,
    field: &'static str,
    harness: &str,
) -> Result<sessions::Description, Problem> {
    harness_descriptions(state)
        .into_iter()
        .find(|known| known.name == harness)
        .ok_or_else(|| Problem {
            code: "unknown-harness",
            field: Some(field),
            description: format!("no harness `{harness}`"),
        })
}

// Every harness with what is in force for it, built in first, then those the owner added, in the order of their names.
pub fn harness_descriptions(state: &State) -> Vec<sessions::Description> {
    let mut described = sessions::built_in();
    described.extend(
        state
            .harnesses
            .values()
            .filter_map(|text| AcpConfiguration::read(text).ok())
            .map(|configuration| configuration.describe(false)),
    );
    for harness in &mut described {
        if let Some(limit) = state.session_limits.get(&harness.name) {
            harness.session_limit = *limit;
        }
        for ((of, class), entry) in &state.class_entries {
            if *of == harness.name {
                let entry = sessions::ClassEntry {
                    model: entry.model.clone(),
                    effort: entry.effort.clone(),
                };
                let models = harness.models.get_or_insert_default();
                models.insert(class.clone(), entry);
            }
        }
    }
    described
}

// The step a work is due at. A work whose session has no recorded end gets no second one.
fn due(work: &Work, skip: &[String]) -> Option<usize> {
    match work.status {
        Status::Ready { step } if work.session.is_none() && !skip.contains(&work.id) => Some(step),
        _ => None,
    }
}

// The work whose step starts next: of those that are due and wait for nothing, the one that became ready first.
fn next_work<'a>(
    state: &'a State,
    skip: &[String],
    taken: &[String],
    now: u64,
) -> Option<(&'a Work, usize)> {
    state
        .works
        .iter()
        .filter(|work| waits_for(state, work, skip, taken, now).is_none())
        .filter_map(|work| Some((work, due(work, skip)?)))
        .min_by_key(|(work, _)| work.ready_record)
}

// What a work waits for on the harness of the step it is due at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait<'a> {
    // the owner is to resume it, for this reason of its hold
    Harness {
        harness: &'a str,
        reason: &'a str,
    },
    // `resets_at` in seconds since the Unix epoch, where the harness named it
    Limit {
        harness: &'a str,
        resets_at: Option<u64>,
    },
    Place {
        harness: &'a str,
    },
}

// What the work waits for at `now`, in seconds since the Unix epoch, if it is due. A free place goes to the work that
// became ready first, so the works before it count like the places taken.
pub fn waits_for<'a>(
    state: &'a State,
    work: &'a Work,
    skip: &[String],
    taken: &[String],
    now: u64,
) -> Option<Wait<'a>> {
    let harness = work.harness_at(due(work, skip)?)?;
    // only the owner ends a hold, whatever else passes meanwhile
    if let Some(reason) = state.held.get(harness) {
        return Some(Wait::Harness { harness, reason });
    }
    // no free place helps while the harness is in its limit
    if let Some(limit) = state.limit(harness, now) {
        let resets_at = limit.resets_at;
        return Some(Wait::Limit { harness, resets_at });
    }
    let places = harness_descriptions(state)
        .iter()
        .find(|known| known.name == harness)?
        .session_limit;
    let taken = taken.iter().filter(|place| *place == harness).count();
    let before = state
        .works
        .iter()
        .filter(|other| other.ready_record < work.ready_record)
        .filter(|other| due(other, skip).and_then(|step| other.harness_at(step)) == Some(harness))
        .count();
    (taken + before >= places as usize).then_some(Wait::Place { harness })
}

pub fn known_project<'a>(state: &'a State, project: &str) -> Result<&'a Project, Refusal> {
    state.projects.get(project).ok_or_else(|| {
        Refusal::one(
            "unknown-project",
            "project",
            format!("no project `{project}`"),
        )
    })
}

fn known_work<'a>(state: &'a State, work: &str) -> Result<&'a Work, Refusal> {
    state
        .work(work)
        .ok_or_else(|| Refusal::one("unknown-work", "work", format!("no work `{work}`")))
}

// Why the visit of `step` began that followed a run which did not pass.
fn sent_back(run: &StepRun, step: &str) -> Option<String> {
    let Verdict::NotPassed { report } = &run.verdict else {
        return None;
    };
    let what = match run.step == step {
        true => "This step did not pass and the owner runs it again".to_string(),
        false => format!("The step {} did not pass and sent the work back", run.step),
    };
    // an operation that does not pass leaves nothing but reports, and a session names the one it wrote
    let files = run
        .files
        .iter()
        .filter(|file| file.starts_with(FACTORY_PART));
    let files: Vec<&str> = files.map(String::as_str).collect();
    let named = match files.split_last() {
        Some((last, others)) if !others.is_empty() => {
            format!("its reports are {} and {last}", others.join(", "))
        }
        _ => format!("its report is {report}"),
    };
    Some(format!("{what}; {named} in the work folder."))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use domain::{ListedRepository, ListedWork};

    use super::*;

    const FLOW: &str =
        "flow checked\nrounds 1\nsession Build class=standard\noperation wait-for-checks\n";
    // of child works; the stand-in harness lacks the word that it requires
    const FIX: &str = "flow fix\nrounds 1\nsession Build class=fast requires=token-usage\nsession Review class=strong back=Build\n";
    // a harness of the owner that runs one session at a time
    const SOLO: &str = r#"{"name": "solo", "title": "Solo", "program": "solo", "login": [],
        "session_limit": 1, "versions": ["1.0.0"]}"#;

    fn filed(work: &str, harness: &str) -> Event {
        Event::WorkFiled {
            work: work.into(),
            project: "bookshop".into(),
            flow: FLOW.into(),
            harness: harness.into(),
            checking_harness: None,
            earlier: None,
            repositories: Vec::new(),
            toolchains: Vec::new(),
            child_flows: Vec::new(),
            parent: None,
        }
    }

    fn build_ended(work: &str, verdict: Verdict) -> Event {
        step_ended(work, 0, verdict)
    }

    fn step_ended(work: &str, step: usize, verdict: Verdict) -> Event {
        Event::StepEnded {
            work: work.into(),
            step,
            verdict,
            files: Vec::new(),
            removed: Vec::new(),
            commits: Vec::new(),
            conflicts: Vec::new(),
            reviews: Vec::new(),
            pull_requests: Vec::new(),
            usage: None,
        }
    }

    #[test]
    fn an_operation_knows_each_commit_that_a_step_recorded_and_whether_the_work_pushed() {
        let names = ["api", "web"];
        let mut filing = filed("w1", "codex");
        if let Event::WorkFiled { repositories, .. } = &mut filing {
            *repositories = names
                .map(|name| WorkRepository {
                    name: name.into(),
                    writable: true,
                    address: format!("github:owner/{name}"),
                    base: "main".into(),
                })
                .into();
        }
        let commit = |repository: &str, commit: &str| RecordedCommit {
            repository: repository.into(),
            commit: commit.into(),
        };
        let started = |starts: Vec<RecordedCommit>| Event::SessionStarted {
            work: "w1".into(),
            step: 0,
            reason: StartReason::FirstRun,
            starts,
            merged: Vec::new(),
            heads: Vec::new(),
        };
        // a session that committed nothing hands the start commit back
        let built = |api: &str| {
            let mut ended = build_ended("w1", Verdict::Passed { report: None });
            if let Event::StepEnded { commits, .. } = &mut ended {
                *commits = vec![commit("api", api), commit("web", "base")];
            }
            ended
        };
        let events = [
            filing,
            started(vec![commit("api", "base"), commit("web", "base")]),
            built("one"),
            Event::StepStopped {
                work: "w1".into(),
                step: 1,
                reason: StopReason::NoWayBack,
                pull_requests: Vec::new(),
                pushed: vec!["api".into()],
            },
            Event::WorkSentBack {
                work: "w1".into(),
                to: 0,
                remark: "factory/remarks/1.md".into(),
            },
            started(Vec::new()),
            built("two"),
        ];
        let state = state(&events);
        let work = &state.works[0];
        let known: Vec<_> = work
            .repositories
            .iter()
            .map(|repository| StepRepository::of(work, repository))
            .map(|repository| (repository.recorded, repository.pushed))
            .collect();
        assert_eq!(
            known,
            [
                (vec!["one".to_string(), "two".into()], true),
                (vec![], false)
            ]
        );
    }

    // the state after these events, each a record of the same second
    fn state(events: &[Event]) -> State {
        let bookshop = Event::ProjectSet(ProjectData {
            project: "bookshop".into(),
            ..ProjectData::default()
        });
        let solo = Event::HarnessAdded {
            harness: "solo".into(),
            text: SOLO.into(),
        };
        let records = [&bookshop, &solo].into_iter().chain(events).enumerate();
        State::fold(records.map(|(record, event)| (record as u64, 0, event)))
    }

    // the end of a session of the Build of the work, cut by the limit of its harness
    fn cut(work: &str, resets_at: u64) -> Event {
        Event::StepUnfinished {
            work: work.into(),
            step: 0,
            reason: "the usage limit is reached".into(),
            known: true,
            usage: None,
            stop: None,
            cause: Some(Cause::Limit {
                resets_at: Some(resets_at),
            }),
            lost: false,
        }
    }

    // what each work waits for, and the work whose step starts next, with these places taken
    fn decided<'a>(
        state: &'a State,
        skip: &[&str],
        taken: &[&str],
        now: u64,
    ) -> (Vec<Option<Wait<'a>>>, Option<&'a str>) {
        let owned =
            |words: &[&str]| -> Vec<String> { words.iter().map(|word| word.to_string()).collect() };
        let (skip, taken) = (owned(skip), owned(taken));
        let waits = |work| waits_for(state, work, &skip, &taken, now);
        let next = next_work(state, &skip, &taken, now);
        (
            state.works.iter().map(waits).collect(),
            next.map(|(work, _)| work.id.as_str()),
        )
    }

    // a store that keeps the events, each record in the second of its number, and the files as they are now
    #[derive(Default)]
    struct Log(
        RefCell<Vec<(u64, u64, Event)>>,
        RefCell<BTreeMap<String, Vec<u8>>>,
    );

    impl Store for Log {
        fn records(&self) -> Result<Vec<(u64, u64, Event)>, String> {
            Ok(self.0.borrow().clone())
        }

        fn read(&self, path: &str) -> Result<Option<Vec<u8>>, String> {
            Ok(self.1.borrow().get(path).cloned())
        }

        fn read_at(&self, _: u64, _: &str) -> Result<Option<Vec<u8>>, String> {
            Ok(None)
        }

        fn list(&self, directory: &str) -> Result<Vec<String>, String> {
            let files = self.1.borrow();
            let directory = format!("{directory}/");
            let within = files
                .keys()
                .filter_map(|path| path.strip_prefix(&directory));
            Ok(within.map(String::from).collect())
        }

        fn record(
            &self,
            files: &[(String, Vec<u8>)],
            _: &[String],
            events: &[Event],
            _: &str,
        ) -> Result<(), String> {
            self.1.borrow_mut().extend(files.iter().cloned());
            let mut records = self.0.borrow_mut();
            let next = records.last().map_or(0, |(record, ..)| record + 1);
            records.extend(events.iter().map(|event| (next, next, event.clone())));
            Ok(())
        }
    }

    #[test]
    fn a_work_records_the_flows_its_steps_name_for_child_works_as_they_were_checked_with_it() {
        let flow = |name: &str, steps: &str| {
            format!("flow {name}\nrounds 1\nsession {steps} class=fast\n")
        };
        let factory = Factory::new(Log::default());
        let data = ProjectData {
            project: "bookshop".into(),
            ..ProjectData::default()
        };
        let known = Event::ProjectSet(data);
        factory.store.record(&[], &[], &[known], "").unwrap();
        let (fix, own_fix) = (flow("fix", "Build"), flow("fix", "Mend"));
        let (slice, plain) = (flow("slice", "Cut"), flow("plain", "Build"));
        let named = "flow named\nrounds 1\nsession Audit class=fast children=fix\nsession Split class=fast collected=slice\nsession Again class=fast children=fix\n";
        let other = "flow other\nrounds 1\nsession Split class=fast collected=slice\n";
        for text in [&fix, &slice, &plain, named, other] {
            factory.add_flow(None, text).unwrap();
        }
        let project = Some("bookshop");
        factory.add_flow(project, &own_fix).unwrap();
        let filing = Filing {
            project: "bookshop".into(),
            flow: Some("named".into()),
            harness: Some("stand-in".into()),
            earlier: None,
            repositories: Vec::new(),
            request: "Audit it.".into(),
            attachments: Vec::new(),
        };
        factory.file_work(filing).unwrap();
        let recorded = || {
            let state = factory.state().unwrap();
            let flows = state.works[0].child_flows.iter();
            flows.map(|named| named.text.clone()).collect::<Vec<_>>()
        };
        // the flow of the project before that of the owner, and one that two steps name once
        assert_eq!(recorded(), [own_fix.clone(), slice.clone()]);

        let mended = flow("fix", "Patch");
        factory.add_flow(project, &mended).unwrap();
        assert_eq!(recorded(), [own_fix, slice.clone()]);
        let asked = Verdict::Question {
            questions: Vec::new(),
        };
        let asks = [step_ended("w1", 0, asked)];
        factory.store.record(&[], &[], &asks, "").unwrap();
        factory.change_flow("w1", "named", Some("Again")).unwrap();
        assert_eq!(recorded(), [mended, slice.clone()]);

        for (flow, texts) in [("other", vec![slice]), ("plain", Vec::new())] {
            let asked = Verdict::Question {
                questions: Vec::new(),
            };
            let step = factory.state().unwrap().works[0].status.step().unwrap();
            let asks = [step_ended("w1", step, asked)];
            factory.store.record(&[], &[], &asks, "").unwrap();
            factory.change_flow("w1", flow, None).unwrap();
            assert_eq!(recorded(), texts, "{flow}");
        }
    }

    // the entry of a list with this request and these repositories, each with whether the child work is to write to it
    fn entry(request: &str, repositories: &[(&str, bool)]) -> ListedWork {
        let named = repositories
            .iter()
            .map(|(name, writable)| ListedRepository {
                name: name.to_string(),
                writable: *writable,
            });
        ListedWork {
            request: request.into(),
            repositories: named.collect(),
        }
    }

    // A project with two repositories and the work w1 in both, which reads `web` alone. Its second step ended with this
    // list of child works, which run the flow `fix`, and a consent stands behind it. The fix flow requires a word that
    // the stand-in harness lacks, and so does the second step. The first step names another flow for child works.
    fn at_the_consent_on(children: Vec<ListedWork>) -> Factory<Log> {
        let factory = Factory::new(Log::default());
        let repository = |name: &str, base: &str| ProjectRepository {
            name: name.into(),
            address: format!("github:example/{name}"),
            base: base.into(),
        };
        let data = ProjectData {
            project: "bookshop".into(),
            repositories: vec![repository("api", "main"), repository("web", "trunk")],
            toolchains: vec!["node@22.23.5".into()],
            harness: Some("codex".into()),
            checking_harness: Some("claude-code".into()),
            ..ProjectData::default()
        };
        let known = Event::ProjectSet(data);
        factory.store.record(&[], &[], &[known], "").unwrap();
        for text in [
            "flow slice\nrounds 1\nsession Cut class=fast\n",
            FIX,
            "flow audit\nrounds 1\nsession Split class=fast children=slice\nsession Audit class=strong requires=token-usage children=fix\nconsent Approve back=Audit\nsession Report class=fast\n",
        ] {
            factory.add_flow(None, text).unwrap();
        }
        let chosen = |name: &str, writable, base: Option<&str>| ChosenRepository {
            name: name.into(),
            writable,
            base: base.map(String::from),
        };
        let filing = Filing {
            project: "bookshop".into(),
            flow: Some("audit".into()),
            harness: None,
            earlier: None,
            repositories: vec![
                chosen("api", true, Some("release")),
                chosen("web", false, None),
            ],
            request: "Audit it.".into(),
            attachments: Vec::new(),
        };
        factory.file_work(filing).unwrap();
        let listed = [
            step_ended("w1", 0, Verdict::Passed { report: None }),
            step_ended("w1", 1, Verdict::ChildWorks { children }),
        ];
        factory.store.record(&[], &[], &listed, "").unwrap();
        factory
    }

    // records what w1 is owed now
    fn serve(factory: &Factory<impl Store>) {
        let state = factory.state().unwrap();
        let parent = state.owed_parents().next().unwrap();
        factory.serve_parent(&state, parent).unwrap();
    }

    #[test]
    fn a_child_work_inherits_what_its_parent_holds_and_nothing_of_the_project_of_the_moment() {
        let factory = at_the_consent_on(vec![
            entry("Fix the list.", &[]),
            entry("Fix the page.", &[("web", false), ("api", true)]),
            // the list is judged as it is handed over, so no list of a session holds this mode of `web`
            entry("Read the list.", &[("api", false), ("web", true)]),
        ]);
        for change in [
            ProjectChange::Repository(ProjectRepository {
                name: "api".into(),
                address: "github:example/moved".into(),
                base: "next".into(),
            }),
            ProjectChange::Toolchains(vec!["node@24.0.0".into()]),
            ProjectChange::Harness {
                harness: "stand-in".into(),
                checking: None,
            },
        ] {
            factory.change_project("bookshop", change).unwrap();
        }
        let mended = "flow fix\nrounds 1\nsession Mend class=fast\n";
        factory.add_flow(None, mended).unwrap();
        factory.consent("w1", true, None, Vec::new(), &[]).unwrap();
        for _ in 0..3 {
            serve(&factory);
        }

        let state = factory.state().unwrap();
        assert_eq!(state.fault, None);
        let api = |writable| ("api", "github:example/api", "release", writable);
        let web = ("web", "github:example/web", "trunk", false);
        let held = |work: &Work| -> Vec<(String, String, String, bool)> {
            let held = work.repositories.iter().cloned();
            held.map(|held| (held.name, held.address, held.base, held.writable))
                .collect()
        };
        for (id, repositories) in [
            ("w2", vec![api(true), web]),
            // in the order of its parent, which its operations follow, and not in that of the entry
            ("w3", vec![api(true), web]),
            ("w4", vec![api(false), web]),
        ] {
            let work = state.work(id).unwrap();
            let repositories: Vec<_> = repositories
                .into_iter()
                .map(|(name, address, base, writes)| {
                    (name.into(), address.into(), base.into(), writes)
                })
                .collect();
            assert_eq!(held(work), repositories, "{id}");
            assert_eq!(work.parent.as_deref(), Some("w1"));
            assert_eq!(work.project, "bookshop");
            assert_eq!(work.flow, Flow::parse(FIX).unwrap());
            assert_eq!(work.harness_at(0), Some("codex"));
            assert_eq!(work.harness_at(1), Some("claude-code"));
            assert_eq!(work.toolchains, ["node@22.23.5"]);
            assert_eq!((&work.earlier, &work.child_flows), (&None, &Vec::new()));
        }
        assert_eq!(state.works.len(), 4);
        assert!(state.owed_parents().next().is_none());

        for id in ["w2", "w3", "w4"] {
            factory.end(id).unwrap();
        }
        serve(&factory);
        let state = factory.state().unwrap();
        assert_eq!(state.works[0].status, Status::Ready { step: 3 });
    }

    // puts the file into the work folder, as the record of a step does
    fn leave(factory: &Factory<Log>, work: &str, path: &str, content: &str) {
        let file = (work_path(work, path), content.as_bytes().to_vec());
        factory.store.record(&[file], &[], &[], "").unwrap();
    }

    // each file with its text, as `<path>: <text>`
    fn texts(files: &[FileEntry]) -> Vec<String> {
        let text =
            |file: &FileEntry| format!("{}: {}", file.path, String::from_utf8_lossy(&file.content));
        files.iter().map(text).collect()
    }

    // the child work passes both steps of the flow `fix`, the last one with these pull requests
    fn walks(factory: &Factory<Log>, work: &str, pull_requests: Vec<RecordedPullRequest>) {
        let passed = Verdict::Passed { report: None };
        let mut last = step_ended(work, 1, passed.clone());
        if let Event::StepEnded {
            pull_requests: found,
            ..
        } = &mut last
        {
            *found = pull_requests;
        }
        let steps = [step_ended(work, 0, passed), last];
        factory.store.record(&[], &[], &steps, "").unwrap();
    }

    fn pull(repository: &str, number: u64) -> RecordedPullRequest {
        RecordedPullRequest {
            repository: repository.into(),
            number,
            url: format!("https://hosting/{repository}/pull/{number}"),
            merged: false,
            green: None,
        }
    }

    #[test]
    fn the_list_of_child_works_tells_how_each_one_of_every_list_ended_the_earlier_lists_first() {
        let factory = at_the_consent_on(vec![
            entry("Fix the list.\r\n\nBy noon.\n", &[]),
            entry("\n  Fix the page.", &[]),
        ]);
        let list = || {
            let read = factory.read_file("w1", CHILDREN_FILE, None, None).ok();
            read.map(|list| String::from_utf8(list).unwrap())
        };
        factory.consent("w1", true, None, Vec::new(), &[]).unwrap();
        serve(&factory);
        serve(&factory);
        // in the order of the repositories of the work
        walks(&factory, "w2", vec![pull("web", 3), pull("api", 7)]);
        let mut opened = step_ended("w3", 0, Verdict::Passed { report: None });
        if let Event::StepEnded { pull_requests, .. } = &mut opened {
            *pull_requests = vec![pull("api", 8)];
        }
        factory.store.record(&[], &[], &[opened], "").unwrap();
        factory.end("w3").unwrap();
        assert_eq!(list(), None, "the wait has not ended");
        serve(&factory);
        let first = "w2 finished: Fix the list.\n  api: https://hosting/api/pull/7\n  web: https://hosting/web/pull/3\nw3 cancelled: Fix the page.\n  api: https://hosting/api/pull/8\n";
        assert_eq!(list().as_deref(), Some(first));

        let report = "steps/report.md".to_string();
        let red = step_ended("w1", 3, Verdict::NotPassed { report });
        factory.store.record(&[], &[], &[red], "").unwrap();
        factory.back("w1", "Audit", "Again.", Vec::new()).unwrap();
        let children = vec![entry("Fix the mail.", &[])];
        let listed = step_ended("w1", 1, Verdict::ChildWorks { children });
        factory.store.record(&[], &[], &[listed], "").unwrap();
        factory.consent("w1", true, None, Vec::new(), &[]).unwrap();
        serve(&factory);
        walks(&factory, "w4", Vec::new());
        assert_eq!(list().as_deref(), Some(first), "until the next wait ends");
        serve(&factory);
        assert_eq!(list(), Some(format!("{first}w4 finished: Fix the mail.\n")));
        let state = factory.state().unwrap();
        assert_eq!(state.fault, None);
        // and the next session gets the folder of each one that the list names
        let request = factory.request(&state, &state.works[0], 3).unwrap();
        assert_eq!(
            texts(&request.children),
            [
                "w2/factory/request.md: Fix the list.\r\n\nBy noon.\n",
                "w3/factory/request.md: \n  Fix the page.",
                "w4/factory/request.md: Fix the mail.",
            ]
        );
    }

    #[test]
    fn a_session_gets_the_folder_of_its_parent_and_of_its_child_works_as_they_are_at_its_start() {
        let list = vec![entry("Fix the list.", &[]), entry("Fix the page.", &[])];
        let factory = at_the_consent_on(list);
        leave(&factory, "w1", REQUEST_FILE, "Audit it.");
        leave(&factory, "w1", "steps/audit.md", "It is slow.");
        factory.consent("w1", true, None, Vec::new(), &[]).unwrap();
        serve(&factory);
        serve(&factory);
        let request = |work: &str| {
            let state = factory.state().unwrap();
            let work = state.work(work).unwrap();
            let step = work.status.step().unwrap();
            factory.request(&state, work, step).unwrap()
        };
        let mut folder = vec![
            "factory/request.md: Audit it.",
            "steps/audit.md: It is slow.",
        ];
        let prepared = request("w2");
        assert_eq!(texts(&prepared.parent), folder);
        assert_eq!(prepared.children, []);

        // the owner sends the parent a remark while the session of its child work is prepared
        factory.remark("w1", "Mind the page.", Vec::new()).unwrap();
        let started = factory
            .record_start(&prepared, &Learned::default(), 0)
            .unwrap();
        folder.insert(0, "factory/remarks/1.md: Mind the page.\n");
        assert_eq!(texts(&started.parent), folder);
        assert_eq!(
            texts(&started.folder),
            ["factory/request.md: Fix the list."]
        );

        leave(&factory, "w2", "steps/fix.md", "It is fast.");
        walks(&factory, "w2", Vec::new());
        factory.end("w3").unwrap();
        serve(&factory);
        let report = request("w1");
        assert_eq!(report.step, "Report");
        assert_eq!(
            texts(&report.children),
            [
                "w2/factory/request.md: Fix the list.",
                "w2/steps/fix.md: It is fast.",
                "w3/factory/request.md: Fix the page.",
            ]
        );
        assert_eq!(report.parent, []);
        let own = texts(&report.folder);
        let told = "factory/children.md: w2 finished: Fix the list.\nw3 cancelled: Fix the page.\n";
        assert_eq!(own[0], told);
    }

    #[test]
    fn an_operation_and_a_work_with_no_parent_and_no_child_works_get_no_folder_of_those() {
        let factory = at_the_consent_on(vec![entry("Fix the list.", &[])]);
        leave(&factory, "w1", REQUEST_FILE, "Audit it.");
        let request = |work: &str, step| {
            let state = factory.state().unwrap();
            let request = factory.request(&state, state.work(work).unwrap(), step);
            let request = request.unwrap();
            (request.parent, request.children)
        };
        let none = (Vec::new(), Vec::new());
        assert_eq!(request("w1", 1), none);
        factory.consent("w1", true, None, Vec::new(), &[]).unwrap();
        serve(&factory);
        assert_ne!(request("w2", 0), none);
        // it is asked again at every poll, and reads neither
        let questions = Vec::new();
        let asks = step_ended("w2", 0, Verdict::Question { questions });
        factory.store.record(&[], &[], &[asks], "").unwrap();
        factory.add_flow(None, FLOW).unwrap();
        let operation = Some("wait-for-checks");
        factory.change_flow("w2", "checked", operation).unwrap();
        assert_eq!(request("w2", 1), none);
        factory.end("w2").unwrap();
        serve(&factory);
        assert_ne!(request("w1", 3), none);
        let report = "steps/report.md".to_string();
        let red = step_ended("w1", 3, Verdict::NotPassed { report });
        factory.store.record(&[], &[], &[red], "").unwrap();
        factory.change_flow("w1", "checked", operation).unwrap();
        assert_eq!(request("w1", 1), none);
    }

    #[test]
    fn the_end_of_a_parent_ends_each_child_work_that_has_not_ended_in_the_one_record() {
        let requests = ["One.", "Two.", "Three.", "Four."];
        let factory = at_the_consent_on(requests.map(|request| entry(request, &[])).to_vec());
        factory.consent("w1", true, None, Vec::new(), &[]).unwrap();
        for _ in 0..3 {
            serve(&factory);
        }
        walks(&factory, "w2", vec![pull("api", 7)]);
        let questions = Vec::new();
        let asks = step_ended("w3", 0, Verdict::Question { questions });
        factory.store.record(&[], &[], &[asks], "").unwrap();
        let before = factory.state().unwrap();

        assert_eq!(factory.end("w1").unwrap(), ["w1", "w3", "w4"]);
        let state = factory.state().unwrap();
        assert_eq!((state.record, &state.fault), (before.record + 1, &None));
        let by_owner = |work: &Work| {
            (
                work.id.clone(),
                work.status == Status::Ended { by_owner: true },
            )
        };
        let ended: Vec<_> = state.works.iter().map(by_owner).collect();
        let told = [("w1", true), ("w2", false), ("w3", true), ("w4", true)];
        assert_eq!(ended, told.map(|(work, by_owner)| (work.into(), by_owner)));
        assert_eq!(state.works[1], before.works[1], "it stays as it ended");
        let list = factory.read_file("w1", CHILDREN_FILE, None, None).unwrap();
        let told = "w2 finished: One.\n  api: https://hosting/api/pull/7\nw3 cancelled: Two.\nw4 cancelled: Three.\n";
        assert_eq!(String::from_utf8(list).unwrap(), told);
        assert!(state.owed_parents().next().is_none(), "Four. is no work");

        // a work with no child works ends alone and gets no list of them
        let factory = at_the_consent_on(Vec::new());
        assert_eq!(factory.end("w1").unwrap(), ["w1"]);
        assert!(factory.read_file("w1", CHILDREN_FILE, None, None).is_err());
    }

    #[test]
    fn a_child_work_takes_no_flow_that_lists_child_works_and_a_collected_one_none_with_an_operation()
     {
        let factory = at_the_consent_on(vec![entry("Fix the list.", &[])]);
        factory.consent("w1", true, None, Vec::new(), &[]).unwrap();
        serve(&factory);
        let questions = Vec::new();
        let asks = step_ended("w2", 0, Verdict::Question { questions });
        factory.store.record(&[], &[], &[asks], "").unwrap();
        factory.add_flow(None, FLOW).unwrap();
        let told = |refused: Result<(), Refusal>| match refused {
            Err(Refusal::Problems(problems)) => problems
                .into_iter()
                .map(|problem| (problem.code, problem.field, problem.description))
                .collect::<Vec<_>>(),
            other => panic!("{other:?}"),
        };
        let lists = "child work `w2` cannot take the flow `audit`, which lists child works itself";
        let lists = ("child-flow-children", Some("flow"), lists.to_string());
        assert_eq!(
            told(factory.change_flow("w2", "audit", None)),
            std::slice::from_ref(&lists)
        );

        // as a child work of a step that collects them stands
        let mut state = factory.state().unwrap();
        for step in &mut state.works[0].flow.steps {
            if let StepKind::Session {
                child_works: Some(named),
                ..
            } = &mut step.kind
            {
                named.collected = true;
            }
        }
        let refused = |flow: &str| {
            let flow = &state.flow("bookshop", flow).unwrap().flow;
            told(Err(Refusal::Problems(child_problems(
                &state,
                &state.works[1],
                flow,
            ))))
        };
        let holds = "collected child work `w2` cannot take the flow `checked`, which holds `wait-for-checks`";
        let holds = ("child-flow-operation", Some("flow"), holds.to_string());
        assert_eq!(refused("checked"), [holds]);
        assert_eq!(refused("audit"), [lists]);
        assert_eq!(refused("fix"), []);

        factory.change_flow("w2", "checked", None).unwrap();
        let state = factory.state().unwrap();
        assert_eq!(state.works[1].flow.name, "checked", "it stands alone");
    }

    #[test]
    fn the_receipt_of_the_consent_that_starts_child_works_names_their_parent() {
        let factory = at_the_consent_on(vec![entry("Fix the list.", &[])]);
        let receipt = Receipt {
            identity: "0".repeat(32),
            authority: "owner".into(),
            command: "consent".into(),
            target: Some("w1".into()),
            precondition: "waiting-consent Approve 1".into(),
            digest: "0".repeat(64),
            executing: false,
            failure: None,
        };
        factory.receipt.replace(Some(receipt.clone()));
        factory.consent("w1", true, None, Vec::new(), &[]).unwrap();
        serve(&factory);
        let state = factory.state().unwrap();
        assert_eq!(state.works.len(), 2);
        let kept: Vec<_> = state.receipts.values().map(|(_, kept)| kept).collect();
        assert_eq!(kept, [&receipt]);
    }

    #[test]
    fn a_restore_stops_a_parent_that_would_file_or_go_on_by_itself_and_its_retry_files_each_entry_once()
     {
        let factory = at_the_consent_on(vec![entry("One.", &[]), entry("Two.", &[])]);
        factory.consent("w1", true, None, Vec::new(), &[]).unwrap();
        serve(&factory);
        let restore = || factory.record_restore(9, "/copy.tar", 0).unwrap();
        let statuses = || -> Vec<Status> {
            let state = factory.state().unwrap();
            assert_eq!(state.fault, None);
            let works = state.works.iter();
            works.map(|work| work.status.clone()).collect()
        };
        let owes = || factory.state().unwrap().owed_parents().count();
        let stopped = |step| Status::Stopped {
            step,
            reason: StopReason::Restored,
        };
        let waits = Status::WaitingChildren { step: 1 };

        // the second entry is no work in the backup
        restore();
        assert_eq!(statuses(), [stopped(1), stopped(0)]);
        assert_eq!(owes(), 0);
        let refused = factory.change_flow("w1", "slice", None).unwrap_err();
        assert_eq!(
            refused,
            Refusal::one(
                "not-waiting",
                "work",
                "work `w1` keeps its flow until its child works have ended and their commits are collected; it is now stopped Audit 1".into()
            )
        );
        // which it refuses while it waits, though the child works to come get it
        factory.give_repository("w1", "web", true).unwrap();
        factory.retry("w1", None).unwrap();
        assert_eq!(statuses(), [waits.clone(), stopped(0)]);
        serve(&factory);
        assert_eq!(owes(), 0);
        let requests = ["w2", "w3"].map(|work| {
            let read = factory.read_file(work, REQUEST_FILE, None, None).unwrap();
            String::from_utf8(read).unwrap()
        });
        assert_eq!(requests, ["One.", "Two."]);
        assert_eq!(factory.state().unwrap().works.len(), 3);
        assert!(!held(&factory, "w2").contains(&("web".into(), true)));
        assert!(held(&factory, "w3").contains(&("web".into(), true)));

        // a parent whose child works are all there waits for those that are open, and asks the owner nothing
        restore();
        assert_eq!(statuses(), [waits.clone(), stopped(0), stopped(0)]);

        // once they have ended it would go on
        factory.end("w2").unwrap();
        factory.end("w3").unwrap();
        restore();
        assert_eq!(statuses()[0], stopped(1));
        // it takes a harness that the steps ahead run on, as while it waits
        factory.change_harness("w1", "stand-in", false).unwrap();
        factory.retry("w1", None).unwrap();
        assert_eq!(statuses()[0], waits);
        serve(&factory);
        assert_eq!(statuses()[0], Status::Ready { step: 3 });

        // the owner gives it another flow there, as at every stop, and no child work comes any more
        let factory = at_the_consent_on(vec![entry("One.", &[]), entry("Two.", &[])]);
        factory.consent("w1", true, None, Vec::new(), &[]).unwrap();
        serve(&factory);
        factory.end("w2").unwrap();
        factory.record_restore(9, "/copy.tar", 0).unwrap();
        factory.change_flow("w1", "slice", None).unwrap();
        let state = factory.state().unwrap();
        assert_eq!(state.fault, None);
        assert!(state.owed_parents().next().is_none(), "Two. is no work");
        assert_eq!(state.works[0].status, Status::Ready { step: 0 });
        let list = factory.read_file("w1", CHILDREN_FILE, None, None).unwrap();
        assert_eq!(String::from_utf8(list).unwrap(), "w2 cancelled: One.\n");

        // the owner ends it at the stop, and its folder tells how its child works ended
        let factory = at_the_consent_on(vec![entry("One.", &[]), entry("Two.", &[])]);
        factory.consent("w1", true, None, Vec::new(), &[]).unwrap();
        serve(&factory);
        factory.record_restore(9, "/copy.tar", 0).unwrap();
        assert_eq!(factory.end("w1").unwrap(), ["w1", "w2"]);
        let list = factory.read_file("w1", CHILDREN_FILE, None, None).unwrap();
        assert_eq!(String::from_utf8(list).unwrap(), "w2 cancelled: One.\n");
    }

    #[test]
    fn a_work_past_its_list_takes_a_harness_that_its_list_and_the_child_works_do_not_run_on() {
        let factory = at_the_consent_on(vec![entry("Fix the list.", &[])]);
        let refused = |factory: &Factory<Log>| match factory.change_harness("w1", "stand-in", false)
        {
            Err(Refusal::Problems(problems)) => problems.len(),
            other => panic!("{other:?}"),
        };
        factory.consent("w1", true, None, Vec::new(), &[]).unwrap();
        // the entry becomes a work on the harness its parent has then
        assert_eq!(refused(&factory), 2);
        serve(&factory);
        factory.change_harness("w1", "stand-in", false).unwrap();
        let state = factory.state().unwrap();
        let harnesses: Vec<_> = state.works.iter().map(|work| &*work.harness).collect();
        assert_eq!(harnesses, ["stand-in", "codex"]);
    }

    #[test]
    fn a_branch_has_a_name_that_git_takes() {
        // as `git check-ref-format --branch` says of each
        for name in [
            "main",
            "release/1.0+build",
            "fix#12",
            "release@2",
            "główna",
            "@",
            "a./-b",
            "refs/heads/HEAD",
            "a\"'`$(b);{c}|<d>&%2e!,=]",
        ] {
            assert!(branch_name(name), "{name:?}");
        }
        for name in [
            "", "HEAD", "-f", "/a", "a/", "a//b", "a/.b", "a..b", "a.", "a.lock", "a.lock/b",
            "a@{1}", "a b", "main ", "a\tb", "a\u{7f}b", "a~1", "a^", "a:b", "a?", "a*", "a[",
            "a\\b",
        ] {
            assert!(!branch_name(name), "{name:?}");
        }
    }

    #[test]
    fn a_step_that_requires_all_seven_words_is_told_each_capability_its_harness_lacks() {
        use sessions::Capability::*;
        let seven = [
            ModelChoice,
            LiveQuestion,
            Remark,
            TokenUsage,
            LimitState,
            EndReason,
            SkillDiscovery,
        ];
        let words = seven.map(|capability| capability.id());
        assert_eq!(words, domain::CAPABILITIES);

        let state = state(&[]);
        // the check goes on past a step that is no session step
        let flow = format!(
            "flow f\nrounds 1\noperation merge\nsession Build class=fast requires={}\n",
            words.join(",")
        );
        let steps = Flow::parse(&flow).unwrap().steps;
        let lacked: Vec<_> = harness_descriptions(&state)
            .iter()
            .map(|harness| {
                let problems = missing_capabilities(&state, &steps, &harness.name, None, None);
                let word =
                    |problem: &Problem| problem.description.split('`').nth(3).map(str::to_string);
                let words: Vec<_> = problems.iter().filter_map(word).collect();
                format!("{}: {}", harness.name, words.join(" "))
            })
            .collect();
        assert_eq!(
            lacked,
            [
                "claude-code: end-reason",
                "codex: end-reason",
                "opencode: end-reason limit-state token-usage",
                "antigravity: end-reason limit-state token-usage",
                "stand-in: end-reason limit-state live-question model-choice skill-discovery token-usage",
                "solo: end-reason limit-state live-question model-choice skill-discovery token-usage",
            ]
        );
    }

    #[test]
    fn the_remaining_steps_begin_where_a_way_back_of_one_of_them_leads() {
        let flow = "flow f
rounds 1
session Plan class=strong
session Draft class=fast
session Build class=standard back=Draft
consent Approve back=Build
session Publish class=fast
operation open-pull-request back=Publish
";
        let flow = Flow::parse(flow).unwrap();
        let first = |stands| remaining_steps(&flow, stands)[0].name.as_str();
        assert_eq!(
            [0, 1, 2, 3, 4, 5].map(first),
            // Approve goes back to Build, and Build to Draft
            ["Plan", "Draft", "Draft", "Draft", "Publish", "Publish"]
        );
        assert_eq!(remaining_steps(&flow, 5).len(), 2);
    }

    #[test]
    fn a_step_names_the_classes_of_a_class_table() {
        assert_eq!(CLASSES, sessions::CLASSES);
    }

    #[test]
    fn works_with_no_free_place_wait_and_the_one_that_became_ready_first_starts_first() {
        let asked = Verdict::Question {
            questions: Vec::new(),
        };
        let state = state(&[
            filed("w1", "solo"),
            build_ended("w1", asked),
            filed("w2", "solo"),
            Event::QuestionAnswered {
                work: "w1".into(),
                file: "factory/answers/1.md".into(),
            },
        ]);
        let solo = Some(Wait::Place { harness: "solo" });
        assert_eq!(decided(&state, &[], &["solo"], 0), (vec![solo, solo], None));
        // w1 was filed first and answered last: the one free place goes to w2
        assert_eq!(decided(&state, &[], &[], 0), (vec![solo, None], Some("w2")));
        // w2 comes back later, so nothing is before w1
        assert_eq!(
            decided(&state, &["w2"], &[], 0),
            (vec![None, None], Some("w1"))
        );
    }

    #[test]
    fn an_operation_needs_no_place_and_each_harness_has_places_of_its_own() {
        let passed = Verdict::Passed { report: None };
        let state = state(&[
            filed("w1", "solo"),
            filed("w2", "solo"),
            build_ended("w2", passed),
            filed("w3", "codex"),
        ]);
        let [solo, codex] = ["solo", "codex"].map(|harness| Some(Wait::Place { harness }));
        assert_eq!(
            decided(&state, &[], &["solo", "codex", "codex"], 0),
            (vec![solo, None, None], Some("w2"))
        );
        assert_eq!(
            decided(&state, &["w2"], &["solo", "codex", "codex"], 0),
            (vec![solo, None, None], Some("w3"))
        );
        assert_eq!(
            decided(&state, &["w2"], &["solo", "codex", "codex", "codex"], 0),
            (vec![solo, None, codex], None)
        );
    }

    #[test]
    fn the_session_limit_the_owner_set_holds_in_place_of_that_of_the_configuration() {
        let set = |limit| Event::HarnessLimitSet {
            harness: "solo".into(),
            limit,
        };
        let limits = |state: &State| {
            let mut described = harness_descriptions(state).into_iter();
            let solo = described.find(|harness| harness.name == "solo").unwrap();
            (solo.session_limit, solo.session_limit_default)
        };
        let solo = Some(Wait::Place { harness: "solo" });
        let mut events = vec![filed("w1", "solo"), filed("w2", "solo"), set(Some(2))];
        let raised = state(&events);
        assert_eq!(limits(&raised), (2, 1));
        assert_eq!(
            decided(&raised, &[], &["solo"], 0),
            (vec![None, solo], Some("w1"))
        );
        events.push(set(None));
        let returned = state(&events);
        assert_eq!(limits(&returned), (1, 1));
        assert_eq!(
            decided(&returned, &[], &["solo"], 0),
            (vec![solo, solo], None)
        );
    }

    #[test]
    fn a_limited_harness_holds_every_session_on_it_and_nothing_else() {
        let passed = Verdict::Passed { report: None };
        let state = state(&[
            filed("w1", "solo"),
            filed("w2", "solo"),
            filed("w3", "codex"),
            filed("w4", "solo"),
            build_ended("w4", passed),
            cut("w1", 100),
        ]);
        let limit = Some(Wait::Limit {
            harness: "solo",
            resets_at: Some(100),
        });
        // a free place helps neither w1 nor w2, and a place that is taken is not what they wait for
        for taken in [&[][..], &["solo"]] {
            assert_eq!(
                decided(&state, &[], taken, 100),
                (vec![limit, limit, None, None], Some("w3"))
            );
            // the session of w2 runs on, and so does that of w3
            assert_eq!(
                decided(&state, &["w2", "w3"], taken, 100),
                (vec![limit, None, None, None], Some("w4"))
            );
            assert_eq!(decided(&state, &["w3", "w4"], taken, 100).1, None);
        }
        // the limit has passed: the one place goes to the work that became ready first
        let place = Some(Wait::Place { harness: "solo" });
        assert_eq!(
            decided(&state, &["w3", "w4"], &[], 101),
            (vec![None, place, None, None], Some("w1"))
        );
    }

    #[test]
    fn a_held_harness_holds_every_session_on_it_ahead_of_its_limit_and_of_a_place() {
        let passed = Verdict::Passed { report: None };
        let harness = || "solo".to_string();
        let mut events = vec![
            filed("w1", "solo"),
            filed("w2", "solo"),
            filed("w3", "codex"),
            filed("w4", "solo"),
            build_ended("w4", passed),
            cut("w1", 100),
            Event::HarnessHeld {
                harness: harness(),
                reason: "log in".into(),
            },
        ];
        let held = state(&events);
        let hold = Some(Wait::Harness {
            harness: "solo",
            reason: "log in",
        });
        for taken in [&[][..], &["solo"]] {
            // within the limit of solo, once it has passed, and however long after: no hold passes by itself
            for now in [100, 101, u64::MAX] {
                assert_eq!(
                    decided(&held, &[], taken, now),
                    (vec![hold, hold, None, None], Some("w3"))
                );
                assert_eq!(decided(&held, &["w3"], taken, now).1, Some("w4"));
                assert_eq!(decided(&held, &["w3", "w4"], taken, now).1, None);
            }
        }
        // the owner resumes solo within its limit, which holds on
        events.push(Event::HarnessResumed { harness: harness() });
        let limit = Some(Wait::Limit {
            harness: "solo",
            resets_at: Some(100),
        });
        assert_eq!(
            decided(&state(&events), &[], &[], 100),
            (vec![limit, limit, None, None], Some("w3"))
        );
    }

    #[test]
    fn the_answer_at_a_closed_pull_request_opens_it_again_until_an_operation_is_past_it() {
        const HOSTED: &str = "flow hosted
rounds 3
session Build class=standard
operation open-pull-request back=Build
operation wait-for-checks back=Build
operation merge back=Build
";
        let [work, cause] = ["w1", "no"].map(|text| move || text.to_string());
        // what the word says happens at the step the work stands at
        let events = |word: &str, step: usize| {
            // the word names after `:` the repositories whose pull request the operation had found open
            let (word, found) = word.split_once(':').unwrap_or((word, ""));
            let found = found.split(',').filter(|name| !name.is_empty());
            let found = found.map(|name| RecordedPullRequest {
                repository: name.into(),
                number: 7,
                url: String::new(),
                merged: false,
                green: None,
            });
            let found: Vec<_> = found.collect();
            let stopped = |reason| Event::StepStopped {
                work: work(),
                step,
                reason,
                pull_requests: found.clone(),
                pushed: Vec::new(),
            };
            let ended = |verdict| {
                let session = Event::SessionStarted {
                    work: work(),
                    step,
                    reason: StartReason::FirstRun,
                    starts: Vec::new(),
                    merged: Vec::new(),
                    heads: Vec::new(),
                };
                let sessions = (step == 0).then_some(session).into_iter();
                sessions.chain([step_ended("w1", step, verdict)]).collect()
            };
            match word {
                "passed" => ended(Verdict::Passed { report: None }),
                "not-passed" => ended(Verdict::NotPassed {
                    report: "factory/report.md".into(),
                }),
                "closed" | "closed-web" => {
                    let repository = word.strip_prefix("closed-").unwrap_or("api").into();
                    vec![stopped(StopReason::PullRequestClosed { repository })]
                }
                "refused" | "refused-api" | "refused-web" => {
                    let open = word.strip_prefix("refused-").map(str::to_string);
                    vec![stopped(StopReason::HostingRefused {
                        cause: cause(),
                        open: open.into_iter().collect(),
                    })]
                }
                "no-result" => vec![stopped(StopReason::ChecksWithoutResult { cause: cause() })],
                "incomplete" => vec![stopped(StopReason::MergeIncomplete {
                    repository: "web".into(),
                    cause: cause(),
                })],
                "retry" => vec![Event::WorkRetried {
                    work: work(),
                    rounds: None,
                    limit: None,
                }],
                _ => vec![Event::WorkSentBack {
                    work: work(),
                    to: 0,
                    remark: "factory/remarks/1.md".into(),
                }],
            }
        };
        for (story, reopened) in [
            ("closed retry", true),
            ("closed retry refused retry", true),
            ("closed retry refused retry refused retry", true),
            ("closed back passed", true),
            // Open pull request found no description, so it has asked the hosting for nothing
            ("closed back passed not-passed passed", true),
            ("closed back passed passed", false),
            ("closed retry not-passed passed", false),
            ("closed retry no-result retry", false),
            ("closed retry passed refused retry", false),
            // refused only after the operation had found the pull request of api open, or that of web alone
            ("closed retry refused-api retry", false),
            ("closed retry refused-api retry refused retry", false),
            ("closed retry refused-web retry", true),
            ("closed retry refused-api retry closed retry", true),
            // Merge finds it closed
            ("passed closed retry incomplete retry", false),
            // the owner closed both, and the retry opens the one that the stop named
            ("closed-web retry", false),
            ("closed-web retry closed:web retry", true),
            // the retry opened that of api, and the owner may have closed it again since
            ("closed retry closed-web:api retry", false),
            // the operation stopped before it came to that of api, whose stop is answered
            ("closed retry closed-web retry", true),
            ("closed retry refused:api retry", false),
        ] {
            let mut filing = filed("w1", "codex");
            if let Event::WorkFiled { flow, .. } = &mut filing {
                *flow = HOSTED.into();
            }
            let mut told = vec![filing];
            // Build and Open pull request pass first
            for word in ["passed", "passed"].into_iter().chain(story.split(' ')) {
                let step = state(&told).works[0].status.step().unwrap();
                told.extend(events(word, step));
            }
            assert_eq!(reopens(&state(&told).works[0], "api"), reopened, "{story}");
        }
    }

    // a store that holds its events in memory and no file
    #[derive(Default)]
    struct Memory(RefCell<Vec<Event>>);

    impl Store for Memory {
        fn records(&self) -> Result<Vec<(u64, u64, Event)>, String> {
            let events = self.0.borrow().clone().into_iter().enumerate();
            Ok(events.map(|(at, event)| (at as u64, 0, event)).collect())
        }

        fn read(&self, _: &str) -> Result<Option<Vec<u8>>, String> {
            Ok(None)
        }

        fn read_at(&self, _: u64, _: &str) -> Result<Option<Vec<u8>>, String> {
            Ok(None)
        }

        fn list(&self, _: &str) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }

        fn record(
            &self,
            _: &[(String, Vec<u8>)],
            _: &[String],
            events: &[Event],
            _: &str,
        ) -> Result<(), String> {
            self.0.borrow_mut().extend_from_slice(events);
            Ok(())
        }
    }

    // a factory with the project `bookshop` of these repositories, each with its address
    fn bookshop(repositories: &[(&str, &str)]) -> Factory<Memory> {
        let factory = Factory::new(Memory::default());
        let repositories = repositories
            .iter()
            .map(|(name, address)| ProjectRepository {
                name: name.to_string(),
                address: address.to_string(),
                base: "main".into(),
            });
        let data = ProjectData {
            project: "bookshop".into(),
            repositories: repositories.collect(),
            ..ProjectData::default()
        };
        factory.add_project(data).unwrap();
        factory.add_flow(None, FLOW).unwrap();
        factory
    }

    // files a work with these repositories, each with whether the work writes to it
    fn file(factory: &Factory<Memory>, chosen: &[(&str, bool)]) -> Result<String, Refusal> {
        let chosen = chosen.iter().map(|&(name, writable)| ChosenRepository {
            name: name.into(),
            writable,
            base: None,
        });
        factory.file_work(Filing {
            project: "bookshop".into(),
            flow: Some("checked".into()),
            harness: Some("codex".into()),
            earlier: None,
            repositories: chosen.collect(),
            request: "A request.".into(),
            attachments: Vec::new(),
        })
    }

    // files a work with these repositories, and its Build asks the owner
    fn asking(factory: &Factory<Memory>, chosen: &[(&str, bool)]) -> String {
        let work = file(factory, chosen).unwrap();
        let asked = Verdict::Question {
            questions: Vec::new(),
        };
        let asks = build_ended(&work, asked);
        factory.store.record(&[], &[], &[asks], "asks").unwrap();
        work
    }

    // the repositories of the work, each with whether it writes to it
    fn held(factory: &Factory<impl Store>, work: &str) -> Vec<(String, bool)> {
        let state = factory.state().unwrap();
        assert_eq!(state.fault, None);
        let held = state.work(work).unwrap().repositories.iter();
        held.map(|held| (held.name.clone(), held.writable))
            .collect()
    }

    fn named(repositories: &[(&str, bool)]) -> Vec<(String, bool)> {
        let named = repositories.iter();
        named
            .map(|&(name, writable)| (name.into(), writable))
            .collect()
    }

    const SHOP: [(&str, &str); 4] = [
        ("api", "github:owner/api"),
        ("web", "github:owner/web"),
        ("docs", "github:owner/docs"),
        ("tools", "github:owner/tools"),
    ];

    #[test]
    fn a_work_has_the_order_that_its_project_had_when_it_was_filed() {
        let factory = bookshop(&SHOP);
        let first = file(&factory, &[("web", true), ("docs", true), ("api", false)]).unwrap();
        let order = ["docs", "web", "api", "tools"].map(String::from).into();
        let order = ProjectChange::Order(order);
        factory.change_project("bookshop", order).unwrap();
        let second = file(&factory, &[("api", true), ("docs", false)]).unwrap();
        let third = file(&factory, &[]).unwrap();
        for (work, repositories) in [
            (first, &[("api", false), ("web", true), ("docs", true)][..]),
            (second, &[("docs", false), ("api", true)]),
            (
                third,
                &[
                    ("docs", true),
                    ("web", true),
                    ("api", true),
                    ("tools", true),
                ],
            ),
        ] {
            assert_eq!(held(&factory, &work), named(repositories), "{work}");
        }
    }

    #[test]
    fn the_reason_of_a_visit_names_every_report_that_sent_the_work_back() {
        let after = |files: &[&str]| {
            let verdict = Verdict::NotPassed {
                report: files[0].into(),
            };
            let mut end = step_ended("w1", 1, verdict);
            if let Event::StepEnded { files: of, .. } = &mut end {
                *of = files.iter().map(|file| file.to_string()).collect();
            }
            let state = state(&[filed("w1", "codex"), end]);
            let Some(Entry::Step(run)) = state.works[0].history.first() else {
                panic!("{:?}", state.works[0].history);
            };
            ["Build", "wait-for-checks"].map(|step| sent_back(run, step).unwrap())
        };
        let went_back = "The step wait-for-checks did not pass and sent the work back";
        let again = "This step did not pass and the owner runs it again";
        for (files, named) in [
            (
                vec!["factory/checks/api.md"],
                "its report is factory/checks/api.md",
            ),
            (
                vec!["factory/checks/api.md", "factory/checks/web.md"],
                "its reports are factory/checks/api.md and factory/checks/web.md",
            ),
            (
                vec![
                    "factory/checks/web.md",
                    "factory/conflicts/api.md",
                    "factory/reviews/web.md",
                ],
                "its reports are factory/checks/web.md, factory/conflicts/api.md and factory/reviews/web.md",
            ),
            // a session leaves files that are no reports
            (
                vec!["steps/review.md", "steps/notes.md"],
                "its report is steps/review.md",
            ),
        ] {
            let said =
                [went_back, again].map(|what| format!("{what}; {named} in the work folder."));
            assert_eq!(after(&files), said);
        }
    }

    // the pull request of the repository, which was merged
    fn merged(repository: &str) -> RecordedPullRequest {
        RecordedPullRequest {
            repository: repository.into(),
            number: 9,
            url: format!("https://github.com/owner/{repository}/pull/9"),
            merged: true,
            green: None,
        }
    }

    #[test]
    fn every_session_after_a_merge_gets_its_repository_closed_at_one_head_and_commits_nothing_there()
     {
        let factory = bookshop(&SHOP);
        file(&factory, &[("api", true), ("web", true)]).unwrap();
        let due = || {
            let state = factory.state().unwrap();
            assert_eq!(state.fault, None);
            factory.next_request(&state, &[], &[], 0).unwrap().unwrap()
        };
        let commit = |repository: &str, commit: &str| RecordedCommit {
            repository: repository.into(),
            commit: commit.into(),
        };
        // each repository with its start commit, and whether it is closed with the head after the merge
        let told = |request: &StepRequest| -> Vec<(String, Option<Option<String>>)> {
            let told = request.repositories.iter();
            told.map(|told| {
                assert_eq!(told.start.as_deref(), Some("base"));
                (
                    told.name.clone(),
                    told.closed.as_ref().map(|closed| closed.head.clone()),
                )
            })
            .collect()
        };
        let [api, web] = ["api", "web"].map(|name| move || name.to_string());
        let handed = |commits: Vec<RecordedCommit>, verdict| StepOutcome {
            verdict,
            files: Vec::new(),
            removed: Vec::new(),
            commits,
            conflicts: Vec::new(),
            reviews: Vec::new(),
            pull_requests: Vec::new(),
            usage: None,
        };
        let passed = || Verdict::Passed { report: None };

        let learned = Learned {
            starts: vec![commit("api", "base"), commit("web", "base")],
            ..Learned::default()
        };
        let build = due();
        factory.record_start(&build, &learned, 0).unwrap();
        let commits = vec![commit("api", "one"), commit("web", "one")];
        factory
            .hand_over(&build, handed(commits, passed()))
            .unwrap();
        let wait = due();
        assert_eq!(told(&wait), [(api(), None), (web(), None)]);

        // the wait finds web merged and sends the work back with no session between
        let mut red = handed(
            Vec::new(),
            Verdict::NotPassed {
                report: "checks/api.md".into(),
            },
        );
        red.pull_requests = vec![merged("web")];
        factory.hand_over(&wait, red).unwrap();
        factory.retry("w1", None).unwrap();
        let wait = due();
        assert_eq!(told(&wait), [(api(), None), (web(), Some(None))]);
        let closed = wait.repositories[1].closed.as_ref().unwrap();
        assert_eq!(closed.url, "https://github.com/owner/web/pull/9");
        let stop = |reason| factory.stop_step(&wait, reason, Vec::new(), Vec::new());
        stop(StopReason::NoWayBack).unwrap();
        factory
            .back("w1", "Build", "Once more.", Vec::new())
            .unwrap();

        for head in ["after", "later"] {
            let learned = Learned {
                heads: vec![commit("web", head)],
                ..Learned::default()
            };
            let build = due();
            factory.record_start(&build, &learned, 0).unwrap();
            let commits = vec![commit("api", "two"), commit("web", "two")];
            let refused = factory.hand_over(&build, handed(commits, passed()));
            let Err(Refusal::Problems(problems)) = refused else {
                panic!("{refused:?}");
            };
            assert_eq!(problems[0].code, "commit-not-writable");
            let asked = Verdict::Question {
                questions: Vec::new(),
            };
            let commits = vec![commit("api", head)];
            factory.hand_over(&build, handed(commits, asked)).unwrap();

            // nor can the owner give the work what it holds already
            for (writable, code, sentence) in [
                (
                    true,
                    "already-writable",
                    "the pull request https://github.com/owner/web/pull/9 of work `w1` was merged, so the repository `web` is closed for it, and a further change there goes into a new work",
                ),
                (
                    false,
                    "already-held",
                    "work `w1` holds the repository `web` already",
                ),
            ] {
                let refused = factory.give_repository("w1", "web", writable);
                let Err(Refusal::Problems(problems)) = refused else {
                    panic!("{refused:?}");
                };
                assert_eq!(problems[0].code, code);
                assert_eq!(problems[0].description, sentence);
            }
            factory.answer("w1", "a", None, Vec::new()).unwrap();
            let after = Some("after".to_string());
            assert_eq!(told(&due()), [(api(), None), (web(), Some(after))]);
        }
        assert_eq!(factory.state().unwrap().works[0].commits["web"], "one");
    }

    #[test]
    fn the_hosting_is_asked_for_merges_before_the_first_session_of_a_visit_that_no_operation_led_to()
     {
        const HOSTED: &str = "flow hosted
rounds 3
session Build class=standard
session Review class=strong back=Build
operation open-pull-request back=Build
consent Approve back=Build
operation wait-for-merge back=Build
session Report class=standard
";
        let work = || "w1".to_string();
        // what the word says happens at the step the work stands at, whose pull requests are open once the operation passed
        let events = |word: &str, step: usize| {
            let session = Event::SessionStarted {
                work: work(),
                step,
                reason: StartReason::FirstRun,
                starts: Vec::new(),
                merged: Vec::new(),
                heads: Vec::new(),
            };
            let ended = |verdict, found: &[&str]| {
                let mut end = step_ended("w1", step, verdict);
                if step < 2 {
                    return vec![session.clone(), end];
                }
                if let Event::StepEnded { pull_requests, .. } = &mut end {
                    let open = found.iter().map(|name| RecordedPullRequest {
                        merged: false,
                        ..merged(name)
                    });
                    *pull_requests = open.collect();
                }
                vec![end]
            };
            let both = &["api", "web"][..];
            let not_passed = || Verdict::NotPassed {
                report: "factory/report.md".into(),
            };
            let stopped = |reason, pull_requests| {
                vec![Event::StepStopped {
                    work: work(),
                    step,
                    reason,
                    pull_requests,
                    pushed: Vec::new(),
                }]
            };
            match word {
                "passed" => ended(Verdict::Passed { report: None }, both),
                "not-passed" => ended(not_passed(), both),
                // as a store of format 1 has it, which tells of no pull request that was found merged
                "none-told" => ended(not_passed(), &[]),
                "api-told" => ended(not_passed(), &["api"]),
                "none-told-passed" => ended(Verdict::Passed { report: None }, &[]),
                "asks" => {
                    let questions = Vec::new();
                    ended(Verdict::Question { questions }, both)
                }
                "starts" => vec![session],
                "cut" => vec![session, cut("w1", 100)],
                "consent" | "refuse" => vec![Event::ConsentGiven {
                    work: work(),
                    step,
                    passed: word == "consent",
                    remark: None,
                    struck: Vec::new(),
                }],
                "answer" => vec![Event::QuestionAnswered {
                    work: work(),
                    file: "factory/answers/1.md".into(),
                }],
                "retry" => vec![Event::WorkRetried {
                    work: work(),
                    rounds: None,
                    limit: None,
                }],
                "back" => vec![Event::WorkSentBack {
                    work: work(),
                    to: 0,
                    remark: "factory/remarks/1.md".into(),
                }],
                "no-identity" => stopped(StopReason::NoCommitIdentity, Vec::new()),
                "web-merged" => stopped(StopReason::UnknownEnd, vec![merged("web")]),
                "both-merged" => {
                    let both = ["api", "web"].map(merged).into();
                    stopped(StopReason::UnknownEnd, both)
                }
                word => panic!("no word {word}"),
            }
        };
        for (story, asks) in [
            // no pull request is known
            ("", false),
            ("passed", false),
            // the owner may have merged one while the work stood at its consent or at a stop, or while the session ran
            ("passed passed passed refuse", true),
            ("passed passed passed refuse passed", true),
            ("passed passed passed refuse passed not-passed", true),
            ("passed passed passed consent web-merged back", true),
            ("passed passed passed refuse web-merged retry", true),
            // an operation asked right before
            ("passed passed passed consent not-passed", false),
            ("passed passed passed consent not-passed passed", true),
            // the one that asked did not tell which it found merged
            ("passed passed passed consent none-told", true),
            ("passed passed passed consent api-told", true),
            ("passed passed passed consent api-told cut", false),
            ("passed passed passed consent none-told-passed", true),
            // one that lacked a description asked for nothing
            ("passed passed passed refuse passed passed not-passed", true),
            // the session runs, or another one of its visit follows
            ("passed passed passed refuse starts", false),
            ("passed passed passed refuse cut", false),
            ("passed passed passed refuse asks answer", false),
            // no session ran before a stop of the machine
            ("passed passed passed refuse no-identity retry", true),
            (
                "passed passed passed consent not-passed no-identity retry",
                true,
            ),
            (
                "passed passed passed refuse asks answer no-identity retry",
                false,
            ),
            // nothing is left to be merged
            ("passed passed passed consent both-merged back", false),
        ] {
            for several in [true, false] {
                let mut filing = filed("w1", "codex");
                if let Event::WorkFiled {
                    flow, repositories, ..
                } = &mut filing
                {
                    *flow = HOSTED.into();
                    *repositories = [("api", true), ("web", several)]
                        .map(|(name, writable)| WorkRepository {
                            name: name.into(),
                            writable,
                            address: format!("github:owner/{name}"),
                            base: "main".into(),
                        })
                        .into();
                }
                let mut told = vec![filing];
                for word in story.split_whitespace() {
                    let step = state(&told).works[0].status.step().unwrap();
                    told.extend(events(word, step));
                }
                let state = state(&told);
                assert_eq!(state.fault, None, "{story}");
                // a work that writes to one repository goes on there after a merge
                assert_eq!(
                    asks_merges(&state.works[0]),
                    asks && several,
                    "{story}, several: {several}"
                );
            }
        }
    }

    #[test]
    fn a_merge_before_the_retry_of_an_incomplete_one_belongs_to_its_step() {
        let stopped = |reason| Event::StepStopped {
            work: "w1".into(),
            step: 1,
            reason,
            pull_requests: vec![merged("web")],
            pushed: Vec::new(),
        };
        let incomplete = || {
            stopped(StopReason::MergeIncomplete {
                repository: "web".into(),
                cause: "no".into(),
            })
        };
        let refused = || {
            stopped(StopReason::HostingRefused {
                cause: "no".into(),
                open: Vec::new(),
            })
        };
        let retried = || Event::WorkRetried {
            work: "w1".into(),
            rounds: None,
            limit: None,
        };
        for (story, belongs) in [
            (vec![refused(), retried()], false),
            (vec![incomplete(), retried()], true),
            (vec![incomplete(), retried(), refused(), retried()], true),
            (
                vec![
                    incomplete(),
                    retried(),
                    step_ended("w1", 1, Verdict::NotPassed { report: "r".into() }),
                    retried(),
                ],
                false,
            ),
        ] {
            let mut filing = filed("w1", "codex");
            if let Event::WorkFiled {
                flow, repositories, ..
            } = &mut filing
            {
                *flow =
                    "flow merged\nrounds 1\nsession Build class=standard\noperation merge\n".into();
                *repositories = ["api", "web"]
                    .map(|name| WorkRepository {
                        name: name.into(),
                        writable: true,
                        address: format!("github:owner/{name}"),
                        base: "main".into(),
                    })
                    .into();
            }
            let mut events = vec![filing, build_ended("w1", Verdict::Passed { report: None })];
            events.extend(story);
            let state = state(&events);
            assert_eq!(state.fault, None);
            let work = &state.works[0];
            let web = StepRepository::of(work, &work.repositories[1]);
            assert_eq!(web.closed.unwrap().remerges, belongs, "{events:?}");
        }
    }

    #[test]
    fn a_given_repository_comes_with_the_data_and_to_the_place_that_the_project_has_for_it_then() {
        let factory = bookshop(&SHOP);
        let work = asking(&factory, &[("web", false), ("tools", true)]);
        let moved = ProjectRepository {
            name: "docs".into(),
            address: "github:owner/handbook".into(),
            base: "trunk".into(),
        };
        let web = ProjectRepository {
            name: "web".into(),
            address: "github:owner/pages".into(),
            base: "trunk".into(),
        };
        for repository in [moved, web] {
            let change = ProjectChange::Repository(repository);
            factory.change_project("bookshop", change).unwrap();
        }
        factory.give_repository(&work, "docs", true).unwrap();
        // the project has a new order since the work was filed, which keeps its own
        let order = ["tools", "api", "web", "docs"].map(String::from).into();
        let order = ProjectChange::Order(order);
        factory.change_project("bookshop", order).unwrap();
        factory.give_repository(&work, "api", false).unwrap();
        factory.give_repository(&work, "web", true).unwrap();
        assert_eq!(
            held(&factory, &work),
            named(&[
                ("api", false),
                ("web", true),
                ("docs", true),
                ("tools", true)
            ])
        );
        let state = factory.state().unwrap();
        let places = state.works[0].repositories.iter();
        let places: Vec<_> = places
            .map(|held| (held.address.as_str(), held.base.as_str()))
            .collect();
        assert_eq!(
            places,
            [
                ("github:owner/api", "main"),
                // the work keeps what it recorded of a repository that it held
                ("github:owner/web", "main"),
                ("github:owner/handbook", "trunk"),
                ("github:owner/tools", "main"),
            ]
        );
    }

    #[test]
    fn a_work_writes_to_an_address_under_one_name_alone() {
        let factory = bookshop(&[
            ("api", "github:owner/shop"),
            ("next", "github:Owner/Shop"),
            ("web", "github:owner/web"),
        ]);
        let refused = |field, first: [&str; 2], second: [&str; 2]| {
            Refusal::one(
                "repository-twice",
                field,
                format!(
                    "the repositories `{}` and `{}` have one address, `{}`, and a work writes to an address under one name alone",
                    first[0], second[0], second[1]
                ),
            )
        };
        let (api, next) = (["api", "github:owner/shop"], ["next", "github:Owner/Shop"]);
        for (chosen, first, second) in [
            (&[][..], api, next),
            (&[("next", true), ("web", true), ("api", true)], next, api),
        ] {
            let told = file(&factory, chosen).unwrap_err();
            assert_eq!(told, refused("repositories", first, second));
        }
        // it may read what it writes to under the other name, which gets no branch of the work
        let writes = asking(&factory, &[("api", true)]);
        factory.give_repository(&writes, "next", false).unwrap();
        let both = asking(&factory, &[("api", true), ("next", false)]);
        for work in [&writes, &both] {
            let told = factory.give_repository(work, "next", true).unwrap_err();
            assert_eq!(told, refused("repository", api, next));
            assert_eq!(
                held(&factory, work),
                named(&[("api", true), ("next", false)])
            );
        }
        // and it may write to what it reads under the other name
        let reads = asking(&factory, &[("api", false)]);
        factory.give_repository(&reads, "next", true).unwrap();
        file(&factory, &[("api", false), ("next", true)]).unwrap();

        // a work of the released factory may write to both, and it still takes another repository
        let released = asking(&factory, &[("api", false), ("next", false)]);
        for event in factory.store.0.borrow_mut().iter_mut() {
            if let Event::WorkFiled {
                work, repositories, ..
            } = event
                && *work == released
            {
                repositories
                    .iter_mut()
                    .for_each(|held| held.writable = true);
            }
        }
        factory.give_repository(&released, "web", true).unwrap();
        assert_eq!(
            held(&factory, &released),
            named(&[("api", true), ("next", true), ("web", true)])
        );
    }

    #[test]
    fn an_operation_is_told_which_reviews_of_a_repository_went_back_before() {
        let back = |repository: &str, reviews: &[u64]| {
            let verdict = Verdict::NotPassed {
                report: format!("factory/reviews/{repository}.md"),
            };
            let mut end = step_ended("w1", 1, verdict);
            if let Event::StepEnded { reviews: of, .. } = &mut end {
                *of = reviews
                    .iter()
                    .map(|review| RecordedReview {
                        repository: repository.into(),
                        review: *review,
                    })
                    .collect();
            }
            end
        };
        let retried = Event::WorkRetried {
            work: "w1".into(),
            rounds: None,
            limit: None,
        };
        let events = [
            filed("w1", "codex"),
            build_ended("w1", Verdict::Passed { report: None }),
            back("api", &[5, 6]),
            retried.clone(),
            back("web", &[7]),
            retried,
            back("api", &[8]),
        ];
        let state = state(&events);
        let told = |name: &str| {
            let repository = WorkRepository {
                name: name.into(),
                address: format!("github:owner/{name}"),
                base: "main".into(),
                writable: true,
            };
            StepRepository::of(&state.works[0], &repository).reviews
        };
        assert_eq!([told("api"), told("web")], [vec![5, 6, 8], vec![7]]);
    }

    #[test]
    fn a_review_beside_red_checks_that_stopped_the_work_went_back_only_once_a_session_got_it() {
        let filed_with = |back: &str| {
            let mut work = filed("w1", "codex");
            if let Event::WorkFiled { flow, .. } = &mut work {
                *flow = format!(
                    "flow limited\nrounds 1\nsession Build class=standard\noperation wait-for-checks{back}\noperation merge back=wait-for-checks\n"
                );
            }
            work
        };
        let built = [
            Event::SessionStarted {
                work: "w1".into(),
                step: 0,
                reason: StartReason::FirstRun,
                starts: Vec::new(),
                merged: Vec::new(),
                heads: Vec::new(),
            },
            build_ended("w1", Verdict::Passed { report: None }),
        ];
        let handed = |step: usize, files: &[&str], review: u64| {
            let report = files[0].to_string();
            let mut end = step_ended("w1", step, Verdict::NotPassed { report });
            if let Event::StepEnded {
                files: left,
                reviews,
                ..
            } = &mut end
            {
                *left = files.iter().map(|file| file.to_string()).collect();
                *reviews = vec![RecordedReview {
                    repository: "api".into(),
                    review,
                }];
            }
            end
        };
        let beside_red = |review| {
            let files = ["factory/checks/api.md", "factory/reviews/api.md"];
            handed(1, &files, review)
        };
        let alone = |step, review| handed(step, &["factory/reviews/api.md"], review);
        let retry = |limit| Event::WorkRetried {
            work: "w1".into(),
            rounds: None,
            limit,
        };
        let back = |to| Event::WorkSentBack {
            work: "w1".into(),
            to,
            remark: "factory/remarks/1.md".into(),
        };
        let pass = || Event::StepPassedByOwner { work: "w1".into() };
        let green = || step_ended("w1", 1, Verdict::Passed { report: None });
        let no_result = Event::StepStopped {
            work: "w1".into(),
            step: 1,
            reason: StopReason::ChecksWithoutResult {
                cause: "none".into(),
            },
            pull_requests: Vec::new(),
            pushed: Vec::new(),
        };
        let stopped_for = |events: &[Event], reason: StopReason| {
            let status = state(events).works[0].status.clone();
            assert_eq!(status, Status::Stopped { step: 1, reason });
        };
        let told = |before: &[Event], answer: &[Event]| {
            let repository = WorkRepository {
                name: "api".into(),
                address: "github:owner/api".into(),
                base: "main".into(),
                writable: true,
            };
            let state = state(&[before, answer].concat());
            StepRepository::of(&state.works[0], &repository).reviews
        };

        // the round for #5 is used, so #6 stops the work
        let mut limited = vec![filed_with(" back=Build")];
        limited.extend(built.clone());
        limited.push(beside_red(5));
        limited.extend(built.clone());
        limited.push(beside_red(6));
        stopped_for(&limited, StopReason::RoundLimit);
        for answer in [
            vec![pass()],
            vec![back(1)],
            vec![back(1), green()],
            vec![back(1), no_result.clone(), pass()],
        ] {
            assert_eq!(told(&limited, &answer), [5], "{answer:?}");
        }
        for answer in [retry(Some(2)), back(0)] {
            let answer = [&[answer], &built[..]].concat();
            assert_eq!(told(&limited, &answer), [5, 6], "{answer:?}");
        }
        // the stop that the owner passes last is not that of the visit which handed #6 back
        let later = [pass(), alone(2, 6), no_result, pass()];
        assert_eq!(told(&limited, &later), [5, 6]);

        // a conflict that returned stops the work before its round, so #6 beside it went to no session
        let beside_conflict = |review| {
            let mut end = beside_red(review);
            if let Event::StepEnded { conflicts, .. } = &mut end {
                conflicts.push(Conflict {
                    repository: "web".into(),
                    base: "main".into(),
                    commit: "base-1".into(),
                });
            }
            end
        };
        let mut returned = vec![filed_with(" back=Build")];
        returned.extend(built.clone());
        returned.push(beside_conflict(5));
        returned.extend(built.clone());
        returned.push(beside_conflict(6));
        let (repository, base) = ("web".into(), "main".into());
        stopped_for(&returned, StopReason::ConflictReturned { repository, base });
        assert_eq!(told(&returned, &[retry(None)]), [5]);
        let answer = [&[back(0)], &built[..]].concat();
        assert_eq!(told(&returned, &answer), [5, 6]);

        // with no way back the owner answers the request itself where it stands alone
        let mut nowhere = vec![filed_with("")];
        nowhere.extend(built);
        for (end, handed_back) in [(beside_red(5), vec![]), (alone(1, 5), vec![5])] {
            let stopped = [&nowhere[..], &[end]].concat();
            stopped_for(&stopped, StopReason::NoWayBack);
            assert_eq!(told(&stopped, &[retry(None)]), handed_back);
        }
    }

    #[test]
    fn a_collected_child_work_needs_what_its_parent_recorded_or_took_of_it_and_gives_what_it_committed()
     {
        let factory = bookshop(&SHOP);
        factory
            .add_flow(None, "flow cut\nrounds 1\nsession Cut class=fast\n")
            .unwrap();
        let lists = "flow checked\nrounds 1\nsession Audit class=fast collected=cut\nsession Report class=fast children=cut\n";
        factory.add_flow(None, lists).unwrap();
        file(&factory, &[("api", true), ("web", true), ("docs", false)]).unwrap();
        let commit = |repository: &str, commit: &str| RecordedCommit {
            repository: repository.into(),
            commit: commit.into(),
        };
        let handed = |work: &str, verdict, handed: &[RecordedCommit]| {
            let mut event = step_ended(work, 0, verdict);
            if let Event::StepEnded { commits, .. } = &mut event {
                *commits = handed.to_vec();
            }
            event
        };
        let record = |event| factory.store.record(&[], &[], &[event], "").unwrap();
        let starts = |work: &str| Event::SessionStarted {
            work: work.into(),
            step: 0,
            reason: StartReason::FirstRun,
            merged: Vec::new(),
            heads: Vec::new(),
            starts: ["api", "web", "docs"]
                .map(|name| commit(name, "base"))
                .into(),
        };
        record(starts("w1"));
        let children = vec![
            entry("Fix it.", &[]),
            entry("Read the docs.", &[("docs", false)]),
            entry("Read it.", &[("api", false), ("docs", false)]),
        ];
        // the session committed in api alone, and a handover holds each repository that it writes to
        let left = [commit("api", "audit"), commit("web", "base")];
        record(handed("w1", Verdict::ChildWorks { children }, &left));

        // what the work asks of w1 before a session, and what w1 takes of its child work
        let asks = |work: &str| {
            let state = factory.state().unwrap();
            let asks = from_parent(&state, state.work(work).unwrap());
            asks.map(|asks| (asks.work, asks.from, asks.commits))
        };
        let takes = || {
            let state = factory.state().unwrap();
            assert_eq!(state.fault, None);
            collection(&state, state.work("w1").unwrap())
        };
        let from_w1 = |work: &str, commits: &[RecordedCommit]| {
            let commits = commits.iter().map(|commit| (commit.clone(), None));
            Some((work.to_string(), "w1".to_string(), commits.collect()))
        };
        serve(&factory);
        assert_eq!(asks("w2"), from_w1("w2", &left));
        assert_eq!(asks("w1"), None);
        let asked = Verdict::Question {
            questions: Vec::new(),
        };
        record(handed("w2", asked.clone(), &left));
        assert_eq!(asks("w2"), from_w1("w2", &left), "it committed nothing");
        let fixed = [commit("api", "fix"), commit("web", "base")];
        record(handed("w2", asked, &fixed));
        // w1 has that too where the store was restored after w1 collected it
        assert_eq!(asks("w2"), from_w1("w2", &fixed));
        assert_eq!(takes(), None, "it has not ended");
        record(handed("w2", Verdict::Passed { report: None }, &fixed));
        let collected = takes().unwrap();
        let given = [(commit("api", "fix"), Some("audit".to_string()))];
        assert_eq!(collected.commits, given);
        // restored before the collection w1 takes no other flow, which would leave the commit behind
        factory.record_restore(9, "/copy.tar", 0).unwrap();
        assert_eq!(
            factory.change_flow("w1", "cut", None).unwrap_err(),
            Refusal::one(
                "not-waiting",
                "work",
                "work `w1` keeps its flow until its child works have ended and their commits are collected; it is now stopped Audit 1".into()
            )
        );
        factory.retry("w1", None).unwrap();
        assert_eq!(takes().unwrap().commits, given);
        factory.record_collection(&collected, true).unwrap();
        // a second answer to the same order records nothing
        let recorded = factory.store.0.borrow().len();
        factory.record_collection(&collected, false).unwrap();
        assert_eq!(factory.store.0.borrow().len(), recorded);

        serve(&factory);
        assert_eq!(asks("w3"), None, "the mirror has the start of w1");
        factory.end("w3").unwrap();
        assert_eq!(takes(), None, "the owner ended it");
        serve(&factory);
        assert_eq!(asks("w4"), from_w1("w4", &fixed[..1]));
        record(handed("w4", Verdict::Passed { report: None }, &[]));
        assert_eq!(takes(), None, "it wrote to nothing");
        serve(&factory);
        serve(&factory);
        let state = factory.state().unwrap();
        assert_eq!(state.works[0].status, Status::Ready { step: 1 });
        assert_eq!(state.works[0].commits["api"], "fix");
        let api = StepRepository::of(&state.works[0], &state.works[0].repositories[0]);
        assert_eq!(api.recorded, ["audit", "fix"], "an operation knows both");

        // one that stands alone starts from the base branch, which the mirror has
        let children = vec![entry("Fix it.", &[])];
        record(step_ended("w1", 1, Verdict::ChildWorks { children }));
        serve(&factory);
        record(starts("w5"));
        let state = factory.state().unwrap();
        assert_eq!(state.fault, None);
        assert_eq!(state.work("w5").unwrap().starts["api"], "base");
        assert_eq!(asks("w5"), None);
    }

    // The factory whose work w1 writes to api and web, of which a merge closed web, and reads docs, once its session
    // listed these child works by the setting, `children` or `collected`. It committed `audit` in api, and in web before
    // the merge. The project has moved web since, and has another order.
    fn past_a_merge(setting: &str, children: Vec<ListedWork>) -> Factory<Memory> {
        let factory = bookshop(&SHOP);
        let cut = "flow cut\nrounds 1\nsession Cut class=fast\n";
        factory.add_flow(None, cut).unwrap();
        let lists = format!("flow checked\nrounds 1\nsession Audit class=fast {setting}=cut\n");
        factory.add_flow(None, &lists).unwrap();
        file(&factory, &[("api", true), ("web", true), ("docs", false)]).unwrap();
        let commit = |(repository, commit): (&str, &str)| RecordedCommit {
            repository: repository.into(),
            commit: commit.into(),
        };
        let start = Event::SessionStarted {
            work: "w1".into(),
            step: 0,
            reason: StartReason::FirstRun,
            starts: ["api", "web", "docs"]
                .map(|name| commit((name, "base")))
                .into(),
            merged: vec![merged("web")],
            heads: vec![commit(("web", "after"))],
        };
        let mut lists = step_ended("w1", 0, Verdict::ChildWorks { children });
        if let Event::StepEnded { commits, .. } = &mut lists {
            *commits = [("api", "audit"), ("web", "before")].map(commit).into();
        }
        let events = [start, lists];
        factory.store.record(&[], &[], &events, "").unwrap();
        let moved = ProjectChange::Repository(ProjectRepository {
            name: "web".into(),
            address: "github:owner/pages".into(),
            base: "trunk".into(),
        });
        factory.change_project("bookshop", moved).unwrap();
        let order = ["docs", "web", "api", "tools"].map(String::from).into();
        let order = ProjectChange::Order(order);
        factory.change_project("bookshop", order).unwrap();
        factory
    }

    #[test]
    fn a_child_work_reads_what_a_merge_closed_for_its_parent_and_asks_the_parent_for_no_commit_there()
     {
        for (setting, start) in [("children", None), ("collected", Some("audit"))] {
            // each repository of the parent, and one that the list may not name to write any more
            for entry in [entry("Fix it.", &[]), entry("Fix it.", &[("web", true)])] {
                let every = entry.repositories.is_empty();
                let factory = past_a_merge(setting, vec![entry]);
                serve(&factory);
                let repositories = [("api", true), ("web", false), ("docs", false)];
                let repositories = if every {
                    &repositories[..]
                } else {
                    &repositories[1..2]
                };
                assert_eq!(held(&factory, "w2"), named(repositories), "{setting}");
                let state = factory.state().unwrap();
                let child = state.work("w2").unwrap();
                assert_eq!(child.starts["web"], "after", "{setting}");
                let api = child.starts.get("api").map(String::as_str);
                assert_eq!(api, start.filter(|_| every), "{setting}");
                let asks = from_parent(&state, child).into_iter();
                let asks: Vec<_> = asks
                    .flat_map(|asks| asks.commits)
                    .map(|(commit, _)| (commit.repository, commit.commit))
                    .collect();
                let from_files = start.filter(|_| every);
                let from_files = from_files.map(|commit| ("api".to_string(), commit.to_string()));
                assert_eq!(asks, Vec::from_iter(from_files), "{setting}");
            }
        }
    }

    #[test]
    fn a_child_work_is_given_only_what_its_parent_has_and_a_collected_one_writes_only_where_that_does()
     {
        for collected in [false, true] {
            let setting = if collected { "collected" } else { "children" };
            let list = vec![entry("Fix it.", &[("docs", false)])];
            let factory = past_a_merge(setting, list);
            serve(&factory);
            let questions = Vec::new();
            let asks = step_ended("w2", 0, Verdict::Question { questions });
            factory.store.record(&[], &[], &[asks], "").unwrap();
            let refused = |name: &str, writable| {
                let refused = factory.give_repository("w2", name, writable);
                let Err(Refusal::Problems(problems)) = refused else {
                    panic!("{name}: {refused:?}");
                };
                assert_eq!(problems[0].field, Some("repository"));
                (problems[0].code, problems[0].description.clone())
            };
            // one of the project, and one of nobody
            for (name, writable) in [("tools", true), ("tools", false), ("mail", true)] {
                let told = format!(
                    "work `w1`, the parent of `w2`, has no repository `{name}`, and a child work gets none that its parent lacks"
                );
                assert_eq!(refused(name, writable), ("unknown-repository", told));
            }
            if collected {
                for name in ["web", "docs"] {
                    let told = format!(
                        "work `w1`, the parent of `w2`, only reads the repository `{name}`, so it cannot take what `w2` commits there"
                    );
                    assert_eq!(refused(name, true), ("not-writable", told));
                }
            }
            factory.give_repository("w2", "web", false).unwrap();
            factory.give_repository("w2", "api", true).unwrap();
            // in the order of the parent, and with what that recorded of it
            let holds = [("api", true), ("web", false), ("docs", false)];
            assert_eq!(held(&factory, "w2"), named(&holds), "{setting}");
            let state = factory.state().unwrap();
            let child = state.work("w2").unwrap();
            let web = &child.repositories[1];
            let web = (web.address.as_str(), web.base.as_str());
            assert_eq!(web, ("github:owner/web", "main"));
            assert_eq!(child.starts["web"], "after");
            if !collected {
                // it has a branch and a pull request of its own
                factory.give_repository("w2", "docs", true).unwrap();
            }
        }

        // so it also writes where a merge closed the repository for its parent, from the base branch as it is by then
        let factory = past_a_merge("children", vec![entry("Fix it.", &[("docs", false)])]);
        serve(&factory);
        let questions = Vec::new();
        let asks = step_ended("w2", 0, Verdict::Question { questions });
        factory.store.record(&[], &[], &[asks], "").unwrap();
        factory.give_repository("w2", "web", true).unwrap();
        let holds = [("web", true), ("docs", false)];
        assert_eq!(held(&factory, "w2"), named(&holds));
        let state = factory.state().unwrap();
        assert_eq!(state.work("w2").unwrap().starts.get("web"), None);
    }

    #[test]
    fn a_collected_child_work_gets_the_commit_of_a_repository_given_to_it_beside_its_own() {
        let list = vec![entry("Fix it.", &[("docs", false)])];
        let factory = past_a_merge("collected", list);
        serve(&factory);
        let commit = |repository: &str, commit: &str| RecordedCommit {
            repository: repository.into(),
            commit: commit.into(),
        };
        let asked = |commits: Vec<RecordedCommit>| {
            let questions = Vec::new();
            let mut asks = step_ended("w2", 0, Verdict::Question { questions });
            if let Event::StepEnded { commits: held, .. } = &mut asks {
                *held = commits;
            }
            factory.store.record(&[], &[], &[asks], "").unwrap();
        };
        let asks = || {
            let state = factory.state().unwrap();
            let asks = from_parent(&state, state.work("w2").unwrap());
            asks.map(|asks| asks.commits)
        };
        // no child work commits in docs, which its parent only reads; what counts is that this one committed somewhere
        asked(vec![commit("docs", "one")]);
        let own = (commit("docs", "one"), None);
        assert_eq!(asks(), Some(vec![own.clone()]));
        factory.give_repository("w2", "api", true).unwrap();
        let start = (commit("api", "audit"), None);
        assert_eq!(asks(), Some(vec![start, own]));
    }
}
