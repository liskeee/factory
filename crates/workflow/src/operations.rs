use std::time::Duration;

use domain::{Conflict, Operation, RecordedPullRequest, StopReason, Verdict};

use crate::{FileEntry, StepEnd, StepOutcome, StepRepository, StepRequest};

pub const PULL_REQUESTS_FILE: &str = "pull-requests.md";
const OPEN_REPORT: &str = "open-pull-request.md";
// an empty list of checks counts as not yet this long, fixed in the factory
const UNLISTED_LIMIT: Duration = Duration::from_secs(300);

// The places among the files of the factory whose whole state an operation leaves at its result.
pub fn report_places(operation: Operation) -> &'static [&'static str] {
    match operation {
        Operation::OpenPullRequest => &[OPEN_REPORT],
        Operation::WaitForChecks => &["checks/", "conflicts/"],
        Operation::Merge => &["conflicts/"],
        Operation::WaitForMerge => &[],
    }
}

fn description_file(repository: &str) -> String {
    format!("steps/pull-request/{repository}.md")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostedRepository {
    pub name: String,
    pub slug: String,
    pub base: String,
    pub branch: String,
}

impl HostedRepository {
    // `None` for an address that names no repository on GitHub, which the engine refuses when it records it
    pub fn of(repository: &StepRepository, branch: &str) -> Option<HostedRepository> {
        Some(HostedRepository {
            name: repository.name.clone(),
            slug: repository.address.strip_prefix("github:")?.to_string(),
            base: repository.base.clone(),
            branch: branch.to_string(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PullState {
    Open,
    Closed,
    Merged,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequest {
    pub number: u64,
    pub url: String,
    pub state: PullState,
    pub head: String,
    pub conflicts: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checks {
    Pending,
    // the hosting lists no check for the commit
    Unlisted,
    Green,
    Red { log: String },
    // every check ended and none is red, but these gave no result
    NoResult { checks: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostingError {
    Transient(String),
    Refused(String),
    // no request is left until `resets_at`, in seconds since the Unix epoch, as the hosting names it
    Spent { resets_at: u64 },
}

impl std::fmt::Display for HostingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HostingError::Transient(problem) | HostingError::Refused(problem) => {
                f.write_str(problem)
            }
            HostingError::Spent { .. } => f.write_str("the request budget of the hosting is spent"),
        }
    }
}

pub trait Hosting {
    fn find_pull_request(
        &self,
        repository: &HostedRepository,
    ) -> Result<Option<PullRequest>, HostingError>;
    fn pull_request(
        &self,
        repository: &HostedRepository,
        number: u64,
    ) -> Result<PullRequest, HostingError>;
    fn open_pull_request(
        &self,
        repository: &HostedRepository,
        title: &str,
        body: &str,
    ) -> Result<PullRequest, HostingError>;
    fn reopen_pull_request(
        &self,
        repository: &HostedRepository,
        number: u64,
    ) -> Result<PullRequest, HostingError>;
    // merges with a merge commit, and only while `commit` is the head of the pull request
    fn merge_pull_request(
        &self,
        repository: &HostedRepository,
        number: u64,
        commit: &str,
    ) -> Result<(), HostingError>;
    // the commit at the tip of the base branch
    fn base_commit(&self, repository: &HostedRepository) -> Result<String, HostingError>;
    // a log of a red check that fails for a while fails the read, but the `last` read leaves a sentence in its place
    fn checks(
        &self,
        repository: &HostedRepository,
        commit: &str,
        last: bool,
    ) -> Result<Checks, HostingError>;
    fn delete_branch(&self, repository: &HostedRepository) -> Result<(), HostingError>;
    // closes an open pull request with a comment that says why
    fn close_pull_request(
        &self,
        repository: &HostedRepository,
        number: u64,
        comment: &str,
    ) -> Result<(), HostingError>;
}

pub trait Publisher {
    fn push(
        &mut self,
        work: &str,
        repository: &HostedRepository,
        commit: &str,
    ) -> Result<Result<(), HostingError>, String>;
}

pub trait Clock {
    fn elapsed(&self) -> Duration;
    fn sleep(&mut self, duration: Duration);
    // sends nothing until `resets_at`, in seconds since the Unix epoch, with the work shown waiting for the budget
    fn wait_for_budget(&mut self, resets_at: u64);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Waiting {
    pub interval: Duration,
    pub limit: Duration,
}

pub struct Operations<'a, H, P, C> {
    pub hosting: &'a H,
    pub publisher: &'a mut P,
    pub clock: &'a mut C,
    pub waiting: Waiting,
    // the name of the work branch, `factory/<instance>/<work>`
    pub branch: &'a str,
    // told why a turn ends on a failure that passes by itself, since the work shows no more than `running` then
    pub log: &'a dyn Fn(&str),
}

struct Target {
    hosted: HostedRepository,
    commit: String,
    // the number of the pull request of the work, once one is recorded
    pull_request: Option<u64>,
}

impl<H: Hosting, P: Publisher, C: Clock> Operations<'_, H, P, C> {
    pub fn run(&mut self, operation: Operation, request: &StepRequest) -> Result<StepEnd, String> {
        let targets = request
            .repositories
            .iter()
            .filter_map(|repository| self.target(repository).transpose())
            .collect::<Result<Vec<_>, _>>()?;
        match operation {
            Operation::OpenPullRequest => self.open(request, &targets),
            Operation::WaitForChecks => self.wait(request, &targets),
            Operation::WaitForMerge => self.wait_for_merge(request, &targets),
            Operation::Merge => self.merge(request, &targets),
        }
    }

    // what stayed on the hosting and why, one sentence each; a work the owner ended leaves nothing open
    pub fn clean_up(
        &self,
        work: &str,
        repositories: &[StepRepository],
        cancelled: bool,
    ) -> Vec<String> {
        let mut left = Vec::new();
        for repository in repositories {
            // the work published nothing in the others
            let Ok(Some(target)) = self.target(repository) else {
                continue;
            };
            let hosted = &target.hosted;
            let branch_stayed = |problem: String| {
                format!(
                    "the branch {} of {} stayed: {problem}",
                    hosted.branch, hosted.name
                )
            };
            let pull = match own(self.hosting, &target) {
                Ok(pull) => pull,
                Err(error) => {
                    // one may be open that no step recorded
                    if cancelled {
                        left.push(format!(
                            "a pull request of {} from {} may still be open: {error}",
                            hosted.name, hosted.branch
                        ));
                    }
                    left.push(branch_stayed(error.to_string()));
                    continue;
                }
            };
            let merged = pull
                .as_ref()
                .is_some_and(|pull| pull.state == PullState::Merged);
            if let Some(pull) = pull.filter(|pull| cancelled && pull.state == PullState::Open) {
                let comment = format!("The work {work} was ended in the factory.");
                if let Err(problem) = self
                    .hosting
                    .close_pull_request(hosted, pull.number, &comment)
                {
                    left.push(format!(
                        "the pull request {} of {} stayed open: {problem}",
                        pull.url, hosted.name
                    ));
                    left.push(branch_stayed(problem.to_string()));
                    continue;
                }
            }
            if (merged || cancelled)
                && let Err(problem) = self.hosting.delete_branch(hosted)
            {
                left.push(branch_stayed(problem.to_string()));
            }
        }
        left
    }

    // none where the work has no commit of its own to publish
    fn target(&self, repository: &StepRepository) -> Result<Option<Target>, String> {
        // a session that committed nothing hands its start commit back
        // shortcut: a branch that only took in a moved base counts as one with commits, and the hosting refuses its pull request; compare with the base on the hosting when a work meets it.
        let Some(commit) = repository
            .commit
            .clone()
            .filter(|commit| repository.writable && repository.start.as_ref() != Some(commit))
        else {
            return Ok(None);
        };
        let hosted = HostedRepository::of(repository, self.branch).ok_or_else(|| {
            format!(
                "the repository {} has no address on GitHub",
                repository.name
            )
        })?;
        Ok(Some(Target {
            hosted,
            commit,
            pull_request: repository.pull_request,
        }))
    }

    // A spent budget is waited out in place. Any other failure is the caller's, who ends the turn with `failed`.
    fn retried<T>(
        &mut self,
        mut call: impl FnMut(&H) -> Result<T, HostingError>,
    ) -> Result<T, HostingError> {
        loop {
            match call(self.hosting) {
                Err(HostingError::Spent { resets_at }) => self.clock.wait_for_budget(resets_at),
                answer => return answer,
            }
        }
    }

    // A refusal stops the work. A failure that passes by itself only ends the turn: the next one takes the step from
    // its top, and what this one did on the hosting is found there.
    fn failed(&self, hosted: &HostedRepository, error: &HostingError) -> StepEnd {
        match error {
            HostingError::Transient(problem) => {
                (self.log)(problem);
                StepEnd::NotYet {
                    after: self.waiting.interval,
                }
            }
            refusal => refused(hosted, &refusal.to_string()),
        }
    }

    fn open(&mut self, request: &StepRequest, targets: &[Target]) -> Result<StepEnd, String> {
        let mut missing = String::new();
        if targets.is_empty() {
            missing.push_str(
                "No repository of the work has a recorded commit, so there is no branch to publish.\n",
            );
        }
        let mut descriptions = Vec::new();
        for target in targets {
            let file = description_file(&target.hosted.name);
            match description(request, &file) {
                Some(description) => descriptions.push(description),
                None => missing.push_str(&format!(
                    "Open pull request needs `{file}` in the work folder: its first line is the title, the rest the description.\n"
                )),
            }
        }
        if !missing.is_empty() {
            return Ok(not_passed(
                vec![FileEntry {
                    path: OPEN_REPORT.into(),
                    content: missing.into_bytes(),
                }],
                Vec::new(),
                Vec::new(),
            ));
        }
        let mut lines = String::new();
        // shortcut: a stop records none of the pull requests opened before it, so the views miss them until the step passes; let the stop carry them with the works across several repositories.
        let mut pull_requests = Vec::new();
        // shortcut: a description gets no links to the other pull requests of the work; add them with the works across several repositories.
        for (target, (title, body)) in targets.iter().zip(&descriptions) {
            let hosted = &target.hosted;
            let existing = match self.retried(|hosting| own(hosting, target)) {
                Ok(existing) => existing,
                Err(error) => return Ok(self.failed(hosted, &error)),
            };
            let pull = match existing {
                // shortcut: a commit made after the merge gets a pull request of its own, where part 3 closes a merged repository for the work; close it with the works across several repositories.
                Some(pull) if pull.state == PullState::Merged && pull.head == target.commit => pull,
                Some(pull) if pull.state == PullState::Closed && !request.reopen => {
                    return Ok(closed(hosted));
                }
                existing => {
                    let pushed = self.publisher.push(&request.work, hosted, &target.commit)?;
                    if let Err(error) = pushed {
                        return Ok(self.failed(hosted, &error));
                    }
                    let published = match existing {
                        Some(pull) if pull.state == PullState::Open => Ok(pull),
                        Some(pull) if pull.state == PullState::Closed => {
                            self.retried(|hosting| hosting.reopen_pull_request(hosted, pull.number))
                        }
                        _ => match self
                            .retried(|hosting| hosting.open_pull_request(hosted, title, body))
                        {
                            // refused too where one was opened meanwhile, also by a request whose answer was lost
                            Err(HostingError::Refused(refusal)) => {
                                match self.retried(|hosting| hosting.find_pull_request(hosted)) {
                                    Ok(Some(pull)) if pull.state == PullState::Open => Ok(pull),
                                    Err(error @ HostingError::Transient(_)) => Err(error),
                                    _ => Err(HostingError::Refused(refusal)),
                                }
                            }
                            opened => opened,
                        },
                    };
                    match published {
                        Ok(pull) => pull,
                        Err(error) => return Ok(self.failed(hosted, &error)),
                    }
                }
            };
            lines.push_str(&format!(
                "{}: {} #{} {} -> {}\n",
                hosted.name, pull.url, pull.number, hosted.branch, hosted.base
            ));
            pull_requests.push(record(hosted, &pull, None));
        }
        Ok(StepEnd::Handed(StepOutcome {
            verdict: Verdict::Passed { report: None },
            files: vec![FileEntry {
                path: PULL_REQUESTS_FILE.into(),
                content: lines.into_bytes(),
            }],
            removed: Vec::new(),
            commits: Vec::new(),
            conflicts: Vec::new(),
            pull_requests,
            usage: None,
        }))
    }

    fn wait(&mut self, request: &StepRequest, targets: &[Target]) -> Result<StepEnd, String> {
        if targets.is_empty() {
            return Ok(no_result(
                "no repository of the work has a recorded commit, so no pull request has checks"
                    .into(),
            ));
        }
        // the limits count from the event in the store that set the work waiting at the step
        let started = self.clock.elapsed();
        let mut numbers = Vec::new();
        for target in targets {
            let hosted = &target.hosted;
            let found = match self.retried(|hosting| own(hosting, target)) {
                // the owner's retry of a closed pull request opens it again
                Ok(Some(pull)) if pull.state == PullState::Closed && request.reopen => self
                    .retried(|hosting| hosting.reopen_pull_request(hosted, pull.number))
                    .map(Some),
                found => found,
            };
            match found {
                Ok(Some(pull)) => numbers.push(pull.number),
                Ok(None) => {
                    return Ok(no_result(format!(
                        "the hosting lists no pull request of {} from {}",
                        hosted.name, hosted.branch
                    )));
                }
                Err(error) => return Ok(self.failed(hosted, &error)),
            }
        }
        loop {
            let mut pending = Vec::new();
            let mut unlisted = Vec::new();
            let mut without = Vec::new();
            let mut red = Vec::new();
            let mut reports = Vec::new();
            let mut conflicts = Vec::new();
            let mut read = Vec::new();
            for (target, number) in targets.iter().zip(&numbers) {
                let hosted = &target.hosted;
                let mut pull = match self.retried(|hosting| hosting.pull_request(hosted, *number)) {
                    Ok(pull) => pull,
                    Err(error) => return Ok(self.failed(hosted, &error)),
                };
                // the hosting works out a conflict after it is asked, so the answer that only asked is
                // read once more: it ends no wait at the limit
                if pull.state == PullState::Open && pull.conflicts.is_none() {
                    self.clock.sleep(self.waiting.interval);
                    pull = match self.retried(|hosting| hosting.pull_request(hosted, *number)) {
                        Ok(pull) => pull,
                        Err(error) => return Ok(self.failed(hosted, &error)),
                    };
                }
                match pull.state {
                    PullState::Merged => continue,
                    PullState::Closed => return Ok(closed(hosted)),
                    PullState::Open => {}
                }
                if pull.head != target.commit {
                    return Ok(refused(hosted, &moved(target, &pull)));
                }
                if pull.conflicts == Some(true) {
                    match self.conflict(hosted, &pull) {
                        Ok((report, conflict)) => {
                            reports.push(report);
                            conflicts.push(conflict);
                        }
                        Err(error) => return Ok(self.failed(hosted, &error)),
                    }
                    continue;
                }
                if pull.conflicts.is_none() {
                    pending.push(hosted.name.clone());
                    continue;
                }
                // past the time limit of the wait a log that still fails is one that cannot be had
                let last = request.waited >= self.waiting.limit;
                match self.retried(|hosting| hosting.checks(hosted, &target.commit, last)) {
                    Ok(Checks::Green) => read.push(record(hosted, &pull, Some(true))),
                    Ok(Checks::Pending) => pending.push(hosted.name.clone()),
                    Ok(Checks::Unlisted) => unlisted.push(target),
                    Ok(Checks::NoResult { checks }) => without.push(format!(
                        "the checks of {} ended with no result: {checks}",
                        hosted.name
                    )),
                    Ok(Checks::Red { log }) => {
                        read.push(record(hosted, &pull, Some(false)));
                        red.push(FileEntry {
                            path: format!("checks/{}.md", hosted.name),
                            content: format!(
                                "# {}: the checks of {} at {} are red\n\n{}\n",
                                hosted.name,
                                pull.url,
                                target.commit,
                                log.trim_end()
                            )
                            .into_bytes(),
                        });
                    }
                    Err(error) => return Ok(self.failed(hosted, &error)),
                }
            }
            if !red.is_empty() {
                // red anywhere uses a round, whatever conflicts beside it
                red.extend(reports);
                return Ok(not_passed(red, Vec::new(), read));
            }
            if !reports.is_empty() {
                return Ok(not_passed(reports, conflicts, read));
            }
            if pending.is_empty() && unlisted.is_empty() {
                return Ok(match without.is_empty() {
                    true => passed(read),
                    false => no_result(without.join("; ")),
                });
            }
            let waited = request.waited + self.clock.elapsed().saturating_sub(started);
            if waited >= self.waiting.limit {
                pending.extend(unlisted.iter().map(|target| target.hosted.name.clone()));
                return Ok(no_result(format!(
                    "the checks of {} did not end within the limit of {} s",
                    pending.join(", "),
                    self.waiting.limit.as_secs()
                )));
            }
            if pending.is_empty() && waited >= UNLISTED_LIMIT {
                let commits: Vec<String> = unlisted
                    .iter()
                    .map(|target| format!("the commit {} of {}", target.commit, target.hosted.name))
                    .collect();
                return Ok(no_result(format!(
                    "the hosting lists no check for {}",
                    commits.join(", ")
                )));
            }
            self.clock.sleep(self.waiting.interval);
        }
    }

    // One poll: it holds the thread of its step no longer than its requests, since the wait has no time limit.
    fn wait_for_merge(
        &mut self,
        request: &StepRequest,
        targets: &[Target],
    ) -> Result<StepEnd, String> {
        let mut open = false;
        for target in targets {
            let hosted = &target.hosted;
            match self.listed(request, target).map(|pull| pull.state) {
                Ok(PullState::Merged) => {}
                Ok(PullState::Open) => open = true,
                Ok(PullState::Closed) => return Ok(closed(hosted)),
                Err(error) => return Ok(self.failed(hosted, &error)),
            }
        }
        Ok(match open {
            true => StepEnd::NotYet {
                after: self.waiting.interval,
            },
            false => passed(Vec::new()),
        })
    }

    // Every pull request is verified on its commit before the first merge. A merged one is not undone, so
    // from then on nothing sends the work back, and a retry merges only what is not merged yet.
    fn merge(&mut self, request: &StepRequest, targets: &[Target]) -> Result<StepEnd, String> {
        let mut merged = None;
        let mut open = Vec::new();
        for target in targets {
            let hosted = &target.hosted;
            match self.listed(request, target) {
                Ok(pull) if pull.state == PullState::Merged => merged = Some(hosted),
                Ok(pull) => open.push((target, pull)),
                Err(error) => return Ok(not_merged(merged, self.failed(hosted, &error))),
            }
        }
        for (target, pull) in &open {
            let hosted = &target.hosted;
            if pull.state == PullState::Closed {
                return Ok(not_merged(merged, closed(hosted)));
            }
            if pull.head != target.commit {
                return Ok(not_merged(merged, refused(hosted, &moved(target, pull))));
            }
        }
        // the hosting works out a conflict after it is asked
        if open.iter().any(|(_, pull)| pull.conflicts.is_none()) {
            return Ok(StepEnd::NotYet {
                after: self.waiting.interval,
            });
        }
        let mut reports = Vec::new();
        let mut conflicts = Vec::new();
        for (target, pull) in &open {
            let hosted = &target.hosted;
            if pull.conflicts != Some(true) {
                continue;
            }
            if merged.is_some() {
                let conflict = format!(
                    "the pull request {} conflicts with its base branch {}",
                    pull.url, hosted.base
                );
                return Ok(not_merged(merged, refused(hosted, &conflict)));
            }
            match self.conflict(hosted, pull) {
                Ok((report, conflict)) => {
                    reports.push(report);
                    conflicts.push(conflict);
                }
                Err(error) => return Ok(self.failed(hosted, &error)),
            }
        }
        if !reports.is_empty() {
            return Ok(not_passed(reports, conflicts, Vec::new()));
        }
        for (target, pull) in &open {
            let hosted = &target.hosted;
            let number = pull.number;
            let answer = match self
                .retried(|hosting| hosting.merge_pull_request(hosted, number, &target.commit))
            {
                // refused too where it was merged meanwhile, also by a request whose answer was lost
                Err(HostingError::Refused(refusal)) => {
                    match self.retried(|hosting| hosting.pull_request(hosted, number)) {
                        Ok(pull) if pull.state == PullState::Merged => Ok(()),
                        Err(error @ HostingError::Transient(_)) => Err(error),
                        _ => Err(HostingError::Refused(refusal)),
                    }
                }
                answer => answer,
            };
            if let Err(error) = answer {
                return Ok(not_merged(merged, self.failed(hosted, &error)));
            }
            merged = Some(hosted);
        }
        Ok(passed(Vec::new()))
    }

    // The pull request of a published branch; the owner's retry of a closed one opens it again.
    fn listed(
        &mut self,
        request: &StepRequest,
        target: &Target,
    ) -> Result<PullRequest, HostingError> {
        let hosted = &target.hosted;
        match self.retried(|hosting| own(hosting, target))? {
            Some(pull) if pull.state == PullState::Closed && request.reopen => {
                self.retried(|hosting| hosting.reopen_pull_request(hosted, pull.number))
            }
            Some(pull) => Ok(pull),
            None => Err(HostingError::Refused(format!(
                "the hosting lists no pull request of {} from {}",
                hosted.name, hosted.branch
            ))),
        }
    }

    fn conflict(
        &mut self,
        hosted: &HostedRepository,
        pull: &PullRequest,
    ) -> Result<(FileEntry, Conflict), HostingError> {
        let commit = self.retried(|hosting| hosting.base_commit(hosted))?;
        let report = FileEntry {
            path: format!("conflicts/{}.md", hosted.name),
            content: format!(
                "# {}: the pull request {} conflicts with its base branch {}\n\nThe fresh base is `origin/{}` in the clone of {}: the factory fetched it, and you cannot fetch. Merge it into the branch of the work and resolve the conflict. Only a merge passes; a rebase or an amended commit is refused.\n",
                hosted.name, pull.url, hosted.base, hosted.base, hosted.name
            )
            .into_bytes(),
        };
        let conflict = Conflict {
            repository: hosted.name.clone(),
            base: hosted.base.clone(),
            commit,
        };
        Ok((report, conflict))
    }
}

// The pull request of the work: the recorded one. Where none is recorded the hosting finds one by the name of the
// branch, which an earlier work had too if the instance started again with an empty store: a closed or a merged one is
// the work's only on its commit.
// shortcut: an open one of an earlier work is taken for the work's, so ending the work closes it; tell the two apart
// once the stop `foreign-commits` exists.
fn own(hosting: &impl Hosting, target: &Target) -> Result<Option<PullRequest>, HostingError> {
    if let Some(number) = target.pull_request {
        let recorded = hosting.pull_request(&target.hosted, number)?;
        // a later commit gets one of its own, which a step that stopped or was ended did not record: the newest by name
        if recorded.state == PullState::Merged && recorded.head != target.commit {
            return hosting.find_pull_request(&target.hosted);
        }
        return Ok(Some(recorded));
    }
    let found = hosting.find_pull_request(&target.hosted)?;
    Ok(found.filter(|pull| pull.state == PullState::Open || pull.head == target.commit))
}

fn record(
    hosted: &HostedRepository,
    pull: &PullRequest,
    green: Option<bool>,
) -> RecordedPullRequest {
    RecordedPullRequest {
        repository: hosted.name.clone(),
        number: pull.number,
        url: pull.url.clone(),
        green,
    }
}

fn moved(target: &Target, pull: &PullRequest) -> String {
    format!(
        "the branch {} moved under the factory: the pull request holds {}, the factory verified {}",
        target.hosted.branch, pull.head, target.commit
    )
}

// The stop of a merge: after a pull request of the work is merged it takes no way back.
fn not_merged(merged: Option<&HostedRepository>, stop: StepEnd) -> StepEnd {
    let (Some(merged), StepEnd::Stopped(reason)) = (merged, &stop) else {
        return stop;
    };
    let cause = match reason {
        StopReason::HostingRefused { cause } => cause.clone(),
        StopReason::PullRequestClosed { repository } => {
            format!("the pull request of {repository} was closed without a merge")
        }
        _ => return stop,
    };
    StepEnd::Stopped(StopReason::MergeIncomplete {
        repository: merged.name.clone(),
        cause,
    })
}

fn description(request: &StepRequest, path: &str) -> Option<(String, String)> {
    let file = request.folder.iter().find(|file| file.path == path)?;
    let text = String::from_utf8_lossy(&file.content);
    let text = text.trim_start();
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    let title = first.trim_start_matches('#').trim();
    (!title.is_empty()).then(|| (title.to_string(), rest.trim().to_string()))
}

fn passed(pull_requests: Vec<RecordedPullRequest>) -> StepEnd {
    StepEnd::Handed(StepOutcome {
        verdict: Verdict::Passed { report: None },
        files: Vec::new(),
        removed: Vec::new(),
        commits: Vec::new(),
        conflicts: Vec::new(),
        pull_requests,
        usage: None,
    })
}

// Not passed with the reports, the first of which is the report of the step.
fn not_passed(
    files: Vec<FileEntry>,
    conflicts: Vec<Conflict>,
    pull_requests: Vec<RecordedPullRequest>,
) -> StepEnd {
    StepEnd::Handed(StepOutcome {
        verdict: Verdict::NotPassed {
            report: files[0].path.clone(),
        },
        files,
        removed: Vec::new(),
        commits: Vec::new(),
        conflicts,
        pull_requests,
        usage: None,
    })
}

fn no_result(cause: String) -> StepEnd {
    StepEnd::Stopped(StopReason::ChecksWithoutResult { cause })
}

fn refused(hosted: &HostedRepository, refusal: &str) -> StepEnd {
    StepEnd::Stopped(StopReason::HostingRefused {
        cause: format!("{refusal} (repository {})", hosted.name),
    })
}

fn closed(hosted: &HostedRepository) -> StepEnd {
    StepEnd::Stopped(StopReason::PullRequestClosed {
        repository: hosted.name.clone(),
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, VecDeque};

    use domain::{StartReason, StepKind};

    use super::*;
    use crate::Start;

    const COMMIT: &str = "1111111111111111111111111111111111111111";
    const BASE: &str = "2222222222222222222222222222222222222222";
    const PASSED: Verdict = Verdict::Passed { report: None };

    #[derive(Default)]
    struct FakeHosting {
        existing: RefCell<Option<PullRequest>>,
        polls: RefCell<VecDeque<Result<(PullRequest, Checks), HostingError>>>,
        opened: RefCell<Vec<(String, String)>>,
        reopened: RefCell<Vec<u64>>,
        open_refusal: Option<String>,
        deleted: RefCell<Vec<String>>,
        delete_refusal: Option<String>,
        closed: RefCell<Vec<(u64, String)>>,
        requests: RefCell<u32>,
        // one pull request for each repository, in place of `existing`
        listed: RefCell<BTreeMap<String, PullRequest>>,
        // those opened before under the name of the branch, also by an earlier work: the name finds the last of them
        earlier: Vec<PullRequest>,
        merges: RefCell<Vec<(String, String)>>,
        merge_answers: RefCell<VecDeque<Result<(), HostingError>>>,
        // the hosting acted although its answer says otherwise
        answer_lost: bool,
        // the request that fails for a while, and the one that is refused, counted from the first
        fails_at: Option<u32>,
        refused_at: Option<u32>,
        // the log of a red check fails for a while, at every read but the last
        log_fails: bool,
        // what the operation told its log
        told: RefCell<Vec<String>>,
    }

    impl FakeHosting {
        // counts a request
        fn reached(&self) -> Result<(), HostingError> {
            let mut requests = self.requests.borrow_mut();
            *requests += 1;
            if self.refused_at == Some(*requests) {
                return Err(HostingError::Refused(format!("404 at {requests}")));
            }
            match self.fails_at == Some(*requests) {
                true => Err(HostingError::Transient(format!("502 at {requests}"))),
                false => Ok(()),
            }
        }

        fn poll(&self) -> Result<(PullRequest, Checks), HostingError> {
            let mut polls = self.polls.borrow_mut();
            match polls.len() {
                0 => panic!("no more polls"),
                1 => polls[0].clone(),
                _ => polls.pop_front().unwrap(),
            }
        }
    }

    impl Hosting for FakeHosting {
        fn find_pull_request(
            &self,
            repository: &HostedRepository,
        ) -> Result<Option<PullRequest>, HostingError> {
            self.reached()?;
            if let Some(pull) = self.earlier.last() {
                return Ok(Some(pull.clone()));
            }
            if let Some(pull) = self.listed.borrow().get(&repository.name) {
                return Ok(Some(pull.clone()));
            }
            Ok(self.existing.borrow().clone())
        }

        fn pull_request(
            &self,
            repository: &HostedRepository,
            number: u64,
        ) -> Result<PullRequest, HostingError> {
            self.reached()?;
            if let Some(pull) = self.earlier.iter().find(|pull| pull.number == number) {
                return Ok(pull.clone());
            }
            if let Some(pull) = self.listed.borrow().get(&repository.name) {
                assert_eq!(number, pull.number, "of {}", repository.name);
                return Ok(pull.clone());
            }
            self.poll().map(|(pull, _)| pull)
        }

        fn open_pull_request(
            &self,
            _: &HostedRepository,
            title: &str,
            body: &str,
        ) -> Result<PullRequest, HostingError> {
            let refused = |refusal: &String| Err(HostingError::Refused(refusal.clone()));
            let answer = self
                .reached()
                .and_then(|()| self.open_refusal.as_ref().map_or(Ok(()), refused));
            if answer.is_ok() || self.answer_lost {
                self.opened.borrow_mut().push((title.into(), body.into()));
                *self.existing.borrow_mut() = Some(open(COMMIT));
            }
            answer.map(|()| open(COMMIT))
        }

        fn checks(
            &self,
            _: &HostedRepository,
            _: &str,
            last: bool,
        ) -> Result<Checks, HostingError> {
            self.reached()?;
            match self.poll()?.1 {
                Checks::Red { .. } if self.log_fails && !last => {
                    Err(HostingError::Transient("no log".into()))
                }
                checks => Ok(checks),
            }
        }

        fn reopen_pull_request(
            &self,
            _: &HostedRepository,
            number: u64,
        ) -> Result<PullRequest, HostingError> {
            let answer = self.reached();
            if answer.is_ok() || self.answer_lost {
                self.reopened.borrow_mut().push(number);
                *self.existing.borrow_mut() = Some(open(COMMIT));
            }
            answer.map(|()| open(COMMIT))
        }

        fn merge_pull_request(
            &self,
            repository: &HostedRepository,
            _: u64,
            commit: &str,
        ) -> Result<(), HostingError> {
            let own = || self.merge_answers.borrow_mut().pop_front();
            let answer = self.reached().and_then(|()| own().unwrap_or(Ok(())));
            if answer.is_ok() || self.answer_lost {
                self.merges
                    .borrow_mut()
                    .push((repository.name.clone(), commit.into()));
                let mut listed = self.listed.borrow_mut();
                listed.get_mut(&repository.name).unwrap().state = PullState::Merged;
            }
            answer
        }

        fn base_commit(&self, _: &HostedRepository) -> Result<String, HostingError> {
            self.reached()?;
            Ok(BASE.into())
        }

        fn delete_branch(&self, repository: &HostedRepository) -> Result<(), HostingError> {
            if let Some(refusal) = &self.delete_refusal {
                return Err(HostingError::Refused(refusal.clone()));
            }
            self.deleted.borrow_mut().push(repository.branch.clone());
            Ok(())
        }

        fn close_pull_request(
            &self,
            _: &HostedRepository,
            number: u64,
            comment: &str,
        ) -> Result<(), HostingError> {
            self.reached()?;
            self.closed.borrow_mut().push((number, comment.into()));
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakePublisher {
        answers: VecDeque<Result<(), HostingError>>,
        pushed: Vec<(String, String)>,
    }

    impl Publisher for FakePublisher {
        fn push(
            &mut self,
            _: &str,
            repository: &HostedRepository,
            commit: &str,
        ) -> Result<Result<(), HostingError>, String> {
            self.pushed.push((repository.branch.clone(), commit.into()));
            Ok(self.answers.pop_front().unwrap_or(Ok(())))
        }
    }

    #[derive(Default)]
    struct FakeClock {
        now: Duration,
        sleeps: u32,
        budget: Vec<u64>,
    }

    impl Clock for FakeClock {
        fn elapsed(&self) -> Duration {
            self.now
        }

        fn sleep(&mut self, duration: Duration) {
            self.now += duration;
            self.sleeps += 1;
        }

        // the fake counts a reset in seconds from its own start
        fn wait_for_budget(&mut self, resets_at: u64) {
            self.now = self.now.max(Duration::from_secs(resets_at));
            self.budget.push(resets_at);
        }
    }

    fn open(head: &str) -> PullRequest {
        PullRequest {
            number: 7,
            url: "https://hosting/pull/7".into(),
            state: PullState::Open,
            head: head.into(),
            conflicts: Some(false),
        }
    }

    fn with(state: PullState) -> PullRequest {
        PullRequest {
            state,
            ..open(COMMIT)
        }
    }

    fn request(operation: Operation, description: Option<&str>) -> StepRequest {
        StepRequest {
            work: "w1".into(),
            project: "shop".into(),
            harness: "harness".into(),
            configuration: None,
            step: operation.id().into(),
            kind: StepKind::Operation(operation),
            visit: 2,
            start: Start::First,
            start_reason: StartReason::Round,
            reopen: false,
            waited: Duration::ZERO,
            reason: None,
            answered: Vec::new(),
            repositories: vec![
                StepRepository {
                    name: "api".into(),
                    writable: true,
                    address: "github:owner/api".into(),
                    base: "main".into(),
                    start: Some(BASE.into()),
                    commit: Some(COMMIT.into()),
                    pull_request: None,
                },
                StepRepository {
                    name: "web".into(),
                    writable: false,
                    address: "github:owner/web".into(),
                    base: "main".into(),
                    start: Some(BASE.into()),
                    commit: None,
                    pull_request: None,
                },
            ],
            toolchains: Vec::new(),
            host_tools: Vec::new(),
            folder: description
                .map(|text| FileEntry {
                    path: "steps/pull-request/api.md".into(),
                    content: text.as_bytes().to_vec(),
                })
                .into_iter()
                .collect(),
            standing_answers: String::new(),
            instructions: Vec::new(),
            earlier: Vec::new(),
            skills: Vec::new(),
        }
    }

    const BRANCH: &str = "factory/main/w1";

    fn run(
        hosting: &FakeHosting,
        publisher: &mut FakePublisher,
        clock: &mut FakeClock,
        request: &StepRequest,
    ) -> StepEnd {
        run_with_limit(hosting, publisher, clock, request, 60)
    }

    fn run_with_limit(
        hosting: &FakeHosting,
        publisher: &mut FakePublisher,
        clock: &mut FakeClock,
        request: &StepRequest,
        limit: u64,
    ) -> StepEnd {
        let StepKind::Operation(operation) = request.kind else {
            unreachable!()
        };
        Operations {
            hosting,
            publisher,
            clock,
            waiting: Waiting {
                interval: Duration::from_secs(10),
                limit: Duration::from_secs(limit),
            },
            branch: BRANCH,
            log: &|problem| hosting.told.borrow_mut().push(problem.into()),
        }
        .run(operation, request)
        .unwrap()
    }

    fn verdict(end: &StepEnd) -> &Verdict {
        match end {
            StepEnd::Handed(outcome) => &outcome.verdict,
            other => panic!("expected a result, found {other:?}"),
        }
    }

    fn stop(end: &StepEnd) -> &StopReason {
        match end {
            StepEnd::Stopped(reason) => reason,
            other => panic!("expected a stop, found {other:?}"),
        }
    }

    fn refusal(end: &StepEnd) -> &str {
        match stop(end) {
            StopReason::HostingRefused { cause } => cause,
            other => panic!("expected a refusal, found {other:?}"),
        }
    }

    fn file(end: &StepEnd, path: &str) -> String {
        let StepEnd::Handed(outcome) = end else {
            panic!()
        };
        let file = outcome.files.iter().find(|file| file.path == path).unwrap();
        String::from_utf8_lossy(&file.content).into_owned()
    }

    // a turn that ends on a failure which passes by itself
    fn cut(
        hosting: &FakeHosting,
        publisher: &mut FakePublisher,
        request: &StepRequest,
        cause: &str,
    ) {
        let mut clock = FakeClock::default();
        let end = run(hosting, publisher, &mut clock, request);
        let after = Duration::from_secs(10);
        assert_eq!(end, StepEnd::NotYet { after }, "{cause}");
        assert_eq!(clock.sleeps, 0, "the wait holds no thread");
        assert_eq!(hosting.told.take(), [cause]);
    }

    #[test]
    fn open_pull_request_pushes_the_verified_commit_and_opens_with_the_description() {
        let hosting = FakeHosting::default();
        let mut publisher = FakePublisher::default();
        let end = run(
            &hosting,
            &mut publisher,
            &mut FakeClock::default(),
            &request(
                Operation::OpenPullRequest,
                Some("# Add price alerts\n\nReaders get an email.\n"),
            ),
        );
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(
            publisher.pushed,
            [("factory/main/w1".into(), COMMIT.into())]
        );
        assert_eq!(
            *hosting.opened.borrow(),
            [("Add price alerts".into(), "Readers get an email.".into())]
        );
        assert!(file(&end, PULL_REQUESTS_FILE).contains("api: https://hosting/pull/7 #7"));
    }

    #[test]
    fn open_pull_request_run_twice_only_pushes_again() {
        let hosting = FakeHosting::default();
        let mut publisher = FakePublisher::default();
        let request = request(Operation::OpenPullRequest, Some("Title\n"));
        for _ in 0..2 {
            let end = run(
                &hosting,
                &mut publisher,
                &mut FakeClock::default(),
                &request,
            );
            assert_eq!(verdict(&end), &PASSED);
        }
        assert_eq!(hosting.opened.borrow().len(), 1);
        assert_eq!(publisher.pushed.len(), 2);
    }

    #[test]
    fn open_pull_request_passes_without_a_push_only_on_a_merged_pull_request_of_its_commit() {
        let merged = |head: &str| FakeHosting {
            earlier: vec![PullRequest {
                state: PullState::Merged,
                ..open(head)
            }],
            ..FakeHosting::default()
        };
        let mut request = request(Operation::OpenPullRequest, Some("Title\n"));
        let hosting = merged(COMMIT);
        let mut publisher = FakePublisher::default();
        let end = run(
            &hosting,
            &mut publisher,
            &mut FakeClock::default(),
            &request,
        );
        assert_eq!(verdict(&end), &PASSED);
        assert!(publisher.pushed.is_empty());
        assert!(hosting.opened.borrow().is_empty());

        // the owner merged the recorded one by hand before the work committed again, or an earlier work of the same
        // name left a merged pull request of this branch
        for recorded in [Some(7), None] {
            request.repositories[0].pull_request = recorded;
            let hosting = merged("9999999999999999999999999999999999999999");
            let mut publisher = FakePublisher::default();
            let end = run(
                &hosting,
                &mut publisher,
                &mut FakeClock::default(),
                &request,
            );
            assert_eq!(verdict(&end), &PASSED);
            assert_eq!(publisher.pushed, [(BRANCH.into(), COMMIT.into())]);
            assert_eq!(hosting.opened.borrow().len(), 1);
        }

        // a refused opening beside it stays a refusal: only an open pull request is reused
        let hosting = FakeHosting {
            open_refusal: Some("422 No commits between main and factory/main/w1".into()),
            ..merged("9999999999999999999999999999999999999999")
        };
        let end = run(
            &hosting,
            &mut publisher,
            &mut FakeClock::default(),
            &request,
        );
        assert!(refusal(&end).contains("422 No commits between"));
    }

    // the pull request #7 of api or #9 of web as an operation hands it back
    fn recorded(repository: &str, green: Option<bool>) -> RecordedPullRequest {
        let number = if repository == "web" { 9 } else { 7 };
        RecordedPullRequest {
            repository: repository.into(),
            number,
            url: format!("https://hosting/pull/{number}"),
            green,
        }
    }

    fn pull_requests(end: &StepEnd) -> &[RecordedPullRequest] {
        match end {
            StepEnd::Handed(outcome) => &outcome.pull_requests,
            other => panic!("expected a result, found {other:?}"),
        }
    }

    #[test]
    fn open_pull_request_hands_back_each_pull_request_opened_reused_or_found_merged() {
        for (existing, opened) in [
            (None, 1),
            (Some(open(COMMIT)), 0),
            (Some(with(PullState::Merged)), 0),
        ] {
            let hosting = FakeHosting {
                listed: RefCell::new([("web".into(), of_web(open(WEB_COMMIT)))].into()),
                existing: RefCell::new(existing),
                ..FakeHosting::default()
            };
            let mut request = request(Operation::OpenPullRequest, Some("Title\n"));
            request.repositories[1].writable = true;
            request.repositories[1].commit = Some(WEB_COMMIT.into());
            request.folder.push(FileEntry {
                path: "steps/pull-request/web.md".into(),
                content: b"Title\n".to_vec(),
            });
            let end = run(
                &hosting,
                &mut FakePublisher::default(),
                &mut FakeClock::default(),
                &request,
            );
            assert_eq!(hosting.opened.borrow().len(), opened);
            assert_eq!(
                pull_requests(&end),
                [recorded("api", None), recorded("web", None)]
            );
        }
    }

    // a pull request with the commit of an earlier work
    fn of_earlier_work(number: u64, state: PullState) -> PullRequest {
        PullRequest {
            number,
            state,
            ..open("9999999999999999999999999999999999999999")
        }
    }

    #[test]
    fn a_pull_request_an_earlier_work_left_under_the_same_branch_name_is_not_that_of_the_work() {
        for (first, last) in [
            (PullState::Merged, PullState::Closed),
            (PullState::Closed, PullState::Merged),
        ] {
            let hosting = FakeHosting {
                earlier: vec![of_earlier_work(3, first), of_earlier_work(5, last)],
                polls: RefCell::new([Ok((open(COMMIT), Checks::Green))].into()),
                ..FakeHosting::default()
            };
            let run = |request: &StepRequest| {
                run(
                    &hosting,
                    &mut FakePublisher::default(),
                    &mut FakeClock::default(),
                    request,
                )
            };
            let end = run(&request(Operation::OpenPullRequest, Some("Title\n")));
            assert_eq!(verdict(&end), &PASSED, "beside a {last:?} one");
            assert_eq!(hosting.opened.borrow().len(), 1);
            assert_eq!(pull_requests(&end), [recorded("api", None)]);

            // the engine recorded the number, and the name still finds the last of the earlier work
            let mut request = request(Operation::WaitForChecks, None);
            request.repositories[0].pull_request = Some(7);
            assert_eq!(pull_requests(&run(&request)), [recorded("api", Some(true))]);
            assert_eq!(clean_up(&hosting, &request, false), Vec::<String>::new());
            assert!(hosting.deleted.borrow().is_empty(), "#7 is open");
            assert_eq!(clean_up(&hosting, &request, true), Vec::<String>::new());
            let closed = hosting.closed.borrow();
            assert_eq!(closed.iter().map(|(n, _)| *n).collect::<Vec<_>>(), [7]);
        }
    }

    #[test]
    fn a_later_round_of_open_pull_request_asks_for_the_recorded_pull_request_alone() {
        let push = (BRANCH.to_string(), COMMIT.to_string());
        // open on the commit of the round before, or merged on that of this one
        for (pull, pushed) in [(open(BASE), vec![push]), (with(PullState::Merged), vec![])] {
            let hosting = FakeHosting {
                earlier: vec![of_earlier_work(9, PullState::Closed)],
                polls: RefCell::new([Ok((pull, Checks::Pending))].into()),
                ..FakeHosting::default()
            };
            let mut publisher = FakePublisher::default();
            let mut request = request(Operation::OpenPullRequest, Some("Title\n"));
            request.repositories[0].pull_request = Some(7);
            let end = run(
                &hosting,
                &mut publisher,
                &mut FakeClock::default(),
                &request,
            );
            assert_eq!(pull_requests(&end), [recorded("api", None)]);
            assert!(hosting.opened.borrow().is_empty());
            assert_eq!(publisher.pushed, pushed);
        }
    }

    #[test]
    fn a_pull_request_opened_after_the_recorded_one_was_merged_needs_no_record() {
        // the owner merged #7, the work committed again, and the step that opened #8 stopped or was ended
        let hosting = |later| FakeHosting {
            earlier: vec![
                PullRequest {
                    state: PullState::Merged,
                    ..open(BASE)
                },
                PullRequest { number: 8, ..later },
            ],
            ..FakeHosting::default()
        };
        let mut request = request(Operation::OpenPullRequest, Some("Title\n"));
        request.repositories[0].pull_request = Some(7);

        // a work that walked to its end leaves #8 and its branch to the owner
        for (cancelled, closed) in [(true, vec![8]), (false, vec![])] {
            let hosting = hosting(open(COMMIT));
            assert!(clean_up(&hosting, &request, cancelled).is_empty());
            let numbers: Vec<u64> = hosting.closed.borrow().iter().map(|(n, _)| *n).collect();
            assert_eq!(numbers, closed);
            assert_eq!(hosting.deleted.borrow().len(), closed.len());
        }

        // the owner merged #8 by hand before the retry, or closed it before the work committed once more
        let retry = |later| {
            let hosting = hosting(later);
            let mut publisher = FakePublisher::default();
            let mut clock = FakeClock::default();
            let end = run(&hosting, &mut publisher, &mut clock, &request);
            assert!(publisher.pushed.is_empty(), "{end:?}");
            end
        };
        let merged = retry(with(PullState::Merged));
        assert_eq!(pull_requests(&merged)[0].number, 8);
        let closed = retry(PullRequest {
            state: PullState::Closed,
            ..open("4444")
        });
        let repository = "api".to_string();
        assert_eq!(stop(&closed), &StopReason::PullRequestClosed { repository });

        // a read of #7 or of #8 that fails for a while is no answer that there is none
        for fails_at in [1, 2] {
            let hosting = FakeHosting {
                fails_at: Some(fails_at),
                ..hosting(open(COMMIT))
            };
            let cause = format!("502 at {fails_at}");
            cut(&hosting, &mut FakePublisher::default(), &request, &cause);
        }
    }

    #[test]
    fn a_work_with_no_pull_request_recorded_takes_none_of_an_earlier_work() {
        let none = "the hosting lists no pull request of api from factory/main/w1";
        for state in [PullState::Merged, PullState::Closed] {
            let hosting = FakeHosting {
                earlier: vec![of_earlier_work(3, state)],
                ..FakeHosting::default()
            };
            for operation in [
                Operation::WaitForChecks,
                Operation::WaitForMerge,
                Operation::Merge,
            ] {
                let end = run(
                    &hosting,
                    &mut FakePublisher::default(),
                    &mut FakeClock::default(),
                    &request(operation, None),
                );
                match stop(&end) {
                    StopReason::ChecksWithoutResult { cause } => assert_eq!(cause, none),
                    other => {
                        let cause = format!("{none} (repository api)");
                        assert_eq!(other, &StopReason::HostingRefused { cause });
                    }
                }
            }
            let request = request(Operation::WaitForChecks, None);
            assert_eq!(clean_up(&hosting, &request, false), Vec::<String>::new());
            assert!(hosting.deleted.borrow().is_empty());
        }
    }

    #[test]
    fn open_pull_request_does_not_pass_with_one_line_for_each_thing_that_is_missing() {
        let hosting = FakeHosting::default();
        let mut publisher = FakePublisher::default();
        let mut undescribed = request(Operation::OpenPullRequest, None);
        let end = run(
            &hosting,
            &mut publisher,
            &mut FakeClock::default(),
            &undescribed,
        );
        assert_eq!(
            verdict(&end),
            &Verdict::NotPassed {
                report: OPEN_REPORT.into()
            }
        );
        assert_eq!(
            file(&end, OPEN_REPORT),
            "Open pull request needs `steps/pull-request/api.md` in the work folder: its first line is the title, the rest the description.\n"
        );
        assert!(publisher.pushed.is_empty(), "nothing is published");

        // no commit beyond the base: none recorded, or the start commit of a session that committed nothing
        for commit in [None, Some(BASE.to_string())] {
            undescribed.repositories[0].commit = commit;
            let end = run(
                &hosting,
                &mut publisher,
                &mut FakeClock::default(),
                &undescribed,
            );
            assert_eq!(
                file(&end, OPEN_REPORT),
                "No repository of the work has a recorded commit, so there is no branch to publish.\n"
            );
        }
    }

    #[test]
    fn a_transient_push_failure_is_retried_and_a_refusal_stops_the_work() {
        let hosting = FakeHosting::default();
        let mut publisher = FakePublisher {
            answers: VecDeque::from([
                Err(HostingError::Transient("network".into())),
                Err(HostingError::Transient("502".into())),
                Err(HostingError::Refused("protected branch".into())),
            ]),
            ..FakePublisher::default()
        };
        let request = request(Operation::OpenPullRequest, Some("Title\n"));
        cut(&hosting, &mut publisher, &request, "network");
        cut(&hosting, &mut publisher, &request, "502");
        let mut clock = FakeClock::default();
        let end = run(&hosting, &mut publisher, &mut clock, &request);
        assert!(refusal(&end).contains("protected branch"), "{end:?}");
        assert!(hosting.opened.borrow().is_empty());
        assert!(hosting.told.borrow().is_empty(), "the state names it");
    }

    #[test]
    fn a_refused_pull_request_stops_the_work() {
        // also where the read that looks for one opened meanwhile is refused too
        for refused_at in [None, Some(3)] {
            let hosting = FakeHosting {
                open_refusal: Some("422 base invalid".into()),
                refused_at,
                ..FakeHosting::default()
            };
            let end = run(
                &hosting,
                &mut FakePublisher::default(),
                &mut FakeClock::default(),
                &request(Operation::OpenPullRequest, Some("Title\n")),
            );
            assert!(refusal(&end).contains("422 base invalid"), "{end:?}");
        }
    }

    #[test]
    fn an_opening_whose_answer_was_lost_reuses_the_pull_request_it_opened() {
        let hosting = FakeHosting {
            open_refusal: Some("422 a pull request already exists".into()),
            answer_lost: true,
            ..FakeHosting::default()
        };
        let end = run(
            &hosting,
            &mut FakePublisher::default(),
            &mut FakeClock::default(),
            &request(Operation::OpenPullRequest, Some("Title\n")),
        );
        assert_eq!(verdict(&end), &PASSED);
        assert!(file(&end, PULL_REQUESTS_FILE).contains("api: https://hosting/pull/7 #7"));
    }

    #[test]
    fn a_closed_pull_request_stops_the_work_and_the_retry_opens_it_again() {
        let hosting = FakeHosting {
            existing: RefCell::new(Some(with(PullState::Closed))),
            ..FakeHosting::default()
        };
        let mut publisher = FakePublisher::default();
        let mut request = request(Operation::OpenPullRequest, Some("Title\n"));
        let end = run(
            &hosting,
            &mut publisher,
            &mut FakeClock::default(),
            &request,
        );
        assert_eq!(
            stop(&end),
            &StopReason::PullRequestClosed {
                repository: "api".into()
            }
        );
        assert!(publisher.pushed.is_empty());

        request.reopen = true;
        let end = run(
            &hosting,
            &mut publisher,
            &mut FakeClock::default(),
            &request,
        );
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(*hosting.reopened.borrow(), [7]);
        assert_eq!(publisher.pushed.len(), 1);
        assert!(hosting.opened.borrow().is_empty());
    }

    fn waiting(polls: Vec<Result<(PullRequest, Checks), HostingError>>) -> (StepEnd, FakeClock) {
        waiting_after(polls, 60, 0)
    }

    // the wait with a time limit, after the work already waited `waited` seconds at the step
    fn waiting_after(
        polls: Vec<Result<(PullRequest, Checks), HostingError>>,
        limit: u64,
        waited: u64,
    ) -> (StepEnd, FakeClock) {
        let hosting = FakeHosting {
            existing: RefCell::new(Some(open(COMMIT))),
            polls: RefCell::new(polls.into()),
            ..FakeHosting::default()
        };
        let mut clock = FakeClock::default();
        let mut request = request(Operation::WaitForChecks, None);
        request.waited = Duration::from_secs(waited);
        let end = run_with_limit(
            &hosting,
            &mut FakePublisher::default(),
            &mut clock,
            &request,
            limit,
        );
        (end, clock)
    }

    fn conflicts(end: &StepEnd) -> &[Conflict] {
        match end {
            StepEnd::Handed(outcome) => &outcome.conflicts,
            other => panic!("expected a result, found {other:?}"),
        }
    }

    #[test]
    fn green_checks_pass_after_polling() {
        let (end, clock) = waiting(vec![
            Ok((open(COMMIT), Checks::Pending)),
            Ok((open(COMMIT), Checks::Pending)),
            Ok((open(COMMIT), Checks::Pending)),
            Ok((open(COMMIT), Checks::Pending)),
            Ok((open(COMMIT), Checks::Green)),
        ]);
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(clock.sleeps, 2);
    }

    #[test]
    fn wait_for_checks_hands_back_only_the_checks_it_read() {
        let red = Checks::Red { log: "lint".into() };
        let web = || vec![recorded("web", Some(true))];
        for (api, checks, read) in [
            (
                open(COMMIT),
                vec![Checks::Green, red],
                vec![recorded("api", Some(true)), recorded("web", Some(false))],
            ),
            (with(PullState::Merged), vec![Checks::Green], web()),
            (conflicting(COMMIT), vec![Checks::Green], web()),
        ] {
            let polls = checks.into_iter().map(|checks| Ok((open(COMMIT), checks)));
            let hosting = FakeHosting {
                polls: RefCell::new(polls.collect()),
                ..hosting_two(api, open(WEB_COMMIT))
            };
            let mut request = request(Operation::WaitForChecks, None);
            request.repositories[1].writable = true;
            request.repositories[1].commit = Some(WEB_COMMIT.into());
            let end = run(
                &hosting,
                &mut FakePublisher::default(),
                &mut FakeClock::default(),
                &request,
            );
            assert_eq!(pull_requests(&end), read);
        }
    }

    #[test]
    fn red_checks_do_not_pass_with_the_log() {
        let (end, _) = waiting(vec![Ok((
            open(COMMIT),
            Checks::Red {
                log: "check: failure\nFAIL exists".into(),
            },
        ))]);
        assert_eq!(
            verdict(&end),
            &Verdict::NotPassed {
                report: "checks/api.md".into()
            }
        );
        assert_eq!(
            file(&end, "checks/api.md"),
            format!(
                "# api: the checks of https://hosting/pull/7 at {COMMIT} are red\n\ncheck: failure\nFAIL exists\n"
            )
        );
        assert!(conflicts(&end).is_empty(), "red checks use a round");
    }

    #[test]
    fn red_checks_whose_log_keeps_failing_go_back_without_it_once_the_time_limit_has_run_out() {
        let red = Checks::Red {
            log: "(no log)".into(),
        };
        let hosting = FakeHosting {
            existing: RefCell::new(Some(open(COMMIT))),
            polls: RefCell::new([Ok((open(COMMIT), red))].into()),
            log_fails: true,
            ..FakeHosting::default()
        };
        let mut publisher = FakePublisher::default();
        let mut request = request(Operation::WaitForChecks, None);
        for waited in [0, 59] {
            request.waited = Duration::from_secs(waited);
            cut(&hosting, &mut publisher, &request, "no log");
        }
        request.waited = Duration::from_secs(60);
        let mut clock = FakeClock::default();
        let end = run(&hosting, &mut publisher, &mut clock, &request);
        assert!(file(&end, "checks/api.md").ends_with(" are red\n\n(no log)\n"));
        assert!(conflicts(&end).is_empty(), "red checks use a round");
    }

    #[test]
    fn a_conflict_does_not_pass_with_a_report_of_its_own_and_the_commit_of_the_base() {
        let conflicting = PullRequest {
            conflicts: Some(true),
            ..open(COMMIT)
        };
        let (end, _) = waiting(vec![Ok((conflicting, Checks::Pending))]);
        assert_eq!(
            verdict(&end),
            &Verdict::NotPassed {
                report: "conflicts/api.md".into()
            }
        );
        assert_eq!(
            file(&end, "conflicts/api.md"),
            "# api: the pull request https://hosting/pull/7 conflicts with its base branch main\n\nThe fresh base is `origin/main` in the clone of api: the factory fetched it, and you cannot fetch. Merge it into the branch of the work and resolve the conflict. Only a merge passes; a rebase or an amended commit is refused.\n"
        );
        assert_eq!(
            conflicts(&end),
            [Conflict {
                repository: "api".into(),
                base: "main".into(),
                commit: BASE.into()
            }]
        );
    }

    #[test]
    fn a_conflict_the_hosting_has_not_worked_out_yet_is_waited_for() {
        let unknown = PullRequest {
            conflicts: None,
            ..open(COMMIT)
        };
        let (end, clock) = waiting(vec![
            Ok((unknown.clone(), Checks::Green)),
            Ok((open(COMMIT), Checks::Green)),
            Ok((open(COMMIT), Checks::Green)),
        ]);
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(
            clock.sleeps, 1,
            "green checks do not pass before it is known"
        );

        let (end, _) = waiting(vec![
            Ok((unknown.clone(), Checks::Green)),
            Ok((conflicting(COMMIT), Checks::Green)),
        ]);
        assert_eq!(
            verdict(&end),
            &Verdict::NotPassed {
                report: "conflicts/api.md".into()
            }
        );

        let (end, _) = waiting(vec![
            Ok((unknown.clone(), Checks::Green)),
            Err(HostingError::Transient("502".into())),
        ]);
        assert!(matches!(end, StepEnd::NotYet { .. }), "{end:?}");

        // a limit that ran out before the first poll ends no wait on the answer that only asked
        let (end, clock) = waiting_after(
            vec![
                Ok((unknown.clone(), Checks::Green)),
                Ok((open(COMMIT), Checks::Green)),
            ],
            60,
            60,
        );
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(clock.sleeps, 1);

        let (end, _) = waiting(vec![Ok((unknown, Checks::Green))]);
        assert_eq!(
            stop(&end),
            &StopReason::ChecksWithoutResult {
                cause: "the checks of api did not end within the limit of 60 s".into()
            },
            "a conflict that stays unknown"
        );
    }

    #[test]
    fn a_pull_request_closed_by_hand_stops_the_work() {
        let (end, _) = waiting(vec![Ok((with(PullState::Closed), Checks::Pending))]);
        assert_eq!(
            stop(&end),
            &StopReason::PullRequestClosed {
                repository: "api".into()
            }
        );
    }

    #[test]
    fn a_retry_of_the_wait_opens_a_closed_pull_request_again() {
        let hosting = FakeHosting {
            existing: RefCell::new(Some(with(PullState::Closed))),
            polls: RefCell::new(vec![Ok((open(COMMIT), Checks::Green))].into()),
            ..FakeHosting::default()
        };
        let mut request = request(Operation::WaitForChecks, None);
        request.reopen = true;
        let end = run(
            &hosting,
            &mut FakePublisher::default(),
            &mut FakeClock::default(),
            &request,
        );
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(*hosting.reopened.borrow(), [7]);
    }

    #[test]
    fn a_wait_with_no_pull_request_stops_the_work() {
        let hosting = FakeHosting::default();
        let end = run(
            &hosting,
            &mut FakePublisher::default(),
            &mut FakeClock::default(),
            &request(Operation::WaitForChecks, None),
        );
        assert_eq!(
            stop(&end),
            &StopReason::ChecksWithoutResult {
                cause: "the hosting lists no pull request of api from factory/main/w1".into()
            }
        );
    }

    #[test]
    fn a_pull_request_merged_by_hand_passes_the_wait() {
        let (end, _) = waiting(vec![Ok((with(PullState::Merged), Checks::Pending))]);
        assert_eq!(verdict(&end), &PASSED);
    }

    // one poll of Wait for merge with the pull request the hosting lists
    fn waiting_for_merge(existing: Option<PullRequest>, reopen: bool) -> (StepEnd, FakeHosting) {
        let hosting = FakeHosting {
            existing: RefCell::new(existing),
            ..FakeHosting::default()
        };
        let mut clock = FakeClock::default();
        let mut request = request(Operation::WaitForMerge, None);
        request.reopen = reopen;
        let end = run(
            &hosting,
            &mut FakePublisher::default(),
            &mut clock,
            &request,
        );
        assert_eq!(clock.sleeps, 0, "a poll of Wait for merge holds no walker");
        (end, hosting)
    }

    #[test]
    fn an_open_pull_request_lets_the_walker_go_until_the_next_poll() {
        let (end, _) = waiting_for_merge(Some(open(COMMIT)), false);
        assert_eq!(
            end,
            StepEnd::NotYet {
                after: Duration::from_secs(10)
            }
        );
    }

    #[test]
    fn a_merged_pull_request_passes_wait_for_merge() {
        let (end, _) = waiting_for_merge(Some(with(PullState::Merged)), false);
        assert_eq!(verdict(&end), &PASSED);
    }

    #[test]
    fn a_pull_request_closed_by_hand_stops_wait_for_merge_and_a_retry_opens_it_again() {
        let (end, _) = waiting_for_merge(Some(with(PullState::Closed)), false);
        assert_eq!(
            stop(&end),
            &StopReason::PullRequestClosed {
                repository: "api".into()
            }
        );
        let (end, hosting) = waiting_for_merge(Some(with(PullState::Closed)), true);
        assert!(matches!(end, StepEnd::NotYet { .. }), "{end:?}");
        assert_eq!(*hosting.reopened.borrow(), [7]);
    }

    #[test]
    fn wait_for_merge_with_no_pull_request_stops_the_work() {
        let (end, _) = waiting_for_merge(None, false);
        assert_eq!(
            refusal(&end),
            "the hosting lists no pull request of api from factory/main/w1 (repository api)"
        );
    }

    #[test]
    fn wait_for_merge_with_nothing_published_passes() {
        let hosting = FakeHosting::default();
        let mut request = request(Operation::WaitForMerge, None);
        request.repositories[0].commit = None;
        let end = run(
            &hosting,
            &mut FakePublisher::default(),
            &mut FakeClock::default(),
            &request,
        );
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(*hosting.requests.borrow(), 0);
    }

    const WEB_COMMIT: &str = "3333333333333333333333333333333333333333";

    fn of_web(pull: PullRequest) -> PullRequest {
        PullRequest {
            number: 9,
            url: "https://hosting/pull/9".into(),
            ..pull
        }
    }

    // a hosting with the pull request #7 in api and #9 in web
    fn hosting_two(api: PullRequest, web: PullRequest) -> FakeHosting {
        FakeHosting {
            listed: RefCell::new([("api".into(), api), ("web".into(), of_web(web))].into()),
            ..FakeHosting::default()
        }
    }

    // the step Merge of a work that writes to api and to web, in this order
    fn merging(hosting: &FakeHosting, reopen: bool) -> (StepEnd, FakeClock) {
        let mut clock = FakeClock::default();
        let mut request = request(Operation::Merge, None);
        request.reopen = reopen;
        request.repositories[1].writable = true;
        request.repositories[1].commit = Some(WEB_COMMIT.into());
        request.repositories[0].pull_request = Some(7);
        request.repositories[1].pull_request = Some(9);
        let end = run(hosting, &mut FakePublisher::default(), &mut clock, &request);
        (end, clock)
    }

    fn merged(hosting: &FakeHosting) -> Vec<String> {
        let merges = hosting.merges.borrow();
        merges.iter().map(|(name, _)| name.clone()).collect()
    }

    fn conflicting(head: &str) -> PullRequest {
        PullRequest {
            conflicts: Some(true),
            ..open(head)
        }
    }

    fn incomplete(cause: &str) -> StopReason {
        StopReason::MergeIncomplete {
            repository: "api".into(),
            cause: cause.into(),
        }
    }

    #[test]
    fn merge_merges_each_verified_commit_in_the_order_of_the_repositories() {
        let hosting = hosting_two(open(COMMIT), open(WEB_COMMIT));
        let (end, clock) = merging(&hosting, false);
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(
            *hosting.merges.borrow(),
            [
                ("api".into(), COMMIT.into()),
                ("web".into(), WEB_COMMIT.into())
            ]
        );
        assert_eq!(clock.sleeps, 0, "no wait between them");
    }

    #[test]
    fn merge_passes_a_pull_request_merged_by_hand_and_a_work_with_nothing_published() {
        let hosting = hosting_two(with(PullState::Merged), open(WEB_COMMIT));
        let (end, _) = merging(&hosting, false);
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(merged(&hosting), ["web"]);

        let hosting = FakeHosting::default();
        let mut request = request(Operation::Merge, None);
        request.repositories[0].commit = None;
        let end = run(
            &hosting,
            &mut FakePublisher::default(),
            &mut FakeClock::default(),
            &request,
        );
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(*hosting.requests.borrow(), 0);
    }

    #[test]
    fn a_conflict_before_the_first_merge_sends_the_work_back_and_merges_nothing() {
        let hosting = hosting_two(open(COMMIT), conflicting(WEB_COMMIT));
        let (end, _) = merging(&hosting, false);
        assert_eq!(
            verdict(&end),
            &Verdict::NotPassed {
                report: "conflicts/web.md".into()
            }
        );
        assert!(file(&end, "conflicts/web.md").contains("Only a merge passes"));
        assert_eq!(
            conflicts(&end),
            [Conflict {
                repository: "web".into(),
                base: "main".into(),
                commit: BASE.into()
            }]
        );
        assert!(merged(&hosting).is_empty());
    }

    #[test]
    fn a_conflict_after_the_first_merge_stops_the_work() {
        let hosting = hosting_two(with(PullState::Merged), conflicting(WEB_COMMIT));
        let (end, _) = merging(&hosting, false);
        assert_eq!(
            stop(&end),
            &incomplete(
                "the pull request https://hosting/pull/9 conflicts with its base branch main (repository web)"
            )
        );
    }

    #[test]
    fn merge_lets_the_walker_go_until_the_hosting_knows_of_every_conflict() {
        let unknown = PullRequest {
            conflicts: None,
            ..open(COMMIT)
        };
        let hosting = hosting_two(unknown, conflicting(WEB_COMMIT));
        let (end, clock) = merging(&hosting, false);
        assert_eq!(
            end,
            StepEnd::NotYet {
                after: Duration::from_secs(10)
            }
        );
        assert!(merged(&hosting).is_empty());
        assert_eq!(clock.sleeps, 0);
    }

    #[test]
    fn a_branch_moved_under_the_factory_is_a_refusal_and_merges_nothing() {
        let hosting = hosting_two(open(COMMIT), open("4444"));
        let (end, _) = merging(&hosting, false);
        assert!(refusal(&end).contains("moved under the factory"), "{end:?}");
        assert!(merged(&hosting).is_empty());
    }

    #[test]
    fn a_closed_pull_request_stops_merge_and_a_retry_opens_it_again() {
        let closed = || hosting_two(open(COMMIT), with(PullState::Closed));
        let hosting = closed();
        let (end, _) = merging(&hosting, false);
        assert_eq!(
            stop(&end),
            &StopReason::PullRequestClosed {
                repository: "web".into()
            }
        );
        assert!(merged(&hosting).is_empty());

        let hosting = closed();
        merging(&hosting, true);
        assert_eq!(*hosting.reopened.borrow(), [9]);

        let hosting = hosting_two(with(PullState::Merged), with(PullState::Closed));
        let (end, _) = merging(&hosting, false);
        assert_eq!(
            stop(&end),
            &incomplete("the pull request of web was closed without a merge")
        );
    }

    #[test]
    fn a_refusal_of_the_first_merge_is_a_refusal_and_a_later_one_an_incomplete_merge() {
        let refused = || Err(HostingError::Refused("405 protected".into()));
        // the read that looks whether it was merged meanwhile is refused too
        let hosting = FakeHosting {
            refused_at: Some(4),
            ..hosting_two(open(COMMIT), open(WEB_COMMIT))
        };
        hosting.merge_answers.borrow_mut().push_back(refused());
        let (end, _) = merging(&hosting, false);
        assert_eq!(refusal(&end), "405 protected (repository api)");
        assert!(merged(&hosting).is_empty(), "web is not tried");

        let hosting = hosting_two(open(COMMIT), open(WEB_COMMIT));
        hosting
            .merge_answers
            .borrow_mut()
            .extend([Ok(()), refused()]);
        let (end, _) = merging(&hosting, false);
        assert_eq!(stop(&end), &incomplete("405 protected (repository web)"));

        let (end, _) = merging(&hosting, false);
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(
            merged(&hosting),
            ["api", "web"],
            "a retry merges only what is not merged yet"
        );
    }

    #[test]
    fn a_merge_whose_answer_was_lost_counts_as_merged() {
        let hosting = FakeHosting {
            answer_lost: true,
            ..hosting_two(open(COMMIT), with(PullState::Merged))
        };
        hosting
            .merge_answers
            .borrow_mut()
            .push_back(Err(HostingError::Refused("405 not mergeable".into())));
        let (end, _) = merging(&hosting, false);
        assert_eq!(verdict(&end), &PASSED);
    }

    #[test]
    fn checks_past_the_time_limit_stop_the_work() {
        let (end, clock) = waiting(vec![Ok((open(COMMIT), Checks::Pending))]);
        assert_eq!(
            stop(&end),
            &StopReason::ChecksWithoutResult {
                cause: "the checks of api did not end within the limit of 60 s".into()
            }
        );
        assert_eq!(clock.now, Duration::from_secs(60));
    }

    #[test]
    fn the_time_limit_counts_from_the_event_that_set_the_work_waiting() {
        let (end, clock) = waiting_after(vec![Ok((open(COMMIT), Checks::Pending))], 60, 40);
        assert_eq!(
            stop(&end),
            &StopReason::ChecksWithoutResult {
                cause: "the checks of api did not end within the limit of 60 s".into()
            }
        );
        assert_eq!(clock.now, Duration::from_secs(20));
    }

    #[test]
    fn an_empty_list_of_checks_waits_300_seconds_and_then_stops_the_work() {
        let (end, clock) = waiting_after(vec![Ok((open(COMMIT), Checks::Unlisted))], 3600, 100);
        assert_eq!(
            stop(&end),
            &StopReason::ChecksWithoutResult {
                cause: format!("the hosting lists no check for the commit {COMMIT} of api")
            }
        );
        assert_eq!(clock.now, Duration::from_secs(200));
    }

    #[test]
    fn checks_listed_within_300_seconds_are_waited_for() {
        // the fake gives one entry to the pull request and one to the checks of each poll
        let mut polls = vec![Ok((open(COMMIT), Checks::Unlisted)); 50];
        polls.push(Ok((open(COMMIT), Checks::Green)));
        let (end, clock) = waiting_after(polls, 3600, 0);
        assert_eq!(verdict(&end), &PASSED);
        assert!(clock.now > Duration::from_secs(200) && clock.now < UNLISTED_LIMIT);
    }

    #[test]
    fn a_time_limit_below_300_seconds_ends_an_empty_wait_with_its_own_reason() {
        let (end, _) = waiting_after(vec![Ok((open(COMMIT), Checks::Unlisted))], 60, 0);
        assert_eq!(
            stop(&end),
            &StopReason::ChecksWithoutResult {
                cause: "the checks of api did not end within the limit of 60 s".into()
            }
        );
    }

    #[test]
    fn checks_ended_with_no_result_stop_the_work_with_no_round() {
        let checks = Checks::NoResult {
            checks: "build cancelled".into(),
        };
        let (end, _) = waiting(vec![Ok((open(COMMIT), checks))]);
        assert_eq!(
            stop(&end),
            &StopReason::ChecksWithoutResult {
                cause: "the checks of api ended with no result: build cancelled".into()
            }
        );
    }

    #[test]
    fn a_branch_moved_under_the_factory_is_a_refusal() {
        let (end, _) = waiting(vec![Ok((open("2222"), Checks::Pending))]);
        assert!(refusal(&end).contains("moved under the factory"));
    }

    #[test]
    fn a_failure_for_a_while_at_any_request_ends_the_turn_and_the_next_turn_does_the_step() {
        let polled = |existing, pull| FakeHosting {
            existing: RefCell::new(Some(existing)),
            polls: RefCell::new([Ok((pull, Checks::Green))].into()),
            ..FakeHosting::default()
        };
        let green = || polled(open(COMMIT), open(COMMIT));
        let conflict = || polled(open(COMMIT), conflicting(COMMIT));
        let closed = || polled(with(PullState::Closed), open(COMMIT));
        let cases: [(Operation, bool, &dyn Fn() -> FakeHosting); 9] = [
            (Operation::OpenPullRequest, false, &FakeHosting::default),
            (Operation::OpenPullRequest, true, &closed),
            (Operation::WaitForChecks, false, &green),
            (Operation::WaitForChecks, false, &conflict),
            (Operation::WaitForChecks, true, &closed),
            (Operation::WaitForMerge, false, &|| {
                hosting_two(with(PullState::Merged), with(PullState::Merged))
            }),
            (Operation::WaitForMerge, true, &closed),
            (Operation::Merge, false, &|| {
                hosting_two(open(COMMIT), open(WEB_COMMIT))
            }),
            (Operation::Merge, false, &|| {
                hosting_two(open(COMMIT), conflicting(WEB_COMMIT))
            }),
        ];
        for (operation, reopen, hosting) in cases {
            let undisturbed = hosting();
            let mut request = request(operation, Some("Title\n"));
            request.reopen = reopen;
            // past the time limit of the checks, which only an answer of the hosting ends
            request.waited = Duration::from_secs(60);
            if undisturbed.listed.borrow().contains_key("web") {
                request.repositories[1].writable = true;
                request.repositories[1].commit = Some(WEB_COMMIT.into());
            }
            let turn = |hosting: &FakeHosting, publisher: &mut FakePublisher| {
                run(hosting, publisher, &mut FakeClock::default(), &request)
            };
            let end = turn(&undisturbed, &mut FakePublisher::default());
            let requests = undisturbed.requests.take();
            assert!(requests > 1, "{operation:?}: {end:?}");
            // the hosting did nothing, or it did what it was asked and only its answer was lost
            for (fails_at, answer_lost) in (1..=requests).flat_map(|at| [(at, false), (at, true)]) {
                let hosting = FakeHosting {
                    fails_at: Some(fails_at),
                    answer_lost,
                    ..hosting()
                };
                let mut publisher = FakePublisher::default();
                let cause = format!("502 at {fails_at}");
                cut(&hosting, &mut publisher, &request, &cause);
                assert_eq!(turn(&hosting, &mut publisher), end, "{operation:?} {cause}");
                // once, however many turns it took
                assert_eq!(hosting.opened, undisturbed.opened);
                assert_eq!(hosting.reopened, undisturbed.reopened);
                assert_eq!(hosting.merges, undisturbed.merges);
                // the first request comes before the push and the second after it
                let pushes = match operation {
                    Operation::OpenPullRequest => fails_at as usize,
                    _ => 0,
                };
                let push = (BRANCH.to_string(), COMMIT.to_string());
                assert_eq!(publisher.pushed, vec![push; pushes]);
            }
        }
    }

    #[test]
    fn a_refusal_stops_no_work_while_the_read_that_follows_it_fails() {
        // the request took place and its answer was lost, so the hosting refuses another
        for (operation, hosting) in [
            (
                Operation::OpenPullRequest,
                FakeHosting {
                    open_refusal: Some("422 a pull request already exists".into()),
                    ..FakeHosting::default()
                },
            ),
            (
                Operation::Merge,
                FakeHosting {
                    listed: RefCell::new([("api".into(), open(COMMIT))].into()),
                    merge_answers: RefCell::new(
                        [Err(HostingError::Refused("405 not mergeable".into()))].into(),
                    ),
                    ..FakeHosting::default()
                },
            ),
        ] {
            let hosting = FakeHosting {
                answer_lost: true,
                fails_at: Some(3),
                ..hosting
            };
            let mut publisher = FakePublisher::default();
            let request = request(operation, Some("Title\n"));
            cut(&hosting, &mut publisher, &request, "502 at 3");
            let mut clock = FakeClock::default();
            let end = run(&hosting, &mut publisher, &mut clock, &request);
            assert_eq!(verdict(&end), &PASSED);
            let done = hosting.opened.borrow().len() + hosting.merges.borrow().len();
            assert_eq!(done, 1);
        }
    }

    #[test]
    fn a_merge_cut_by_a_failure_verifies_every_pull_request_again_before_it_merges() {
        let moved = format!(
            "the branch {BRANCH} moved under the factory: the pull request holds 4444, the factory verified {WEB_COMMIT} (repository web)"
        );
        // at the merge of api, and at that of web after api was merged
        for (fails_at, before, stopped) in [
            (
                3,
                vec![],
                StopReason::HostingRefused {
                    cause: moved.clone(),
                },
            ),
            (4, vec!["api"], incomplete(&moved)),
        ] {
            let hosting = FakeHosting {
                fails_at: Some(fails_at),
                ..hosting_two(open(COMMIT), open(WEB_COMMIT))
            };
            let (end, _) = merging(&hosting, false);
            assert!(matches!(end, StepEnd::NotYet { .. }), "{end:?}");
            assert_eq!(merged(&hosting), before);

            hosting.listed.borrow_mut().get_mut("web").unwrap().head = "4444".into();
            let (end, _) = merging(&hosting, false);
            assert_eq!(stop(&end), &stopped);
            assert_eq!(merged(&hosting), before);
        }
    }

    #[test]
    fn a_spent_budget_is_waited_out_until_the_reset_the_hosting_names() {
        let spent = Err(HostingError::Spent { resets_at: 45 });
        let (end, clock) = waiting(vec![
            spent.clone(),
            spent,
            Ok((open(COMMIT), Checks::Green)),
            Ok((open(COMMIT), Checks::Green)),
        ]);
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(clock.budget, vec![45, 45]);
        assert_eq!(clock.sleeps, 0, "no polling interval on top of the reset");
    }

    #[test]
    fn the_time_limit_keeps_counting_while_the_budget_is_waited_out() {
        let (end, clock) = waiting(vec![
            Err(HostingError::Spent { resets_at: 100 }),
            Ok((open(COMMIT), Checks::Pending)),
        ]);
        assert_eq!(
            stop(&end),
            &StopReason::ChecksWithoutResult {
                cause: "the checks of api did not end within the limit of 60 s".into()
            }
        );
        assert_eq!(clock.now, Duration::from_secs(100));
    }

    #[test]
    fn a_repository_with_no_address_on_github_leaves_the_work_waiting() {
        let mut request = request(Operation::OpenPullRequest, Some("Title\n"));
        request.repositories[0].address = "gitlab:owner/api".into();
        let outcome = Operations {
            hosting: &FakeHosting::default(),
            publisher: &mut FakePublisher::default(),
            clock: &mut FakeClock::default(),
            waiting: Waiting {
                interval: Duration::from_secs(1),
                limit: Duration::from_secs(1),
            },
            branch: BRANCH,
            log: &|_| {},
        }
        .run(Operation::OpenPullRequest, &request);
        assert_eq!(
            outcome.unwrap_err(),
            "the repository api has no address on GitHub"
        );
    }

    fn clean_up(hosting: &FakeHosting, request: &StepRequest, cancelled: bool) -> Vec<String> {
        Operations {
            hosting,
            publisher: &mut FakePublisher::default(),
            clock: &mut FakeClock::default(),
            waiting: Waiting {
                interval: Duration::from_secs(1),
                limit: Duration::from_secs(1),
            },
            branch: BRANCH,
            log: &|_| {},
        }
        .clean_up(&request.work, &request.repositories, cancelled)
    }

    #[test]
    fn cleanup_deletes_the_remote_branch_only_where_the_pull_request_was_merged() {
        let request = request(Operation::WaitForChecks, None);
        for (state, deleted) in [(PullState::Merged, 1), (PullState::Open, 0)] {
            let hosting = FakeHosting {
                existing: RefCell::new(Some(with(state))),
                ..FakeHosting::default()
            };
            assert!(clean_up(&hosting, &request, false).is_empty());
            assert_eq!(hosting.deleted.borrow().len(), deleted);
            assert!(hosting.closed.borrow().is_empty());
        }
    }

    #[test]
    fn cleanup_touches_only_the_repositories_the_work_published_in() {
        let mut request = request(Operation::WaitForChecks, None);
        request.repositories[0].pull_request = Some(7);
        // the work committed nothing in web, where an earlier work left a pull request open
        let web = &mut request.repositories[1];
        web.writable = true;
        web.commit = web.start.clone();
        let hosting = hosting_two(open(COMMIT), of_earlier_work(9, PullState::Open));
        // a later round committed in a repository with no hosting, where Open pull request refused
        let tools = StepRepository {
            name: "tools".into(),
            address: "/srv/tools.git".into(),
            pull_request: None,
            ..request.repositories[0].clone()
        };
        request.repositories.insert(0, tools);
        assert_eq!(clean_up(&hosting, &request, true), Vec::<String>::new());
        let closed = hosting.closed.borrow();
        assert_eq!(closed.iter().map(|(n, _)| *n).collect::<Vec<_>>(), [7]);
        assert_eq!(*hosting.deleted.borrow(), [BRANCH]);
    }

    #[test]
    fn cleanup_of_a_work_the_owner_ended_closes_its_pull_request_and_deletes_its_branch() {
        let request = request(Operation::WaitForChecks, None);
        let clean_up = |hosting: &FakeHosting| clean_up(hosting, &request, true);
        for (pull, closed) in [
            (Some(open(COMMIT)), 1),
            // of a step that stopped before its record, and the work has committed since
            (Some(open(BASE)), 1),
            (Some(with(PullState::Closed)), 0),
            (None, 0),
        ] {
            let hosting = FakeHosting {
                existing: RefCell::new(pull),
                ..FakeHosting::default()
            };
            assert_eq!(clean_up(&hosting), Vec::<String>::new());
            assert_eq!(hosting.closed.borrow().len(), closed);
            assert_eq!(
                *hosting.deleted.borrow(),
                ["factory/main/w1"],
                "only the writable api"
            );
        }
        let hosting = FakeHosting {
            existing: RefCell::new(Some(open(COMMIT))),
            ..FakeHosting::default()
        };
        clean_up(&hosting);
        assert_eq!(
            hosting.closed.borrow()[0],
            (7, "The work w1 was ended in the factory.".into())
        );

        let refusing = FakeHosting {
            delete_refusal: Some("the hosting answered 403".into()),
            ..FakeHosting::default()
        };
        assert_eq!(
            clean_up(&refusing),
            ["the branch factory/main/w1 of api stayed: the hosting answered 403"]
        );
    }

    #[test]
    fn a_cleanup_the_hosting_cuts_short_names_the_pull_request_and_the_branch_that_stayed() {
        let maybe = "a pull request of api from factory/main/w1 may still be open: 502 at 1";
        let stayed = "the pull request https://hosting/pull/7 of api stayed open: 502 at 2";
        let branch = |at| format!("the branch factory/main/w1 of api stayed: 502 at {at}");
        for (recorded, cancelled, fails_at, pull) in [
            // the search fails, also for one that no step recorded
            (Some(7), true, 1, Some(maybe)),
            (None, true, 1, Some(maybe)),
            // the open one of a work that walked its flow passes to the owner
            (Some(7), false, 1, None),
            // the closing fails
            (Some(7), true, 2, Some(stayed)),
        ] {
            let mut request = request(Operation::WaitForMerge, None);
            request.repositories[0].pull_request = recorded;
            let hosting = FakeHosting {
                existing: RefCell::new(Some(open(COMMIT))),
                polls: RefCell::new([Ok((open(COMMIT), Checks::Green))].into()),
                fails_at: Some(fails_at),
                ..FakeHosting::default()
            };
            let mut left: Vec<String> = pull.map(str::to_string).into_iter().collect();
            left.push(branch(fails_at));
            assert_eq!(clean_up(&hosting, &request, cancelled), left);
            assert!(hosting.closed.borrow().is_empty() && hosting.deleted.borrow().is_empty());
        }
    }
}
