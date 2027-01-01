use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use domain::{Conflict, Operation, RecordedPullRequest, RecordedReview, StopReason, Verdict};

use crate::{FileEntry, StepEnd, StepOutcome, StepRepository, StepRequest};

pub const PULL_REQUESTS_FILE: &str = "pull-requests.md";
const OPEN_REPORT: &str = "open-pull-request.md";
// an empty list of checks counts as not yet this long, fixed in the factory
const UNLISTED_LIMIT: Duration = Duration::from_secs(300);
// the most characters the hosting takes in the title and in the description of a pull request
const TITLE_LIMIT: usize = 256;
const DESCRIPTION_LIMIT: usize = 65_536;
// what stands above the links to the other pull requests of the work in a description
const LINKS: &str = "---\nOther pull requests of this work:\n";

// The places among the files of the factory whose whole state an operation leaves at its result.
pub fn report_places(operation: Operation) -> &'static [&'static str] {
    match operation {
        Operation::OpenPullRequest => &[OPEN_REPORT],
        Operation::WaitForChecks => &["checks/", "conflicts/", "reviews/"],
        Operation::WaitForMerge | Operation::Merge => &["conflicts/", "reviews/"],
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
    // the description as it stands on the hosting
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checks {
    Pending,
    // the hosting lists no check for the commit
    Unlisted,
    Green,
    Red { checks: Vec<RedCheck> },
    // every check ended and none is red, but these gave no result
    NoResult { checks: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedCheck {
    // its section of the report, but for the log
    pub section: String,
    // the job whose log ends the section; a commit status has none
    pub job: Option<u64>,
}

// A review that approves or requests changes, and one of these that was dismissed since.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Review {
    pub id: u64,
    pub reviewer: String,
    pub requests_changes: bool,
    // an owner, a member or a collaborator of the repository, since anybody may review in a public one
    pub trusted: bool,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewComment {
    // the number of the review it belongs to
    pub review: u64,
    pub path: String,
    // none for a comment on the whole file
    pub line: Option<u64>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostingError {
    Transient(String),
    Refused(String),
    // a push that never reached the hosting, since this machine lost the commit
    Lost(String),
    // refused for want of a working login of `gh` on this machine
    Login(String),
    // no request is left until `resets_at`, in seconds since the Unix epoch, as the hosting names it
    Spent { resets_at: u64 },
}

impl std::fmt::Display for HostingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HostingError::Transient(problem)
            | HostingError::Refused(problem)
            | HostingError::Lost(problem)
            | HostingError::Login(problem) => f.write_str(problem),
            HostingError::Spent { .. } => f.write_str("the request budget of the hosting is spent"),
        }
    }
}

// What a repository on the hosting holds under the names of the branches of works.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Published {
    // each branch with the commit at its tip
    pub branches: Vec<(String, String)>,
    pub pull_requests: Vec<PublishedPullRequest>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedPullRequest {
    pub branch: String,
    pub number: u64,
    pub url: String,
    // the time it was opened, as `2026-12-01T10:15:00Z`
    pub opened: String,
}

// why the cleanup leaves what stands under the name of the branch where the work never pushed
const NOT_OF_WORK: &str = "it holds commits that are not of this work";
// why the cleanup of a work that had ended in a restored backup leaves the hosting as it is
const NOT_AGAIN: &str = "the backup that was restored does not say whether this cleanup ran, and it runs no second time";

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
    // sets the description of an open pull request and leaves its title
    fn describe_pull_request(
        &self,
        repository: &HostedRepository,
        number: u64,
        body: &str,
    ) -> Result<(), HostingError>;
    // merges with a merge commit, and only while `commit` is the head of the pull request
    fn merge_pull_request(
        &self,
        repository: &HostedRepository,
        number: u64,
        commit: &str,
    ) -> Result<(), HostingError>;
    // whether the base branch, or a commit in its place, holds the commit, which the hosting may not have
    fn on_base(&self, repository: &HostedRepository, commit: &str) -> Result<bool, HostingError>;
    // the commit at the tip of the branch of this name, `None` where there is no such branch
    fn tip(
        &self,
        repository: &HostedRepository,
        branch: &str,
    ) -> Result<Option<String>, HostingError>;
    fn checks(&self, repository: &HostedRepository, commit: &str) -> Result<Checks, HostingError>;
    // The sections of red checks with their logs. A log that fails for a while fails the read, but the `last` read
    // leaves a sentence in its place.
    fn red_log(
        &self,
        repository: &HostedRepository,
        checks: &[RedCheck],
        last: bool,
    ) -> Result<String, HostingError>;
    // the oldest first
    fn reviews(
        &self,
        repository: &HostedRepository,
        number: u64,
    ) -> Result<Vec<Review>, HostingError>;
    // those of every review of the pull request
    fn review_comments(
        &self,
        repository: &HostedRepository,
        number: u64,
    ) -> Result<Vec<ReviewComment>, HostingError>;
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
        request: &StepRequest,
        repository: &HostedRepository,
        commit: &str,
    ) -> Result<Result<(), HostingError>, String>;
}

// The request budget of the login that the factory acts as. What the hosting says of it to one work holds for all.
// shortcut: one time for whichever account of `gh` is active, so after `gh auth switch` every work still waits for the
// reset of the account before; keep it by account, and wake the works that wait, once an owner switches during a wait
#[derive(Default)]
pub struct Budget {
    // one second past the reset of a spent one, since the hosting names it to the second
    opens_at: AtomicU64,
}

impl Budget {
    // the reset that a request waits for at `now`, both in seconds since the Unix epoch
    pub fn spent(&self, now: u64) -> Option<u64> {
        let opens_at = self.opens_at.load(Ordering::SeqCst);
        (now < opens_at).then(|| opens_at - 1)
    }

    // of two resets the later one holds, so that no request goes out before either
    pub fn spend(&self, resets_at: u64) {
        self.opens_at
            .fetch_max(resets_at.saturating_add(1), Ordering::SeqCst);
    }

    // The answer of the hosting, which is asked for nothing while the budget is spent.
    // shortcut: a call of several requests looks at the budget before the first one alone, so one on its way as another
    // work finds it spent goes on until the hosting refuses it too; look before each one once a limit lets some pass
    pub fn answered<T>(
        &self,
        now: &dyn Fn() -> u64,
        call: impl FnOnce() -> Result<T, HostingError>,
    ) -> Result<T, HostingError> {
        if let Some(resets_at) = self.spent(now()) {
            return Err(HostingError::Spent { resets_at });
        }
        let answer = call();
        if let Err(HostingError::Spent { resets_at }) = answer {
            self.spend(resets_at);
        }
        answer
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Waiting {
    pub interval: Duration,
    pub limit: Duration,
}

// What the turns of one visit of an operation leave for its next one, in the memory of the engine alone.
#[derive(Default)]
pub struct Remembered {
    // the number of the pull request that a turn saw open, by repository
    open: BTreeMap<String, u64>,
    // the pull request that a turn last found open or merged, by repository, with the checks it read
    found: BTreeMap<String, RecordedPullRequest>,
    // the repositories in which a push passed
    pushed: BTreeSet<String>,
    // when a turn of Open pull request first found the pull request open and behind its push, by repository
    behind: BTreeMap<String, u64>,
    // whether the last poll of Wait for checks found every check green
    green: bool,
    // the repositories whose conflict that poll only asked for, as the hosting had not worked it out
    asked: BTreeSet<String>,
    // the repositories whose log of red checks failed at a poll past the time limit
    unread: BTreeSet<String>,
}

pub struct Operations<'a, H, P> {
    pub hosting: &'a H,
    pub publisher: &'a mut P,
    pub budget: &'a Budget,
    // the time in seconds since the Unix epoch
    pub now: &'a dyn Fn() -> u64,
    pub remembered: &'a mut Remembered,
    pub waiting: Waiting,
    // the name of the work branch, `factory/<instance>/<work>`
    pub branch: &'a str,
    // told why a turn ends on a failure that passes by itself or on the spent budget, and how long the step waits
    pub log: &'a dyn Fn(&str, Duration),
}

struct Target {
    hosted: HostedRepository,
    commit: String,
    start: Option<String>,
    // those that the steps of the work recorded, without the start commit
    recorded: Vec<String>,
    // whether the branch is the work's whatever its tip is, as a push or a pull request of the work is known there
    published: bool,
    // the number of the pull request of the work, once one is recorded
    pull_request: Option<u64>,
    // the number of the one that an earlier turn of this visit saw open
    seen: Option<u64>,
    // the owner's answer opens a closed one again, but not one that was closed again since
    reopens: bool,
    // the reviews that were handed back to the work before
    handed_back: Vec<u64>,
    // whether its merge closes the repository, as the work writes to several
    closes: bool,
    // the pull request whose merge closed it, which the hosting is not asked for again
    closed: Option<PullRequest>,
    // whether that merge belongs to the Merge step the work stands at
    remerges: bool,
}

impl Target {
    // whether the commit is one of the work
    fn holds(&self, commit: &String) -> bool {
        *commit == self.commit || self.recorded.contains(commit)
    }

    // Whether a pull request that the hosting gave is the work's. One found by the name of the branch may be of an
    // earlier work, which had that name too if the instance started again with an empty store: a closed or a merged one
    // is the work's only on its commit, and an open one on any commit of the work or on a branch that the work pushed.
    // Where a merge closes the repository, one that the visit saw open is the work's also once somebody merged it with
    // commits on top, so that no second one is opened.
    fn owns(&self, pull: &PullRequest) -> bool {
        self.pull_request.is_some()
            || pull.head == self.commit
            || (self.closes && self.seen == Some(pull.number))
            || (pull.state == PullState::Open && (self.published || self.holds(&pull.head)))
    }
}

impl<H: Hosting, P: Publisher> Operations<'_, H, P> {
    pub fn run(&mut self, operation: Operation, request: &StepRequest) -> Result<StepEnd, String> {
        let mut targets = Vec::new();
        for target in self.targets(request)? {
            let unpublished = target.pull_request.or(target.seen).is_none();
            // at each operation, since the owner may pass an Open pull request that recorded none
            let only_base = match unpublished {
                true => self.only_base(&target),
                false => Ok(false),
            };
            match only_base {
                Ok(true) => {}
                // the requests of the operation tell a refusal
                Ok(false) | Err(HostingError::Refused(_) | HostingError::Login(_)) => {
                    targets.push(target);
                }
                Err(error) if operation == Operation::WaitForChecks => {
                    let over = request.waited >= self.waiting.limit;
                    return Ok(self.poll_failed(&target.hosted, &error, over, &[]));
                }
                Err(error) => return Ok(self.failed(&target.hosted, &error)),
            }
        }
        let mut end = match operation {
            Operation::OpenPullRequest => self.open(request, &targets),
            Operation::WaitForChecks => self.wait(request, &targets),
            Operation::WaitForMerge => self.wait_for_merge(&targets),
            Operation::Merge => self.merge(&targets),
        }?;
        self.tell_found(&mut end, &targets);
        Ok(end)
    }

    // Asks before a session which of the open pull requests of the work were merged since an operation found them, and
    // gives those, or the end of the turn in place of the session.
    pub fn merges(
        &mut self,
        request: &StepRequest,
    ) -> Result<Result<Vec<RecordedPullRequest>, StepEnd>, String> {
        let mut targets = self.targets(request)?;
        targets.retain(|target| {
            target.closes && target.closed.is_none() && target.pull_request.is_some()
        });
        for target in &targets {
            if let Err(error) = self.find(target) {
                let mut end = self.failed(&target.hosted, &error);
                self.tell_found(&mut end, &targets);
                return Ok(Err(end));
            }
        }
        let merged = self.found(&targets).filter(|pull| pull.merged);
        Ok(Ok(merged.collect()))
    }

    fn found(&self, targets: &[Target]) -> impl Iterator<Item = RecordedPullRequest> {
        targets
            .iter()
            .filter_map(|target| self.remembered.found.get(&target.hosted.name).cloned())
    }

    // whatever the end, the store hears of every pull request that the visit found
    fn tell_found(&self, end: &mut StepEnd, targets: &[Target]) {
        let found = self.found(targets);
        match end {
            StepEnd::Handed(outcome) => outcome.pull_requests = found.collect(),
            // a wait that stops has judged no checks
            StepEnd::Stopped {
                pull_requests,
                pushed,
                ..
            } => {
                let unread = |pull| RecordedPullRequest {
                    green: None,
                    ..pull
                };
                *pull_requests = found.map(unread).collect();
                *pushed = self.remembered.pushed.iter().cloned().collect();
            }
            StepEnd::Unfinished { .. } | StepEnd::NotYet { .. } => {}
        }
    }

    // what stayed on the hosting and why, one sentence each; a work the owner ended leaves nothing open
    pub fn clean_up(
        &self,
        work: &str,
        repositories: &[StepRepository],
        cancelled: bool,
        before_restore: bool,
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
            let branch_maybe = |error: &HostingError| {
                format!(
                    "the branch {} of {} may still be there: {error}",
                    hosted.branch, hosted.name
                )
            };
            let pull_stayed = |pull: &PullRequest, problem: &str| {
                format!(
                    "the pull request {} of {} stayed open: {problem}",
                    pull.url, hosted.name
                )
            };
            let found = match before_restore {
                // what stands there now may be what the owner made since
                true => Err(HostingError::Refused(NOT_AGAIN.into())),
                false => self.answered(|hosting| search(hosting, &target)),
            };
            let found = match found {
                Ok(found) => found,
                Err(error) => {
                    // one may be open that no step recorded, and a step that ended before its push left no branch
                    if cancelled {
                        left.push(format!(
                            "a pull request of {} from {} may still be open: {error}",
                            hosted.name, hosted.branch
                        ));
                    }
                    left.push(branch_maybe(&error));
                    continue;
                }
            };
            let (pull, theirs) = match found {
                Some(pull) if target.owns(&pull) => (Some(pull), None),
                found => (None, found.filter(|pull| pull.state == PullState::Open)),
            };
            // Only the tip tells whose the branch is where no step recorded a push or a pull request of the work.
            // shortcut: a turn that pushed and has more to do is not recorded, so where the work is ended before its next
            // one and somebody added a commit meanwhile, the branch stays and is named; hand what the visit remembers to
            // the cleanup once an owner meets it
            if cancelled && pull.is_none() && !target.published {
                let stayed = match self.answered(|hosting| hosting.tip(hosted, &hosted.branch)) {
                    Ok(None) => continue,
                    Ok(Some(tip)) if target.holds(&tip) => None,
                    Ok(Some(_)) => Some(branch_stayed(NOT_OF_WORK.into())),
                    Err(error) => Some(branch_maybe(&error)),
                };
                if let Some(stayed) = stayed {
                    left.extend(theirs.map(|pull| pull_stayed(&pull, NOT_OF_WORK)));
                    left.push(stayed);
                    continue;
                }
            }
            let merged = pull
                .as_ref()
                .is_some_and(|pull| pull.state == PullState::Merged);
            if let Some(pull) = pull.filter(|pull| cancelled && pull.state == PullState::Open) {
                let comment = format!("The work {work} was ended in the factory.");
                if let Err(problem) = self
                    .answered(|hosting| hosting.close_pull_request(hosted, pull.number, &comment))
                {
                    left.push(pull_stayed(&pull, &problem.to_string()));
                    left.push(branch_stayed(problem.to_string()));
                    continue;
                }
            }
            if (merged || cancelled)
                && let Err(problem) = self.answered(|hosting| hosting.delete_branch(hosted))
            {
                left.push(branch_stayed(problem.to_string()));
            }
        }
        left
    }

    fn targets(&self, request: &StepRequest) -> Result<Vec<Target>, String> {
        let written = request.repositories.iter().filter(|held| held.writable);
        let closes = written.count() > 1;
        let mut targets = Vec::new();
        for repository in &request.repositories {
            let target = self.target(repository)?;
            targets.extend(target.map(|target| Target { closes, ..target }));
        }
        Ok(targets)
    }

    // none where the work has no commit of its own to publish
    fn target(&self, repository: &StepRepository) -> Result<Option<Target>, String> {
        // a session that committed nothing hands its start commit back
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
        let seen = self.remembered.open.get(&repository.name).copied();
        let closed = repository.closed.as_ref().zip(repository.pull_request);
        Ok(Some(Target {
            hosted,
            closes: false,
            closed: closed.map(|(closed, number)| known_merged(number, &closed.url, &commit)),
            remerges: repository
                .closed
                .as_ref()
                .is_some_and(|closed| closed.remerges),
            commit,
            start: repository.start.clone(),
            recorded: repository.recorded.clone(),
            published: repository.pushed
                || self.remembered.pushed.contains(&repository.name)
                || repository.pull_request.or(seen).is_some(),
            pull_request: repository.pull_request,
            seen,
            reopens: repository.reopen && seen.is_none(),
            handed_back: repository.reviews.clone(),
        }))
    }

    // Whether a repository with no pull request recorded holds nothing but its base, so that there is none to open: a
    // session took in a base that moved, and committed nothing.
    // shortcut: the merge commit of a session that took it in with no fast-forward counts as a commit of the work, and its
    // pull request shows no change; the hosting knows no such commit before the push, so let the hand-back tell such a
    // branch once an owner meets one
    fn only_base(&self, target: &Target) -> Result<bool, HostingError> {
        // the base holds also what was merged by a pull request that no step recorded
        Ok(
            self.answered(|hosting| hosting.on_base(&target.hosted, &target.commit))?
                && self.answered(|hosting| own(hosting, target))?.is_none(),
        )
    }

    // A failure is the caller's, who ends the turn with `failed`.
    fn answered<T>(
        &self,
        call: impl FnOnce(&H) -> Result<T, HostingError>,
    ) -> Result<T, HostingError> {
        self.budget.answered(self.now, || call(self.hosting))
    }

    fn refused(&self, hosted: &HostedRepository, refusal: &str) -> StepEnd {
        stopped(StopReason::HostingRefused {
            cause: format!("{refusal} (repository {})", hosted.name),
            open: self.remembered.open.keys().cloned().collect(),
        })
    }

    // A refusal stops the work. A failure that passes by itself and a spent budget only end the turn: the next one
    // takes the step from its top, and what this one did on the hosting is found there.
    fn failed(&self, hosted: &HostedRepository, error: &HostingError) -> StepEnd {
        let after = match error {
            HostingError::Refused(refusal) | HostingError::Lost(refusal) => {
                return self.refused(hosted, refusal);
            }
            // said here and not in the error, since an ended work, whose cleanup names it too, takes no `retry`
            HostingError::Login(refusal) => {
                let advice = "log in to `gh` on this machine and answer `retry`";
                return self.refused(hosted, &format!("{refusal}; {advice}"));
            }
            HostingError::Transient(_) => self.waiting.interval,
            HostingError::Spent { .. } => {
                let now = (self.now)();
                let resets_at = self.budget.spent(now).unwrap_or(now);
                Duration::from_secs(resets_at + 1 - now)
            }
        };
        (self.log)(&error.to_string(), after);
        StepEnd::NotYet { after }
    }

    // The same for a poll of Wait for checks. One that the spent budget cuts short is none, so what the one before it
    // left goes on. One that failed is no green one, and before the time limit it leaves only the marks it set itself.
    fn poll_failed(
        &mut self,
        hosted: &HostedRepository,
        error: &HostingError,
        over: bool,
        pending: &[String],
    ) -> StepEnd {
        if !matches!(error, HostingError::Spent { .. }) {
            self.remembered.green = false;
            if !over {
                self.remembered.asked.retain(|name| pending.contains(name));
            }
        }
        self.failed(hosted, error)
    }

    fn open(&mut self, request: &StepRequest, targets: &[Target]) -> Result<StepEnd, String> {
        let mut missing = String::new();
        if targets.is_empty() {
            missing.push_str(
                "No repository of the work has a recorded commit, so there is no branch to publish.\n",
            );
        }
        // the hosting gives a pull request its number as it opens it, so the longest one stands for it here
        let longest = targets.iter().map(|target| {
            let slug = &target.hosted.slug;
            let url = format!("https://github.com/{slug}/pull/{}", u64::MAX);
            (target.hosted.name.as_str(), url)
        });
        let longest: Vec<_> = longest.collect();
        let mut descriptions = Vec::new();
        for target in targets {
            if target.closed.is_some() {
                descriptions.push(Default::default());
                continue;
            }
            let file = description_file(&target.hosted.name);
            let Some((title, body)) = description(request, &file) else {
                missing.push_str(&format!(
                    "Open pull request needs `{file}` in the work folder: its first line is the title, the rest the description.\n"
                ));
                continue;
            };
            let (whole, with) = match targets.len() {
                1 => (body.clone(), ""),
                _ => (
                    linked(&body, &longest, &target.hosted.name),
                    " with the links to the other pull requests of the work",
                ),
            };
            for (part, name, text, with, limit) in [
                ("first line", "title", &title, "", TITLE_LIMIT),
                ("rest", "description", &whole, with, DESCRIPTION_LIMIT),
            ] {
                let length = text.chars().count();
                if length > limit {
                    missing.push_str(&format!(
                        "The {part} of `{file}` is the {name} of the pull request and has {length} characters{with}, but the hosting takes at most {limit}.\n"
                    ));
                }
            }
            descriptions.push((title, body));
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
        let mut pulls = Vec::new();
        let mut settled = true;
        for (target, (title, body)) in targets.iter().zip(&descriptions) {
            let hosted = &target.hosted;
            let mut existing = match self.find(target) {
                Ok(existing) => existing,
                Err(error) => return Ok(self.failed(hosted, &error)),
            };
            if let Some(pull) = &mut existing
                && pull.state == PullState::Merged
                && pull.head != target.commit
            {
                // a session that took in the base after the merge and committed nothing leaves nothing to open
                match self.answered(|hosting| hosting.on_base(hosted, &target.commit)) {
                    Ok(true) => pull.head.clone_from(&target.commit),
                    // the requests that publish tell a refusal
                    Ok(false) | Err(HostingError::Refused(_) | HostingError::Login(_)) => {}
                    Err(error) => return Ok(self.failed(hosted, &error)),
                }
            }
            let pull = match existing {
                // a work that writes to this repository alone goes on there with another pull request
                Some(pull) if pull.state == PullState::Merged && pull.head == target.commit => pull,
                Some(pull) if pull.state == PullState::Closed && !target.reopens => {
                    return Ok(closed(hosted));
                }
                existing => {
                    let pushed = match self.publisher.push(request, hosted, &target.commit)? {
                        // refused too by a machine that lost the commit, also where the branch holds it already
                        Err(refused @ (HostingError::Refused(_) | HostingError::Lost(_))) => {
                            // only then does the tip tell of somebody else: what was added by hand to a branch of the
                            // work is on the work's own, and a push of a lost commit never reached the hosting.
                            // shortcut: a push of an earlier turn is remembered in memory alone, so once the engine
                            // started again in the middle of the visit, a commit that was added by hand meanwhile makes
                            // the work's own branch read as that of somebody else; ask the hosting whether the branch
                            // holds the commit of the work once an owner meets it
                            let first = existing.is_none()
                                && !target.published
                                && matches!(refused, HostingError::Refused(_));
                            match self.answered(|hosting| hosting.tip(hosted, &hosted.branch)) {
                                Ok(Some(tip)) if tip == target.commit => Ok(()),
                                // a branch at the start commit holds nothing but the base
                                Ok(Some(tip))
                                    if first
                                        && !target.holds(&tip)
                                        && target.start.as_ref() != Some(&tip) =>
                                {
                                    return Ok(stopped(StopReason::ForeignCommits {
                                        repository: hosted.name.clone(),
                                        branch: hosted.branch.clone(),
                                    }));
                                }
                                Ok(_) | Err(HostingError::Refused(_)) => Err(refused),
                                Err(error) => Err(error),
                            }
                        }
                        pushed => pushed,
                    };
                    if let Err(error) = pushed {
                        return Ok(self.failed(hosted, &error));
                    }
                    self.remembered.pushed.insert(hosted.name.clone());
                    let published = match existing {
                        // read again, since the owner may merge or close it during the push
                        Some(pull) if pull.state == PullState::Open => {
                            self.answered(|hosting| hosting.pull_request(hosted, pull.number))
                        }
                        Some(pull) if pull.state == PullState::Closed => self
                            .answered(|hosting| hosting.reopen_pull_request(hosted, pull.number)),
                        _ => match self
                            .answered(|hosting| hosting.open_pull_request(hosted, title, body))
                        {
                            // refused too where one was opened meanwhile, also by a request whose answer was lost
                            Err(HostingError::Refused(refusal)) => {
                                match self.answered(|hosting| hosting.find_pull_request(hosted)) {
                                    Ok(Some(pull)) if pull.state == PullState::Open => Ok(pull),
                                    Ok(_) | Err(HostingError::Refused(_)) => {
                                        Err(HostingError::Refused(refusal))
                                    }
                                    Err(error) => Err(error),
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
            // the next turn looks for a commit that is not the merged head before it records the merge
            if pull.state != PullState::Merged || pull.head == target.commit {
                self.remember(hosted, Some(&pull));
            }
            // One that is merged before the hosting has brought it up to the push leaves this commit out. The next turn
            // takes the step from its top, where the commit gets a pull request of its own. An open one that is still
            // behind after one interval is left to the steps after, which judge its head. The interval begins once a
            // turn finds it open, as a closed one shows no push, and goes by the clock, as a turn may come sooner.
            settled &= match pull.state {
                PullState::Merged => pull.head == target.commit,
                PullState::Open if pull.head != target.commit => {
                    let now = (self.now)();
                    let behind = &mut self.remembered.behind;
                    let since = *behind.entry(hosted.name.clone()).or_insert(now);
                    Duration::from_secs(now.saturating_sub(since)) >= self.waiting.interval
                }
                PullState::Open => true,
                PullState::Closed => false,
            };
            lines.push_str(&format!(
                "{}: {} #{} {} -> {}\n",
                hosted.name, pull.url, pull.number, hosted.branch, hosted.base
            ));
            pulls.push((hosted, pull));
        }
        if !settled {
            return Ok(StepEnd::NotYet {
                after: self.waiting.interval,
            });
        }
        let urls: Vec<_> = pulls
            .iter()
            .map(|(hosted, pull)| (hosted.name.as_str(), pull.url.clone()))
            .collect();
        for (hosted, pull) in &pulls {
            if pulls.len() == 1 || pull.state == PullState::Merged {
                continue;
            }
            // shortcut: a change that somebody saves on the hosting between the read of this turn and this write is lost; read the description again right before the write once an owner meets it
            // the page of the hosting ends each line of a description that was changed there with both characters
            let stands = pull.body.replace("\r\n", "\n");
            let body = linked(&stands, &urls, &hosted.name);
            if body != stands
                && let Err(error) = self
                    .answered(|hosting| hosting.describe_pull_request(hosted, pull.number, &body))
            {
                return Ok(self.failed(hosted, &error));
            }
        }
        Ok(passed(vec![FileEntry {
            path: PULL_REQUESTS_FILE.into(),
            content: lines.into_bytes(),
        }]))
    }

    // One poll, as at Wait for merge. The limits count from the event in the store that set the work waiting at the
    // step, and they come after the poll, so that one which fails for a while stops no wait.
    fn wait(&mut self, request: &StepRequest, targets: &[Target]) -> Result<StepEnd, String> {
        if targets.is_empty() {
            return Ok(no_result(
                "no repository of the work has a recorded commit, so no pull request has checks"
                    .into(),
            ));
        }
        let over = request.waited >= self.waiting.limit;
        let mut only_asked = false;
        let mut pending = Vec::new();
        let mut unlisted = Vec::new();
        let mut without = Vec::new();
        let mut open = Vec::new();
        let mut red = Vec::new();
        let mut reports = Vec::new();
        let mut conflicts = Vec::new();
        for target in targets {
            let hosted = &target.hosted;
            let pull = match self.current(target) {
                Ok(Some(pull)) => pull,
                Ok(None) => {
                    return Ok(no_result(format!(
                        "the hosting lists no pull request of {} from {}",
                        hosted.name, hosted.branch
                    )));
                }
                Err(error) => return Ok(self.poll_failed(hosted, &error, over, &pending)),
            };
            match pull.state {
                PullState::Merged => continue,
                PullState::Closed => return Ok(closed(hosted)),
                PullState::Open => {}
            }
            if pull.head != target.commit {
                return Ok(self.moved(target, &pull));
            }
            open.push((target, pull.clone()));
            // what is remembered of the polls changes with the answers alone, since the spent budget can end a turn
            // before it has asked for the rest
            self.remembered.green &= pull.conflicts == Some(false);
            if pull.conflicts.is_some() && !over {
                // past the time limit a mark stays, so that a conflict which comes and goes ends the wait too
                self.remembered.asked.remove(&hosted.name);
            }
            if pull.conflicts == Some(true) {
                match self.conflict(hosted, &pull) {
                    Ok((report, conflict)) => {
                        reports.push(report);
                        conflicts.push(conflict);
                    }
                    Err(error) => return Ok(self.poll_failed(hosted, &error, over, &pending)),
                }
                continue;
            }
            if pull.conflicts.is_none() {
                // the hosting works it out after it is asked, so an answer that only asked ends no wait at the limit
                only_asked |= self.remembered.asked.insert(hosted.name.clone());
                pending.push(hosted.name.clone());
                continue;
            }
            let checks = match self.answered(|hosting| hosting.checks(hosted, &target.commit)) {
                Ok(checks) => checks,
                Err(error) => return Ok(self.poll_failed(hosted, &error, over, &pending)),
            };
            self.remembered.green &= checks == Checks::Green;
            if let Some(found) = self.remembered.found.get_mut(&hosted.name) {
                found.green = match checks {
                    Checks::Green => Some(true),
                    Checks::Red { .. } => Some(false),
                    _ => None,
                };
            }
            match checks {
                Checks::Green => {}
                Checks::Pending => pending.push(hosted.name.clone()),
                Checks::Unlisted => unlisted.push(target),
                Checks::NoResult { checks } => without.push(format!(
                    "the checks of {} ended with no result: {checks}",
                    hosted.name
                )),
                Checks::Red { checks } => red.push((target, pull.url, checks)),
            }
        }
        // While a check still runs nothing is judged, so that one way back carries every log. At the time limit what is
        // known counts, unless the poll only asked for a conflict.
        let ended = pending.is_empty() && (unlisted.is_empty() || request.waited >= UNLISTED_LIMIT);
        let judged = ended || (over && !only_asked);
        if !reports.is_empty() && (red.is_empty() || !judged) {
            return Ok(not_passed(reports, conflicts, Vec::new()));
        }
        let green =
            red.is_empty() && without.is_empty() && pending.is_empty() && unlisted.is_empty();
        // The hosting lists a job that waits for another one only once that one has ended, so the poll after this one has
        // to find every check green too; where every pull request is merged there is none to wait for.
        // shortcut: a job that the hosting lists later than one interval after the end of the one it waits for is missed; ask for the workflow runs of the commit once the owner allows a poll one more request
        let first_green = green && !self.remembered.green && !open.is_empty();
        if !judged || first_green {
            self.remembered.green = first_green;
            return Ok(StepEnd::NotYet {
                after: self.waiting.interval,
            });
        }
        let mut files = Vec::new();
        for (target, url, checks) in &red {
            let hosted = &target.hosted;
            // past the time limit a log that fails twice is one that cannot be had; the first poll there may come late
            let last = self.remembered.unread.contains(&hosted.name);
            let log = match self.answered(|hosting| hosting.red_log(hosted, checks, last)) {
                Ok(log) => log,
                Err(error) => {
                    if over && matches!(error, HostingError::Transient(_)) {
                        self.remembered.unread.insert(hosted.name.clone());
                    }
                    return Ok(self.poll_failed(hosted, &error, over, &pending));
                }
            };
            files.push(FileEntry {
                path: format!("checks/{}.md", hosted.name),
                content: format!(
                    "# {}: the checks of {url} at {} are red\n\n{}\n",
                    hosted.name,
                    target.commit,
                    log.trim_end()
                )
                .into_bytes(),
            });
        }
        files.extend(reports);
        let mut reviews = Vec::new();
        for (target, pull) in &open {
            match self.review(target, pull) {
                Ok(found) => {
                    let (report, found) = found.unzip();
                    files.extend(report);
                    reviews.extend(found.into_iter().flatten());
                }
                Err(error) => return Ok(self.poll_failed(&target.hosted, &error, over, &pending)),
            }
        }
        if !files.is_empty() {
            return Ok(not_passed(files, conflicts, reviews));
        }
        if green {
            return Ok(passed(Vec::new()));
        }
        Ok(no_result(if pending.is_empty() && unlisted.is_empty() {
            without.join("; ")
        } else if !pending.is_empty() || self.waiting.limit < UNLISTED_LIMIT {
            // an empty list alone is judged by its own limit, unless the time limit is set below it
            pending.extend(unlisted.iter().map(|target| target.hosted.name.clone()));
            format!(
                "the checks of {} did not end within the limit of {} s",
                pending.join(", "),
                self.waiting.limit.as_secs()
            )
        } else {
            let commits: Vec<String> = unlisted
                .iter()
                .map(|target| format!("the commit {} of {}", target.commit, target.hosted.name))
                .collect();
            format!("the hosting lists no check for {}", commits.join(", "))
        }))
    }

    // One poll: it holds the thread of its step no longer than its requests, so that an end reaches the work.
    fn wait_for_merge(&mut self, targets: &[Target]) -> Result<StepEnd, String> {
        let mut open = Vec::new();
        for target in targets {
            let hosted = &target.hosted;
            let pull = match self.listed(target) {
                Ok(pull) => pull,
                Err(error) => return Ok(self.failed(hosted, &error)),
            };
            match pull.state {
                PullState::Merged => {}
                PullState::Closed => return Ok(closed(hosted)),
                PullState::Open => open.push((target, pull)),
            }
        }
        if open.is_empty() {
            return Ok(passed(Vec::new()));
        }
        // A fix is pushed with the recorded commit of every other repository, and no push takes one where somebody else
        // moved the branch. Without a cause for a fix the owner can still merge, and the wait goes on.
        let moved = open
            .iter()
            .find(|(target, pull)| pull.head != target.commit);
        let moved = moved.map(|(target, pull)| self.moved(target, pull));
        let mut reports = Vec::new();
        let mut conflicts = Vec::new();
        // the hosting merges none that conflicts, so this wait would have no end
        for (target, pull) in &open {
            if pull.conflicts != Some(true) {
                continue;
            }
            if let Some(moved) = moved {
                return Ok(moved);
            }
            match self.conflict(&target.hosted, pull) {
                Ok((report, conflict)) => {
                    reports.push(report);
                    conflicts.push(conflict);
                }
                Err(error) => return Ok(self.failed(&target.hosted, &error)),
            }
        }
        if !reports.is_empty() {
            return Ok(not_passed(reports, conflicts, Vec::new()));
        }
        let mut reviews = Vec::new();
        for (target, pull) in &open {
            // at every poll, since the hosting moves `updated_at` of the pull request for some reviews and not for others
            match self.review(target, pull) {
                Ok(Some((report, found))) => {
                    if let Some(moved) = moved {
                        return Ok(moved);
                    }
                    reports.push(report);
                    reviews.extend(found);
                }
                Ok(None) => {}
                Err(error) => return Ok(self.failed(&target.hosted, &error)),
            }
        }
        Ok(match reports.is_empty() {
            true => StepEnd::NotYet {
                after: self.waiting.interval,
            },
            false => not_passed(reports, Vec::new(), reviews),
        })
    }

    // Every pull request is verified on its commit before the first merge of the step. A merged one is not undone, so
    // from then on nothing sends the work back, and a retry merges only what is not merged yet.
    fn merge(&mut self, targets: &[Target]) -> Result<StepEnd, String> {
        // what an earlier turn of the visit merged counts also where this one cannot read it
        let before = |target: &&Target| {
            let found = self.remembered.found.get(&target.hosted.name);
            target.closed.is_none() && found.is_some_and(|pull| pull.merged)
        };
        let mut merged = targets.iter().rfind(before).map(|target| &target.hosted);
        let mut open = Vec::new();
        for target in targets {
            let hosted = &target.hosted;
            match self.listed(target) {
                // one that an earlier step found merged leaves the ways back open
                Ok(pull) if pull.state == PullState::Merged => {
                    if target.closed.is_none() || target.remerges {
                        merged = Some(hosted);
                    }
                }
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
                return Ok(not_merged(merged, self.moved(target, pull)));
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
                return Ok(not_merged(merged, self.refused(hosted, &conflict)));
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
        let mut reviews = Vec::new();
        for (target, pull) in &open {
            let hosted = &target.hosted;
            match self.review(target, pull) {
                Ok(None) => {}
                Ok(Some(_)) if merged.is_some() => {
                    let refusal = format!(
                        "a reviewer requested changes on the pull request {}",
                        pull.url
                    );
                    return Ok(not_merged(merged, self.refused(hosted, &refusal)));
                }
                Ok(Some((report, found))) => {
                    reports.push(report);
                    reviews.extend(found);
                }
                Err(error) => return Ok(not_merged(merged, self.failed(hosted, &error))),
            }
        }
        if !reports.is_empty() {
            return Ok(not_passed(reports, Vec::new(), reviews));
        }
        for (target, pull) in &open {
            let hosted = &target.hosted;
            let number = pull.number;
            let answer = match self
                .answered(|hosting| hosting.merge_pull_request(hosted, number, &target.commit))
            {
                // refused too where it was merged meanwhile, also by a request whose answer was lost
                Err(HostingError::Refused(refusal)) => {
                    match self.answered(|hosting| hosting.pull_request(hosted, number)) {
                        Ok(now) if now.state == PullState::Merged && now.head == target.commit => {
                            Ok(())
                        }
                        // changed since this turn read it, as where another work was merged into the base: the next
                        // turn judges it from the top
                        Ok(now) if now != *pull => Err(HostingError::Transient(refusal)),
                        Ok(_) | Err(HostingError::Refused(_)) => {
                            Err(HostingError::Refused(refusal))
                        }
                        Err(error) => Err(error),
                    }
                }
                answer => answer,
            };
            if let Err(error) = answer {
                return Ok(not_merged(merged, self.failed(hosted, &error)));
            }
            merged = Some(hosted);
            let pull = PullRequest {
                state: PullState::Merged,
                ..pull.clone()
            };
            self.remember(hosted, Some(&pull));
        }
        Ok(passed(Vec::new()))
    }

    // The pull request of the work as it stands. One that was merged closes its repository for a work that writes to
    // several, so a commit that neither it nor the base holds has no place on the hosting, and only the owner can give
    // it one.
    fn find(&mut self, target: &Target) -> Result<Option<PullRequest>, HostingError> {
        let hosted = &target.hosted;
        // a merge is not undone, and the visit went on after this one only as nothing of the commit was left out
        if target.closes
            && let Some(known) = self.remembered.found.get(&hosted.name)
            && known.merged
        {
            let pull = known_merged(known.number, &known.url, &target.commit);
            return Ok(Some(pull));
        }
        let mut found = match &target.closed {
            Some(closed) => Some(closed.clone()),
            None => self.answered(|hosting| own(hosting, target))?,
        };
        let mut late = None;
        if let Some(pull) = &mut found
            && target.closes
            && pull.state == PullState::Merged
            && pull.head != target.commit
        {
            // somebody may have pushed to the branch on top of the commit before the merge
            let merged = HostedRepository {
                base: pull.head.clone(),
                ..hosted.clone()
            };
            // a session that took in the base after the merge and committed nothing hands back a commit of the base
            if self.answered(|hosting| hosting.on_base(&merged, &target.commit))?
                || self.answered(|hosting| hosting.on_base(hosted, &target.commit))?
            {
                pull.head.clone_from(&target.commit);
            } else {
                late = Some(HostingError::Refused(format!(
                    "the pull request {} was merged without the commit {}. A merged repository is closed for the work, so this change needs a new work, and `retry` goes on without it",
                    pull.url, target.commit
                )));
            }
        }
        // not before the commit was looked for, since a merge that is recorded ends the search
        self.remember(hosted, found.as_ref());
        match late {
            Some(late) => Err(late),
            None => Ok(found),
        }
    }

    // The pull request of a published branch, opened again where the owner's answer asks for it.
    fn current(&mut self, target: &Target) -> Result<Option<PullRequest>, HostingError> {
        let hosted = &target.hosted;
        let found = match self.find(target)? {
            Some(pull) if pull.state == PullState::Closed && target.reopens => {
                Some(self.answered(|hosting| hosting.reopen_pull_request(hosted, pull.number))?)
            }
            found => found,
        };
        self.remember(hosted, found.as_ref());
        Ok(found)
    }

    // The same, where a work with none cannot go on.
    fn listed(&mut self, target: &Target) -> Result<PullRequest, HostingError> {
        let hosted = &target.hosted;
        match self.current(target)? {
            Some(pull) => Ok(pull),
            None => Err(HostingError::Refused(format!(
                "the hosting lists no pull request of {} from {}",
                hosted.name, hosted.branch
            ))),
        }
    }

    fn remember(&mut self, hosted: &HostedRepository, found: Option<&PullRequest>) {
        let Some(pull) = found.filter(|pull| pull.state != PullState::Closed) else {
            return;
        };
        let merged = pull.state == PullState::Merged;
        if !merged {
            self.remembered
                .open
                .insert(hosted.name.clone(), pull.number);
        }
        let found = RecordedPullRequest {
            repository: hosted.name.clone(),
            number: pull.number,
            url: pull.url.clone(),
            merged,
            green: None,
        };
        self.remembered.found.insert(hosted.name.clone(), found);
    }

    // Another head than the verified commit. The hosting brings a pull request up to date only after it has taken the
    // push, so the first turn of the visit that reads it may still find the head of the round before.
    // shortcut: one that stays behind for longer than an interval is taken for a moved branch; tell it by the commits the work recorded before once a work meets it
    fn moved(&self, target: &Target, pull: &PullRequest) -> StepEnd {
        if target.seen.is_none() {
            return StepEnd::NotYet {
                after: self.waiting.interval,
            };
        }
        let refusal = format!(
            "the branch {} moved under the factory: the pull request holds {}, the factory verified {}",
            target.hosted.branch, pull.head, target.commit
        );
        self.refused(&target.hosted, &refusal)
    }

    fn conflict(
        &mut self,
        hosted: &HostedRepository,
        pull: &PullRequest,
    ) -> Result<(FileEntry, Conflict), HostingError> {
        let commit = self
            .answered(|hosting| hosting.tip(hosted, &hosted.base))?
            .ok_or_else(|| {
                HostingError::Refused(format!("the hosting has no branch {}", hosted.base))
            })?;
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

    // The remarks of the reviewers who request changes on the pull request, with the reviews that hold them. A request
    // counts until its reviewer takes it back, and one that was handed back sends the work back no second time.
    fn review(
        &self,
        target: &Target,
        pull: &PullRequest,
    ) -> Result<Option<(FileEntry, Vec<RecordedReview>)>, HostingError> {
        let hosted = &target.hosted;
        let mut reviews: Vec<Review> = Vec::new();
        for review in self.answered(|hosting| hosting.reviews(hosted, pull.number))? {
            match review.requests_changes {
                true => reviews.push(review),
                false => reviews.retain(|earlier| earlier.reviewer != review.reviewer),
            }
        }
        reviews.retain(|review| review.trusted && !target.handed_back.contains(&review.id));
        if reviews.is_empty() {
            return Ok(None);
        }
        let comments = self.answered(|hosting| hosting.review_comments(hosted, pull.number))?;
        let mut content = format!(
            "# {}: a reviewer requested changes on {}\n",
            hosted.name, pull.url
        );
        for review in &reviews {
            content.push_str(&format!("\n## {}\n", review.reviewer));
            if !review.text.is_empty() {
                content.push_str(&format!("\n{}\n", review.text));
            }
            let own = comments
                .iter()
                .filter(|comment| comment.review == review.id);
            let lines = own.map(|comment| {
                let line = comment.line.map(|line| format!(":{line}"));
                // the further lines of a comment stay in its item of the list
                let text = comment.text.replace('\n', "\n  ");
                format!("- {}{}: {text}\n", comment.path, line.unwrap_or_default())
            });
            let lines: String = lines.collect();
            if !lines.is_empty() {
                content.push_str(&format!("\n{lines}"));
            }
        }
        let report = FileEntry {
            path: format!("reviews/{}.md", hosted.name),
            content: content.into_bytes(),
        };
        let reviews = reviews.iter().map(|review| RecordedReview {
            repository: hosted.name.clone(),
            review: review.id,
        });
        Ok(Some((report, reviews.collect())))
    }
}

// a merged pull request with nothing of the commit left out, for which the hosting is not asked
fn known_merged(number: u64, url: &str, commit: &str) -> PullRequest {
    PullRequest {
        number,
        url: url.into(),
        state: PullState::Merged,
        head: commit.into(),
        conflicts: None,
        body: String::new(),
    }
}

// the pull request of the work
fn own(hosting: &impl Hosting, target: &Target) -> Result<Option<PullRequest>, HostingError> {
    Ok(search(hosting, target)?.filter(|pull| target.owns(pull)))
}

// The recorded pull request, and where none is recorded the newest one under the name of the branch, also of others.
fn search(hosting: &impl Hosting, target: &Target) -> Result<Option<PullRequest>, HostingError> {
    // one that a turn saw open needs no other search while it stays so, nor once it is merged on the commit
    if let Some(number) = target.seen {
        let seen = hosting.pull_request(&target.hosted, number)?;
        let merged = seen.state == PullState::Merged && seen.head == target.commit;
        if merged || seen.state == PullState::Open {
            return Ok(Some(seen));
        }
    }
    if let Some(number) = target.pull_request {
        let recorded = hosting.pull_request(&target.hosted, number)?;
        // a later commit gets one of its own, which a step that stopped or was ended did not record: the newest by name
        if recorded.state == PullState::Merged && recorded.head != target.commit {
            return hosting.find_pull_request(&target.hosted);
        }
        return Ok(Some(recorded));
    }
    hosting.find_pull_request(&target.hosted)
}

// The stop of a merge: after a pull request of the work is merged it takes no way back.
fn not_merged(merged: Option<&HostedRepository>, stop: StepEnd) -> StepEnd {
    let (Some(merged), StepEnd::Stopped { reason, .. }) = (merged, &stop) else {
        return stop;
    };
    let cause = match reason {
        StopReason::HostingRefused { cause, .. } => cause.clone(),
        StopReason::PullRequestClosed { repository } => {
            format!("the pull request of {repository} was closed without a merge")
        }
        _ => return stop,
    };
    stopped(StopReason::MergeIncomplete {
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

// The description of the pull request of the repository `of` with the links to the others among these, in the place of
// those it has or at its end. What else the owner or a reviewer wrote there stays.
fn linked(text: &str, pulls: &[(&str, String)], of: &str) -> String {
    let others = pulls.iter().filter(|(name, _)| *name != of);
    let links: Vec<_> = others
        .map(|(name, url)| format!("- {name}: {url}"))
        .collect();
    let block = format!("{LINKS}{}", links.join("\n"));
    let Some(at) = text.rfind(LINKS) else {
        return match text.trim_end() {
            "" => block,
            text => format!("{text}\n\n{block}"),
        };
    };
    // a line with more than an address is not the factory's
    let known = |line: &&str| {
        let mut names = pulls.iter().map(|(name, _)| format!("- {name}: https://"));
        names.any(|start| {
            let address = line.strip_prefix(&start);
            address.is_some_and(|address| !address.trim_end().contains(' '))
        })
    };
    // the list ends at the first line that is no item of it
    let mut listed = true;
    let below = text[at + LINKS.len()..].split('\n').filter(|line| {
        listed &= line.starts_with("- ");
        !(listed && known(line))
    });
    let below: String = below.map(|line| format!("\n{line}")).collect();
    format!("{}{block}{below}", &text[..at])
}

fn passed(files: Vec<FileEntry>) -> StepEnd {
    StepEnd::Handed(StepOutcome {
        verdict: Verdict::Passed { report: None },
        files,
        removed: Vec::new(),
        commits: Vec::new(),
        conflicts: Vec::new(),
        reviews: Vec::new(),
        pull_requests: Vec::new(),
        usage: None,
    })
}

// Not passed with the reports, the first of which is the report of the step.
fn not_passed(
    files: Vec<FileEntry>,
    conflicts: Vec<Conflict>,
    reviews: Vec<RecordedReview>,
) -> StepEnd {
    StepEnd::Handed(StepOutcome {
        verdict: Verdict::NotPassed {
            report: files[0].path.clone(),
        },
        files,
        removed: Vec::new(),
        commits: Vec::new(),
        conflicts,
        reviews,
        pull_requests: Vec::new(),
        usage: None,
    })
}

fn stopped(reason: StopReason) -> StepEnd {
    StepEnd::Stopped {
        reason,
        pull_requests: Vec::new(),
        pushed: Vec::new(),
    }
}

fn no_result(cause: String) -> StepEnd {
    stopped(StopReason::ChecksWithoutResult { cause })
}

fn closed(hosted: &HostedRepository) -> StepEnd {
    stopped(StopReason::PullRequestClosed {
        repository: hosted.name.clone(),
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, VecDeque};

    use domain::{StartReason, StepKind};

    use super::*;
    use crate::{Closed, Start};

    const COMMIT: &str = "1111111111111111111111111111111111111111";
    const BASE: &str = "2222222222222222222222222222222222222222";
    // that of an earlier round of the work, and one that no step of it recorded
    const EARLIER: &str = "5555555555555555555555555555555555555555";
    const THEIRS: &str = "9999999999999999999999999999999999999999";
    const PASSED: Verdict = Verdict::Passed { report: None };
    const NOT_YET: StepEnd = StepEnd::NotYet {
        after: Duration::from_secs(10),
    };
    const SPENT: &str = "the request budget of the hosting is spent";
    // the reset that the hosting names with it
    const RESET: u64 = 100;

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
        // the descriptions that were changed, each with its repository
        described: RefCell<Vec<(String, String)>>,
        merges: RefCell<Vec<(String, String)>>,
        merge_answers: RefCell<VecDeque<Result<(), HostingError>>>,
        // the commit at the tip of the branch of the work, where that is there before any push
        tip: Option<String>,
        // the base branch is not there
        base_gone: bool,
        // the hosting acted although its answer says otherwise
        answer_lost: bool,
        // the request that fails for a while, the one that is refused and the one that meets the spent budget, counted
        // from the first
        fails_at: Option<u32>,
        refused_at: Option<u32>,
        spent_at: Option<u32>,
        // the request during which another work meets it, and the reset which that one is told
        beside: Option<(u32, u64)>,
        // the repositories whose base branch, or whose merged pull request, holds the commit of the work, or the name of
        // the base branch that alone does
        on_base: Vec<&'static str>,
        // what a commit was looked for in, each with the commit, also where the request failed
        compared: RefCell<Vec<(String, String)>>,
        // that of the factory, which every work shares
        budget: Budget,
        // the log of a red check fails for a while, at every read but the last
        log_fails: bool,
        // the reviews of the pull request of each repository, and the comments of any of them
        reviews: RefCell<BTreeMap<String, Vec<Review>>>,
        comments: Vec<ReviewComment>,
        // what the operation told its log
        told: RefCell<Vec<String>>,
        // what the engine keeps from one turn of the visit for the next
        remembered: RefCell<Remembered>,
    }

    impl FakeHosting {
        // counts a request
        fn reached(&self) -> Result<(), HostingError> {
            let mut requests = self.requests.borrow_mut();
            *requests += 1;
            if let Some((at, resets_at)) = self.beside
                && at == *requests
            {
                self.budget.spend(resets_at);
            }
            if self.spent_at == Some(*requests) {
                return Err(HostingError::Spent { resets_at: RESET });
            }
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
            let listed = self.listed.borrow().get(&repository.name).cloned();
            let found = self.earlier.last().cloned().or(listed);
            let found = found.or_else(|| self.existing.borrow().clone());
            // the list holds only its number, and a second request reads it
            if found.is_some() {
                self.reached()?;
            }
            Ok(found)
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
            if self.polls.borrow().is_empty() {
                return Ok(self.existing.borrow().clone().unwrap());
            }
            self.poll().map(|(pull, _)| pull)
        }

        fn open_pull_request(
            &self,
            repository: &HostedRepository,
            title: &str,
            body: &str,
        ) -> Result<PullRequest, HostingError> {
            let refused = |refusal: &String| Err(HostingError::Refused(refusal.clone()));
            let answer = self
                .reached()
                .and_then(|()| self.open_refusal.as_ref().map_or(Ok(()), refused));
            let pull = match repository.name.as_str() {
                "web" => of_web(open(WEB_COMMIT)),
                _ => open(COMMIT),
            };
            let body = body.to_string();
            let pull = PullRequest { body, ..pull };
            if answer.is_ok() || self.answer_lost {
                let opened = (title.into(), pull.body.clone());
                self.opened.borrow_mut().push(opened);
                let mut listed = self.listed.borrow_mut();
                listed.insert(repository.name.clone(), pull.clone());
            }
            answer.map(|()| pull)
        }

        fn checks(&self, _: &HostedRepository, _: &str) -> Result<Checks, HostingError> {
            // the check runs and the commit statuses
            self.reached()?;
            self.reached()?;
            self.poll().map(|(_, checks)| checks)
        }

        fn red_log(
            &self,
            _: &HostedRepository,
            checks: &[RedCheck],
            last: bool,
        ) -> Result<String, HostingError> {
            self.reached()?;
            if self.log_fails && !last {
                return Err(HostingError::Transient("no log".into()));
            }
            Ok(checks.iter().map(|check| check.section.as_str()).collect())
        }

        fn reviews(
            &self,
            repository: &HostedRepository,
            _: u64,
        ) -> Result<Vec<Review>, HostingError> {
            self.reached()?;
            let reviews = self.reviews.borrow();
            Ok(reviews.get(&repository.name).cloned().unwrap_or_default())
        }

        fn review_comments(
            &self,
            _: &HostedRepository,
            _: u64,
        ) -> Result<Vec<ReviewComment>, HostingError> {
            self.reached()?;
            Ok(self.comments.clone())
        }

        fn reopen_pull_request(
            &self,
            repository: &HostedRepository,
            number: u64,
        ) -> Result<PullRequest, HostingError> {
            let answer = self.reached();
            if answer.is_ok() || self.answer_lost {
                self.reopened.borrow_mut().push(number);
                if let Some(pull) = self.listed.borrow_mut().get_mut(&repository.name) {
                    pull.state = PullState::Open;
                    return answer.map(|()| pull.clone());
                }
                *self.existing.borrow_mut() = Some(open(COMMIT));
            }
            answer.map(|()| open(COMMIT))
        }

        fn describe_pull_request(
            &self,
            repository: &HostedRepository,
            _: u64,
            body: &str,
        ) -> Result<(), HostingError> {
            self.reached()?;
            if let Some(pull) = self.listed.borrow_mut().get_mut(&repository.name) {
                pull.body = body.into();
            }
            let described = (repository.name.clone(), body.into());
            self.described.borrow_mut().push(described);
            Ok(())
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

        fn on_base(
            &self,
            repository: &HostedRepository,
            commit: &str,
        ) -> Result<bool, HostingError> {
            let compared = (repository.base.clone(), commit.into());
            self.compared.borrow_mut().push(compared);
            self.reached()?;
            let holds = |name: &String| self.on_base.contains(&name.as_str());
            Ok(holds(&repository.name) || holds(&repository.base))
        }

        fn tip(
            &self,
            repository: &HostedRepository,
            name: &str,
        ) -> Result<Option<String>, HostingError> {
            self.reached()?;
            Ok(match name == repository.base {
                true => (!self.base_gone).then(|| BASE.into()),
                false => self.tip.clone(),
            })
        }

        fn delete_branch(&self, repository: &HostedRepository) -> Result<(), HostingError> {
            self.reached()?;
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
            _: &StepRequest,
            repository: &HostedRepository,
            commit: &str,
        ) -> Result<Result<(), HostingError>, String> {
            self.pushed.push((repository.branch.clone(), commit.into()));
            Ok(self.answers.pop_front().unwrap_or(Ok(())))
        }
    }

    fn open(head: &str) -> PullRequest {
        PullRequest {
            number: 7,
            url: "https://hosting/pull/7".into(),
            state: PullState::Open,
            head: head.into(),
            conflicts: Some(false),
            body: String::new(),
        }
    }

    // one red check whose section in the report reads so
    fn red(section: &str) -> Checks {
        let section = section.into();
        let checks = vec![RedCheck { section, job: None }];
        Checks::Red { checks }
    }

    fn without() -> Checks {
        let checks = "build cancelled".into();
        Checks::NoResult { checks }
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
            filed_at: 1,
            project: "shop".into(),
            harness: "harness".into(),
            configuration: None,
            model: None,
            effort: None,
            step: operation.id().into(),
            kind: StepKind::Operation(operation),
            visit: 2,
            start: Start::First,
            start_reason: StartReason::Round,
            sessions: Vec::new(),
            from_parent: None,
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
                    recorded: vec![COMMIT.into()],
                    pushed: false,
                    pull_request: None,
                    reopen: false,
                    reviews: Vec::new(),
                    closed: None,
                },
                StepRepository {
                    name: "web".into(),
                    writable: false,
                    address: "github:owner/web".into(),
                    base: "main".into(),
                    start: Some(BASE.into()),
                    commit: None,
                    recorded: Vec::new(),
                    pushed: false,
                    pull_request: None,
                    reopen: false,
                    reviews: Vec::new(),
                    closed: None,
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
            parent: Vec::new(),
            children: Vec::new(),
            skills: Vec::new(),
            asks_merges: false,
        }
    }

    // whether the owner's answer opens the closed pull requests of the work again
    fn reopening(request: &mut StepRequest, reopen: bool) {
        for repository in &mut request.repositories {
            repository.reopen = reopen;
        }
    }

    const BRANCH: &str = "factory/main/w1";

    fn run(
        hosting: &FakeHosting,
        publisher: &mut FakePublisher,
        now: u64,
        request: &StepRequest,
    ) -> StepEnd {
        run_with_limit(hosting, publisher, now, request, 60)
    }

    fn run_with_limit(
        hosting: &FakeHosting,
        publisher: &mut FakePublisher,
        now: u64,
        request: &StepRequest,
        limit: u64,
    ) -> StepEnd {
        let StepKind::Operation(operation) = request.kind else {
            unreachable!()
        };
        Operations {
            hosting,
            publisher,
            budget: &hosting.budget,
            now: &|| now,
            remembered: &mut hosting.remembered.borrow_mut(),
            waiting: Waiting {
                interval: Duration::from_secs(10),
                limit: Duration::from_secs(limit),
            },
            branch: BRANCH,
            log: &|problem, _| hosting.told.borrow_mut().push(problem.into()),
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
            StepEnd::Stopped { reason, .. } => reason,
            other => panic!("expected a stop, found {other:?}"),
        }
    }

    fn refusal(end: &StepEnd) -> &str {
        match stop(end) {
            StopReason::HostingRefused { cause, .. } => cause,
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

    // the step once the reset is over, with one more turn where the first has no result
    fn resumed(
        hosting: &FakeHosting,
        publisher: &mut FakePublisher,
        request: &StepRequest,
    ) -> StepEnd {
        let mut turn = || run(hosting, publisher, RESET + 1, request);
        match turn() {
            StepEnd::NotYet { .. } => turn(),
            end => end,
        }
    }

    // the end of a turn after which the step waits this many seconds
    fn held(seconds: u64) -> StepEnd {
        StepEnd::NotYet {
            after: Duration::from_secs(seconds),
        }
    }

    // a turn that ends on a failure which passes by itself, or on the spent budget
    fn cut(
        hosting: &FakeHosting,
        publisher: &mut FakePublisher,
        request: &StepRequest,
        cause: &str,
    ) {
        let end = run(hosting, publisher, 0, request);
        let after = match cause {
            SPENT => held(RESET + 1),
            _ => NOT_YET,
        };
        assert_eq!(end, after, "{cause}");
        assert_eq!(hosting.told.take(), [cause]);
    }

    #[test]
    fn open_pull_request_pushes_the_verified_commit_and_opens_with_the_description() {
        let hosting = FakeHosting::default();
        let mut publisher = FakePublisher::default();
        let end = run(
            &hosting,
            &mut publisher,
            0,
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
            // a later round is a visit of its own
            hosting.remembered.take();
            let end = run(&hosting, &mut publisher, 0, &request);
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
        let end = run(&hosting, &mut publisher, 0, &request);
        assert_eq!(verdict(&end), &PASSED);
        assert!(publisher.pushed.is_empty());
        assert!(hosting.opened.borrow().is_empty());

        // the owner merged the recorded one by hand before the work committed again, or an earlier work of the same
        // name left a merged pull request of this branch
        for recorded in [Some(7), None] {
            request.repositories[0].pull_request = recorded;
            let hosting = merged(THEIRS);
            let mut publisher = FakePublisher::default();
            let end = run(&hosting, &mut publisher, 0, &request);
            assert_eq!(verdict(&end), &PASSED);
            assert_eq!(publisher.pushed, [(BRANCH.into(), COMMIT.into())]);
            assert_eq!(hosting.opened.borrow().len(), 1);
        }

        // a refused opening beside it stays a refusal: only an open pull request is reused
        let hosting = FakeHosting {
            open_refusal: Some("422 No commits between main and factory/main/w1".into()),
            ..merged(THEIRS)
        };
        let end = run(&hosting, &mut publisher, 0, &request);
        assert!(refusal(&end).contains("422 No commits between"));
    }

    // the pull request #7 of api or #9 of web as an operation hands it back
    fn recorded(repository: &str, green: Option<bool>) -> RecordedPullRequest {
        let number = if repository == "web" { 9 } else { 7 };
        RecordedPullRequest {
            repository: repository.into(),
            number,
            url: format!("https://hosting/pull/{number}"),
            merged: false,
            green,
        }
    }

    fn recorded_merged(repository: &str) -> RecordedPullRequest {
        RecordedPullRequest {
            merged: true,
            ..recorded(repository, None)
        }
    }

    fn pull_requests(end: &StepEnd) -> &[RecordedPullRequest] {
        match end {
            StepEnd::Handed(outcome) => &outcome.pull_requests,
            StepEnd::Stopped { pull_requests, .. } => pull_requests,
            other => panic!("expected an end, found {other:?}"),
        }
    }

    #[test]
    fn open_pull_request_hands_back_each_pull_request_opened_reused_or_found_merged() {
        for (existing, opened, pushed, api) in [
            (None, 1, &[WEB_COMMIT, COMMIT][..], recorded("api", None)),
            (
                Some(open(COMMIT)),
                0,
                &[WEB_COMMIT, COMMIT],
                recorded("api", None),
            ),
            (
                Some(with(PullState::Merged)),
                0,
                &[WEB_COMMIT],
                recorded_merged("api"),
            ),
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
            // the order of the project, which is not that of the alphabet
            request.repositories.reverse();
            let mut publisher = FakePublisher::default();
            let end = run(&hosting, &mut publisher, 0, &request);
            assert_eq!(hosting.opened.borrow().len(), opened);
            let commits = publisher.pushed.iter().map(|(_, commit)| commit);
            assert_eq!(commits.collect::<Vec<_>>(), pushed);
            assert_eq!(pull_requests(&end), [recorded("web", None), api]);
            let lines = file(&end, PULL_REQUESTS_FILE);
            let names = lines.lines().map(|line| line.split(':').next().unwrap());
            assert!(names.eq(["web", "api"]), "{lines}");
        }
    }

    // a work that writes to api and to web and has opened no pull request yet
    fn opening_two() -> StepRequest {
        let mut request = request_two(Operation::OpenPullRequest);
        for repository in &mut request.repositories {
            repository.pull_request = None;
        }
        request
    }

    #[test]
    fn a_stop_carries_the_pull_requests_that_were_opened_before_it() {
        // the requests compare both with their base, look for #7, open it, look for #9 and open that
        let hosting = FakeHosting {
            refused_at: Some(6),
            ..FakeHosting::default()
        };
        let end = run(&hosting, &mut FakePublisher::default(), 0, &opening_two());
        assert_eq!(refusal(&end), "404 at 6 (repository web)");
        assert_eq!(pull_requests(&end), [recorded("api", None)]);

        // also one that an earlier turn of the visit opened, where the next turn does not even read it
        let hosting = FakeHosting {
            fails_at: Some(6),
            refused_at: Some(8),
            ..FakeHosting::default()
        };
        let mut publisher = FakePublisher::default();
        cut(&hosting, &mut publisher, &opening_two(), "502 at 6");
        let end = run(&hosting, &mut publisher, 0, &opening_two());
        assert_eq!(refusal(&end), "404 at 8 (repository api)");
        assert_eq!(pull_requests(&end), [recorded("api", None)]);

        // nothing was asked for before the report of what is missing
        let mut request = opening_two();
        request.folder.pop();
        let end = run(
            &FakeHosting::default(),
            &mut FakePublisher::default(),
            0,
            &request,
        );
        assert_eq!(pull_requests(&end), []);
    }

    #[test]
    fn every_operation_that_stops_or_goes_back_tells_which_pull_requests_it_found_and_which_are_merged()
     {
        let closed = StopReason::PullRequestClosed {
            repository: "web".into(),
        };
        for operation in Operation::ALL {
            let turn = |api: PullRequest, web: PullRequest, checks: Vec<Checks>| {
                let polls = checks.into_iter().map(|checks| Ok((open(COMMIT), checks)));
                let hosting = FakeHosting {
                    polls: RefCell::new(polls.collect()),
                    ..hosting_two(api, web)
                };
                let request = request_two(operation);
                run(&hosting, &mut FakePublisher::default(), 0, &request)
            };
            let end = turn(open(COMMIT), with(PullState::Closed), vec![Checks::Green]);
            assert_eq!(stop(&end), &closed, "{operation:?}");
            // the wait read green checks, but it stopped
            assert_eq!(pull_requests(&end), [recorded("api", None)]);

            let end = turn(with(PullState::Merged), with(PullState::Closed), Vec::new());
            match operation {
                Operation::Merge => {
                    let cause = "the pull request of web was closed without a merge";
                    assert_eq!(stop(&end), &incomplete(cause));
                }
                _ => assert_eq!(stop(&end), &closed, "{operation:?}"),
            }
            assert_eq!(pull_requests(&end), [recorded_merged("api")]);

            // the owner merged that of web by hand, and the other one is no reason to go on
            let api = || match operation {
                Operation::WaitForChecks => open(COMMIT),
                _ => conflicting(COMMIT),
            };
            if operation != Operation::OpenPullRequest {
                let web = PullRequest {
                    state: PullState::Merged,
                    ..open(WEB_COMMIT)
                };
                let end = turn(api(), web, vec![red("lint")]);
                let found = match operation {
                    Operation::WaitForChecks => recorded("api", Some(false)),
                    _ => recorded("api", None),
                };
                assert_eq!(pull_requests(&end), [found, recorded_merged("web")]);
                match operation {
                    Operation::Merge => {
                        assert!(matches!(stop(&end), StopReason::MergeIncomplete { .. }))
                    }
                    _ => assert!(matches!(verdict(&end), Verdict::NotPassed { .. })),
                }
            }
        }
    }

    #[test]
    fn an_operation_passes_with_a_pull_request_that_was_merged_by_hand_and_goes_on_with_the_other()
    {
        for (operation, web, green) in [
            (Operation::OpenPullRequest, PullState::Open, None),
            (Operation::WaitForChecks, PullState::Open, Some(true)),
            (Operation::WaitForMerge, PullState::Merged, None),
            (Operation::Merge, PullState::Open, None),
        ] {
            let web = PullRequest {
                state: web,
                ..open(WEB_COMMIT)
            };
            let hosting = FakeHosting {
                polls: RefCell::new([Ok((open(COMMIT), Checks::Green))].into()),
                ..hosting_two(with(PullState::Merged), web)
            };
            let mut publisher = FakePublisher::default();
            let end = resumed(&hosting, &mut publisher, &request_two(operation));
            assert_eq!(verdict(&end), &PASSED);
            let web = match operation {
                Operation::WaitForMerge | Operation::Merge => recorded_merged("web"),
                _ => recorded("web", green),
            };
            assert_eq!(pull_requests(&end), [recorded_merged("api"), web]);
            // never merged or pushed to again
            assert!(!merged(&hosting).contains(&"api".to_string()));
            assert!(!publisher.pushed.contains(&(BRANCH.into(), COMMIT.into())));
        }
    }

    const LINK_TO_API: &str =
        "---\nOther pull requests of this work:\n- api: https://hosting/pull/7";
    const LINK_TO_WEB: &str =
        "---\nOther pull requests of this work:\n- web: https://hosting/pull/9";

    // the description of the pull request of the repository as the hosting has it
    fn body_of(hosting: &FakeHosting, repository: &str) -> String {
        hosting.listed.borrow()[repository].body.clone()
    }

    #[test]
    fn the_descriptions_of_several_pull_requests_end_with_the_links_to_the_others() {
        let hosting = FakeHosting::default();
        let mut publisher = FakePublisher::default();
        let mut request = opening_two();
        request.folder[0].content = b"Title\n\nAlerts.\n\nChecked.\n".to_vec();
        let end = run(&hosting, &mut publisher, 0, &request);
        assert_eq!(verdict(&end), &PASSED);
        let api = format!("Alerts.\n\nChecked.\n\n{LINK_TO_WEB}");
        // that of web has no text of its own
        let both = [
            ("api".to_string(), api.clone()),
            ("web".into(), LINK_TO_API.into()),
        ];
        assert_eq!(hosting.described.take(), both);

        // the next round finds them as they are to be, and costs what it did without the links
        request = request_two(Operation::OpenPullRequest);
        hosting.requests.take();
        let end = run(&hosting, &mut publisher, 0, &request);
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(hosting.described.take(), []);
        assert_eq!(hosting.requests.take(), 4);
    }

    #[test]
    fn the_links_to_several_others_stand_each_on_its_line_in_the_order_of_the_repositories() {
        let heading = "---\nOther pull requests of this work:";
        // the name of a repository may have a space
        let [web, api, docs] = [("web", 9), ("api", 7), ("the docs", 11)]
            .map(|(name, number)| format!("- {name}: https://hosting/pull/{number}"));
        for (of_api, below) in [
            (String::new(), ""),
            // docs joins the other two, and had another pull request before
            (LINK_TO_WEB.into(), ""),
            (
                format!(
                    "{heading}\n- web: https://hosting/pull/2\n- the docs: https://hosting/pull/4\n\nMore."
                ),
                "\n\nMore.",
            ),
            // the words of the owner at the first link keep no other one
            (
                format!("{heading}\n{web} (first)\n- the docs: https://hosting/pull/4\n\n{web}"),
                "\n- web: https://hosting/pull/9 (first)\n\n- web: https://hosting/pull/9",
            ),
        ] {
            let described = |body: &str, pull| PullRequest {
                body: body.into(),
                ..pull
            };
            let hosting = hosting_two(
                described(&of_api, open(COMMIT)),
                described(LINK_TO_API, open(WEB_COMMIT)),
            );
            let of_docs = PullRequest {
                number: 11,
                url: "https://hosting/pull/11".into(),
                ..open(COMMIT)
            };
            hosting
                .listed
                .borrow_mut()
                .insert("the docs".into(), of_docs);
            let mut request = request_two(Operation::OpenPullRequest);
            request.repositories.swap(0, 1);
            request.repositories.push(StepRepository {
                name: "the docs".into(),
                pull_request: Some(11),
                ..request.repositories[1].clone()
            });
            request.folder.push(FileEntry {
                path: "steps/pull-request/the docs.md".into(),
                content: b"Title\n".to_vec(),
            });
            // the second round finds them as they are to be
            for written in [3, 0] {
                let end = run(&hosting, &mut FakePublisher::default(), 0, &request);
                assert_eq!(verdict(&end), &PASSED);
                assert_eq!(hosting.described.take().len(), written);
                assert_eq!(
                    body_of(&hosting, "web"),
                    format!("{heading}\n{api}\n{docs}")
                );
                assert_eq!(
                    body_of(&hosting, "api"),
                    format!("{heading}\n{web}\n{docs}{below}")
                );
                assert_eq!(
                    body_of(&hosting, "the docs"),
                    format!("{heading}\n{web}\n{api}")
                );
            }
        }
    }

    #[test]
    fn only_the_links_of_a_description_are_renewed_and_what_was_written_on_the_hosting_stays() {
        let old = "---\nOther pull requests of this work:\n- web: https://hosting/pull/2";
        for (stands, becomes) in [
            // the page of the hosting ends each line its own way
            (
                format!("Mine.\r\n\r\n{}", LINK_TO_WEB.replace('\n', "\r\n")),
                None,
            ),
            (
                format!("Mine.\n\n{LINK_TO_WEB}\n- web too\n\nMore.\n"),
                None,
            ),
            (
                format!("Mine.\n\n{old}\n- web too\n\nMore.\n"),
                Some(format!("Mine.\n\n{LINK_TO_WEB}\n- web too\n\nMore.\n")),
            ),
            // words beside an address are not the factory's
            (
                format!("{LINK_TO_WEB} (merge this one first)"),
                Some(format!(
                    "{LINK_TO_WEB}\n- web: https://hosting/pull/9 (merge this one first)"
                )),
            ),
            (
                "Mine, with no links.\n".into(),
                Some(format!("Mine, with no links.\n\n{LINK_TO_WEB}")),
            ),
        ] {
            let api = PullRequest {
                body: stands.clone(),
                ..open(COMMIT)
            };
            let web = PullRequest {
                body: LINK_TO_API.into(),
                ..open(WEB_COMMIT)
            };
            let hosting = hosting_two(api, web);
            let request = request_two(Operation::OpenPullRequest);
            let end = run(&hosting, &mut FakePublisher::default(), 0, &request);
            assert_eq!(verdict(&end), &PASSED);
            assert_eq!(body_of(&hosting, "api"), becomes.unwrap_or(stands));
            assert_eq!(body_of(&hosting, "web"), LINK_TO_API);
        }
    }

    #[test]
    fn a_pull_request_that_joins_later_is_linked_from_the_older_one_unless_that_is_merged() {
        for (state, described) in [
            (PullState::Open, &["api", "web"][..]),
            (PullState::Merged, &["web"]),
        ] {
            let hosting = FakeHosting {
                listed: RefCell::new([("api".into(), with(state))].into()),
                ..FakeHosting::default()
            };
            let mut request = request_two(Operation::OpenPullRequest);
            request.repositories[1].pull_request = None;
            let end = run(&hosting, &mut FakePublisher::default(), 0, &request);
            assert_eq!(verdict(&end), &PASSED);
            let written = hosting.described.take();
            let names: Vec<_> = written.iter().map(|(name, _)| name.as_str()).collect();
            assert_eq!(names, described);
            assert_eq!(body_of(&hosting, "web"), LINK_TO_API);
        }
    }

    #[test]
    fn a_description_that_is_not_taken_with_its_links_is_written_again_or_stops_the_work() {
        // the requests compare both with their base, look for and open #7 and #9, and the seventh writes the description of #7
        let hosting = FakeHosting {
            fails_at: Some(7),
            refused_at: Some(12),
            ..FakeHosting::default()
        };
        let mut publisher = FakePublisher::default();
        cut(&hosting, &mut publisher, &opening_two(), "502 at 7");
        // the next turn reads each one before and after its push
        let end = run(&hosting, &mut publisher, 0, &opening_two());
        assert_eq!(refusal(&end), "404 at 12 (repository api)");
        assert_eq!(
            pull_requests(&end),
            [recorded("api", None), recorded("web", None)]
        );
        let end = run(&hosting, &mut publisher, 0, &opening_two());
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(hosting.described.borrow().len(), 2);
        assert_eq!(hosting.opened.borrow().len(), 2);

        // the budget is spent at the same request
        let hosting = FakeHosting {
            spent_at: Some(7),
            ..FakeHosting::default()
        };
        cut(&hosting, &mut publisher, &opening_two(), SPENT);
        let end = run(&hosting, &mut publisher, RESET + 1, &opening_two());
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(hosting.described.borrow().len(), 2);
    }

    #[test]
    fn a_description_too_long_with_its_links_is_told_before_the_first_push() {
        let report = "The rest of `steps/pull-request/web.md` is the description of the pull request and has 65537 characters with the links to the other pull requests of the work, but the hosting takes at most 65536.\n";
        for (length, report) in [(65_435, ""), (65_436, report)] {
            let mut request = opening_two();
            request.folder[1].content = format!("Title\n{}", "ł".repeat(length)).into_bytes();
            let hosting = FakeHosting::default();
            let mut publisher = FakePublisher::default();
            let end = run(&hosting, &mut publisher, 0, &request);
            if report.is_empty() {
                assert_eq!(verdict(&end), &PASSED);
                continue;
            }
            assert_eq!(file(&end, OPEN_REPORT), report);
            assert!(publisher.pushed.is_empty(), "nothing is published");
            // the comparison of each with its base
            assert_eq!(*hosting.requests.borrow(), 2);
        }
    }

    #[test]
    fn a_work_with_one_pull_request_has_no_links_and_costs_no_request_more() {
        for (operation, recorded, requests) in [
            (Operation::OpenPullRequest, None, 3),
            (Operation::OpenPullRequest, Some(7), 2),
            (Operation::WaitForChecks, Some(7), 3),
            (Operation::WaitForMerge, Some(7), 2),
            (Operation::Merge, Some(7), 3),
        ] {
            let api = recorded.map(|_| ("api".to_string(), open(COMMIT)));
            let hosting = FakeHosting {
                polls: RefCell::new([Ok((open(COMMIT), Checks::Pending))].into()),
                listed: RefCell::new(api.into_iter().collect()),
                ..FakeHosting::default()
            };
            let mut request = request(operation, Some("Title\n\nAlerts.\n"));
            request.repositories[0].pull_request = recorded;
            run(&hosting, &mut FakePublisher::default(), 0, &request);
            assert_eq!(hosting.requests.take(), requests, "{operation:?}");
            assert_eq!(hosting.described.take(), []);
        }
    }

    // a pull request with the commit of an earlier work
    fn of_earlier_work(number: u64, state: PullState) -> PullRequest {
        PullRequest {
            number,
            state,
            ..open(THEIRS)
        }
    }

    #[test]
    fn a_pull_request_an_earlier_work_left_under_the_same_branch_name_is_not_that_of_the_work() {
        for (first, last, published) in [
            (PullState::Merged, PullState::Closed, false),
            (PullState::Closed, PullState::Merged, false),
            // the work pushed and has yet to open its own
            (PullState::Merged, PullState::Closed, true),
        ] {
            let hosting = FakeHosting {
                earlier: vec![of_earlier_work(3, first), of_earlier_work(5, last)],
                polls: RefCell::new([Ok((open(COMMIT), Checks::Green))].into()),
                ..FakeHosting::default()
            };
            let run =
                |request: &StepRequest| run(&hosting, &mut FakePublisher::default(), 0, request);
            let mut opening = request(Operation::OpenPullRequest, Some("Title\n"));
            opening.repositories[0].pushed = published;
            let end = run(&opening);
            assert_eq!(verdict(&end), &PASSED, "beside a {last:?} one");
            assert_eq!(hosting.opened.borrow().len(), 1);
            assert_eq!(pull_requests(&end), [recorded("api", None)]);

            // the next step remembers nothing of this one: the engine recorded the number, and the name still finds
            // the last of the earlier work
            hosting.remembered.take();
            let mut request = request(Operation::WaitForChecks, None);
            request.repositories[0].pull_request = Some(7);
            assert_eq!(run(&request), NOT_YET);
            assert_eq!(pull_requests(&run(&request)), [recorded("api", Some(true))]);
            assert_eq!(clean_up(&hosting, &request, false), Vec::<String>::new());
            assert!(hosting.deleted.borrow().is_empty(), "#7 is open");
            assert_eq!(clean_up(&hosting, &request, true), Vec::<String>::new());
            let closed = hosting.closed.borrow();
            assert_eq!(closed.iter().map(|(n, _)| *n).collect::<Vec<_>>(), [7]);
        }
    }

    // a machine whose first pushes end so
    fn failing(answers: &[HostingError]) -> FakePublisher {
        FakePublisher {
            answers: answers.iter().cloned().map(Err).collect(),
            ..FakePublisher::default()
        }
    }

    // what Git says of a push that is no fast-forward
    fn fetch_first() -> HostingError {
        HostingError::Refused("fetch first".into())
    }

    fn pushed(end: &StepEnd) -> &[String] {
        match end {
            StepEnd::Stopped { pushed, .. } => pushed,
            other => panic!("expected a stop, found {other:?}"),
        }
    }

    #[test]
    fn a_first_push_onto_commits_of_somebody_else_stops_the_work_and_a_retry_pushes_once_more() {
        let hosting = |state, tip: Option<&str>| FakeHosting {
            earlier: vec![of_earlier_work(3, state)],
            tip: tip.map(String::from),
            ..FakeHosting::default()
        };
        let foreign = |repository: &str| StopReason::ForeignCommits {
            repository: repository.into(),
            branch: BRANCH.into(),
        };
        let taken = hosting(PullState::Open, Some(THEIRS));
        let mut publisher = failing(&[fetch_first(), fetch_first()]);
        let step = request(Operation::OpenPullRequest, Some("Title\n"));
        for pushes in [1, 2] {
            let end = run(&taken, &mut publisher, 0, &step);
            assert_eq!(stop(&end), &foreign("api"));
            assert_eq!((pull_requests(&end), pushed(&end)), (&[][..], &[][..]));
            assert_eq!(publisher.pushed.len(), pushes);
            assert!(taken.opened.borrow().is_empty());
            taken.remembered.take();
        }

        // the owner deletes the old branch, which closes #3, and retries
        let gone = hosting(PullState::Closed, None);
        let end = run(&gone, &mut publisher, 0, &step);
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(pull_requests(&end), [recorded("api", None)]);

        // the stop in web tells what the visit did in api before it
        let web = FakeHosting {
            tip: Some(THEIRS.into()),
            ..FakeHosting::default()
        };
        let mut publisher = FakePublisher {
            answers: [Ok(()), Err(fetch_first())].into(),
            ..FakePublisher::default()
        };
        let end = run(&web, &mut publisher, 0, &opening_two());
        assert_eq!(stop(&end), &foreign("web"));
        assert_eq!(pull_requests(&end), [recorded("api", None)]);
        assert_eq!(pushed(&end), ["api"]);
    }

    #[test]
    fn a_refused_push_onto_a_branch_of_the_work_or_of_a_lost_commit_stays_a_refusal() {
        let lost = || HostingError::Lost("lost".into());
        let of_the_round_before = || Some(open(EARLIER));
        for (story, refused, tip, published, recorded, existing) in [
            ("no branch", fetch_first(), None, false, None, None),
            (
                "of an earlier round",
                fetch_first(),
                Some(EARLIER),
                false,
                None,
                None,
            ),
            (
                "nothing but the base",
                fetch_first(),
                Some(BASE),
                false,
                None,
                None,
            ),
            (
                "the commit is lost",
                lost(),
                Some(THEIRS),
                false,
                None,
                None,
            ),
            // somebody added a commit by hand to what the work had pushed
            (
                "a push is recorded",
                fetch_first(),
                Some(THEIRS),
                true,
                None,
                None,
            ),
            (
                "a pull request is recorded",
                fetch_first(),
                Some(THEIRS),
                false,
                Some(7),
                Some(open(THEIRS)),
            ),
            (
                "the hosting has yet to show the commit in the pull request",
                fetch_first(),
                Some(THEIRS),
                false,
                None,
                of_the_round_before(),
            ),
        ] {
            let hosting = FakeHosting {
                tip: tip.map(String::from),
                existing: RefCell::new(existing),
                ..FakeHosting::default()
            };
            let mut step = request(Operation::OpenPullRequest, Some("Title\n"));
            let api = &mut step.repositories[0];
            api.recorded.insert(0, EARLIER.into());
            (api.pushed, api.pull_request) = (published, recorded);
            let cause = format!("{refused} (repository api)");
            let end = run(&hosting, &mut failing(&[refused]), 0, &step);
            assert_eq!(refusal(&end), cause, "{story}");
            // the cleanup deletes the branch of a push that is told, whatever it holds
            assert!(pushed(&end).is_empty(), "{story}");
        }
    }

    #[test]
    fn a_stop_tells_of_a_push_that_passed_and_the_end_deletes_its_branch_as_it_stands() {
        // the hosting refuses the pull request, at once or after a turn that a failure cut short
        let refused = |fails_at| FakeHosting {
            open_refusal: Some("422 base invalid".into()),
            fails_at,
            ..FakeHosting::default()
        };
        let mut step = request(Operation::OpenPullRequest, Some("Title\n"));
        let end = run(&refused(None), &mut FakePublisher::default(), 0, &step);
        assert_eq!(refusal(&end), "422 base invalid (repository api)");
        assert_eq!(
            (pull_requests(&end), pushed(&end)),
            (&[][..], &["api".to_string()][..])
        );

        // somebody adds a commit between the push of one turn and that of the next
        let hosting = FakeHosting {
            tip: Some(THEIRS.into()),
            ..refused(Some(3))
        };
        let mut publisher = FakePublisher {
            answers: [Ok(()), Err(fetch_first())].into(),
            ..FakePublisher::default()
        };
        cut(&hosting, &mut publisher, &step, "502 at 3");
        let end = run(&hosting, &mut publisher, 0, &step);
        assert_eq!(refusal(&end), "fetch first (repository api)");
        assert_eq!(pushed(&end), ["api"]);

        // a branch that holds the commit already is one that the work pushed
        let hosting = FakeHosting {
            tip: Some(COMMIT.into()),
            ..refused(None)
        };
        let end = run(&hosting, &mut failing(&[fetch_first()]), 0, &step);
        assert_eq!(pushed(&end), ["api"]);

        // the stop is recorded, and a commit is added by hand before the owner ends the work
        step.repositories[0].pushed = true;
        let hosting = FakeHosting {
            tip: Some(THEIRS.into()),
            ..FakeHosting::default()
        };
        assert_eq!(clean_up(&hosting, &step, true), Vec::<String>::new());
        assert_eq!(*hosting.deleted.borrow(), [BRANCH]);
        assert_eq!(hosting.requests.take(), 2, "nothing asked for the tip");
    }

    #[test]
    fn an_open_pull_request_on_a_commit_of_an_earlier_round_is_that_of_the_work() {
        let of = |operation| {
            let mut request = request(operation, Some("Title\n"));
            request.repositories[0].recorded.insert(0, EARLIER.into());
            request
        };
        let hosting = || FakeHosting {
            existing: RefCell::new(Some(open(EARLIER))),
            ..FakeHosting::default()
        };
        // the hosting has yet to show the last push, so each comes back later
        for operation in Operation::ALL {
            let hosting = hosting();
            let request = of(operation);
            let end = run(&hosting, &mut FakePublisher::default(), 0, &request);
            assert_eq!(end, NOT_YET, "{operation:?}");
            assert!(hosting.opened.borrow().is_empty());
        }
        let hosting = hosting();
        let request = of(Operation::WaitForChecks);
        assert_eq!(clean_up(&hosting, &request, true), Vec::<String>::new());
        assert_eq!(hosting.closed.borrow().len(), 1);
        assert_eq!(*hosting.deleted.borrow(), [BRANCH]);

        // on a branch that the work pushed to, also one with a commit that was added by hand
        let hosting = FakeHosting {
            existing: RefCell::new(Some(open(THEIRS))),
            ..FakeHosting::default()
        };
        let mut request = of(Operation::WaitForMerge);
        request.repositories[0].pushed = true;
        let end = run(&hosting, &mut FakePublisher::default(), 0, &request);
        assert_eq!(end, NOT_YET);
    }

    #[test]
    fn a_refused_push_of_a_later_round_still_records_the_pull_request_of_the_work() {
        for (state, found) in [
            (PullState::Open, recorded("api", None)),
            (PullState::Merged, recorded_merged("api")),
        ] {
            let of_the_round_before = PullRequest {
                head: BASE.into(),
                ..with(state)
            };
            let hosting = FakeHosting {
                existing: RefCell::new(Some(of_the_round_before)),
                ..FakeHosting::default()
            };
            let mut publisher = FakePublisher {
                answers: [Err(HostingError::Refused("fetch first".into()))].into(),
                ..FakePublisher::default()
            };
            let mut step = request(Operation::OpenPullRequest, Some("Title\n"));
            step.repositories[0].pull_request = Some(7);
            let end = run(&hosting, &mut publisher, 0, &step);
            assert_eq!(refusal(&end), "fetch first (repository api)");
            assert_eq!(pull_requests(&end), [found]);
        }
    }

    #[test]
    fn a_later_round_of_open_pull_request_asks_for_the_recorded_pull_request_alone() {
        let push = (BRANCH.to_string(), COMMIT.to_string());
        // open on the commit of the round before until the push, or merged on that of this one
        for (pulls, pushed, found) in [
            (
                vec![open(BASE), open(COMMIT)],
                vec![push],
                recorded("api", None),
            ),
            (
                vec![with(PullState::Merged)],
                vec![],
                recorded_merged("api"),
            ),
        ] {
            let polls = pulls.into_iter().map(|pull| Ok((pull, Checks::Pending)));
            let hosting = FakeHosting {
                earlier: vec![of_earlier_work(9, PullState::Closed)],
                polls: RefCell::new(polls.collect()),
                ..FakeHosting::default()
            };
            let mut publisher = FakePublisher::default();
            let mut request = request(Operation::OpenPullRequest, Some("Title\n"));
            request.repositories[0].pull_request = Some(7);
            let end = run(&hosting, &mut publisher, 0, &request);
            assert_eq!(pull_requests(&end), [found]);
            assert!(hosting.opened.borrow().is_empty());
            assert_eq!(publisher.pushed, pushed);
        }
    }

    #[test]
    fn a_later_round_of_open_pull_request_judges_its_pull_request_again_after_the_push() {
        // the turn after the push, which found #7 as it is `now` and #9 on the commit `web`; until then #7 held the
        // commit of the round before
        let next = |now: PullRequest, web: &str, several: bool| {
            let polls = [open(BASE), now.clone()].map(|pull| Ok((pull, Checks::Pending)));
            let hosting = FakeHosting {
                existing: RefCell::new(Some(now)),
                polls: RefCell::new(polls.into()),
                listed: RefCell::new([("web".into(), of_web(open(web)))].into()),
                ..FakeHosting::default()
            };
            let mut publisher = FakePublisher::default();
            let mut request = request_two(Operation::OpenPullRequest);
            request.repositories[1].writable = several;
            let mut turn = |now| run(&hosting, &mut publisher, now, &request);
            assert_eq!(turn(0), NOT_YET);
            (turn(10), hosting.opened.take().len())
        };

        // the owner merged it during the push: the pushed commit gets one of its own where the work writes to api alone,
        // and has no place where it writes to several repositories
        let merged = || PullRequest {
            state: PullState::Merged,
            ..open(BASE)
        };
        let (end, opened) = next(merged(), WEB_COMMIT, false);
        assert_eq!((verdict(&end), opened), (&PASSED, 1));
        let (end, opened) = next(merged(), WEB_COMMIT, true);
        let refused = refusal(&end).contains("needs a new work");
        assert_eq!((refused, opened), (true, 0), "{end:?}");
        let repository = "api".to_string();
        let closed = StopReason::PullRequestClosed { repository };
        let (end, opened) = next(with(PullState::Closed), WEB_COMMIT, true);
        assert_eq!((stop(&end), opened), (&closed, 0));

        // the hosting never brings either up to the push, which the next step tells the owner
        let (end, opened) = next(open(BASE), BASE, true);
        assert_eq!((verdict(&end), opened), (&PASSED, 0));

        // the first push of web fails, so the hosting has the interval after that of the second turn to show it
        let failed = Err(HostingError::Transient("network".into()));
        let mut publisher = FakePublisher {
            answers: [Ok(()), failed].into(),
            ..FakePublisher::default()
        };
        let hosting = hosting_two(open(BASE), open(BASE));
        let request = request_two(Operation::OpenPullRequest);
        cut(&hosting, &mut publisher, &request, "network");
        let mut turn = |now| run(&hosting, &mut publisher, now, &request);
        assert_eq!(turn(10), NOT_YET);
        assert_eq!(verdict(&turn(20)), &PASSED);
    }

    #[test]
    fn an_open_pull_request_behind_its_push_passes_the_step_only_after_an_interval_by_the_clock() {
        // #7 holds the commit of the round before, and the hosting never brings it up to the push
        let behind = |state| PullRequest {
            state,
            ..open(BASE)
        };
        let cut_short = |state, fails_at, spent_at| FakeHosting {
            fails_at,
            spent_at,
            ..hosting_two(behind(state), open(WEB_COMMIT))
        };
        let by_hand = [PullState::Open, PullState::Closed, PullState::Open]
            .map(|state| Ok((behind(state), Checks::Pending)));
        // how the first turn ends, and how many seconds later the next one comes
        for (story, hosting, wait) in [
            (
                "the push went to a closed one, and the request that opens it again failed",
                cut_short(PullState::Closed, Some(2), None),
                10,
            ),
            (
                "the read after the push met the spent budget",
                cut_short(PullState::Open, None, Some(2)),
                1,
            ),
            (
                "the read of #9 met the spent budget",
                cut_short(PullState::Open, None, Some(3)),
                1,
            ),
            (
                "the owner closed it during the push and opened it again by hand",
                FakeHosting {
                    polls: RefCell::new(by_hand.into()),
                    listed: RefCell::new([("web".into(), of_web(open(WEB_COMMIT)))].into()),
                    ..FakeHosting::default()
                },
                10,
            ),
        ] {
            let mut publisher = FakePublisher::default();
            let mut request = request_two(Operation::OpenPullRequest);
            reopening(&mut request, true);
            let mut turn = |now| run(&hosting, &mut publisher, now, &request);
            assert_eq!(turn(RESET), held(wait), "{story}");
            assert_eq!(turn(RESET + wait), NOT_YET, "{story}");
            assert_eq!(verdict(&turn(RESET + wait + 10)), &PASSED, "{story}");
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
            let end = run(&hosting, &mut publisher, 0, &request);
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
        for fails_at in [1, 2, 3] {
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
        for (state, published) in [
            (PullState::Open, false),
            (PullState::Merged, false),
            (PullState::Closed, false),
            // also once the work pushed to the branch
            (PullState::Merged, true),
            (PullState::Closed, true),
        ] {
            let hosting = FakeHosting {
                earlier: vec![of_earlier_work(3, state)],
                ..FakeHosting::default()
            };
            let request = |operation| {
                let mut request = request(operation, None);
                request.repositories[0].pushed = published;
                request
            };
            for operation in [
                Operation::WaitForChecks,
                Operation::WaitForMerge,
                Operation::Merge,
            ] {
                let end = run(
                    &hosting,
                    &mut FakePublisher::default(),
                    0,
                    &request(operation),
                );
                match stop(&end) {
                    StopReason::ChecksWithoutResult { cause } => assert_eq!(cause, none),
                    other => {
                        let cause = format!("{none} (repository api)");
                        let open = Vec::new();
                        assert_eq!(other, &StopReason::HostingRefused { cause, open });
                    }
                }
            }
            let request = request(Operation::WaitForChecks);
            assert_eq!(clean_up(&hosting, &request, false), Vec::<String>::new());
            assert!(hosting.deleted.borrow().is_empty());
        }
    }

    #[test]
    fn open_pull_request_does_not_pass_with_one_line_for_each_thing_that_is_missing() {
        let hosting = FakeHosting::default();
        let mut publisher = FakePublisher::default();
        let mut undescribed = request(Operation::OpenPullRequest, None);
        let end = run(&hosting, &mut publisher, 0, &undescribed);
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
            let end = run(&hosting, &mut publisher, 0, &undescribed);
            assert_eq!(
                file(&end, OPEN_REPORT),
                "No repository of the work has a recorded commit, so there is no branch to publish.\n"
            );
        }
    }

    #[test]
    fn a_repository_whose_base_holds_its_commit_has_nothing_to_publish_to_wait_for_or_to_merge() {
        // a session took in the base of web, which moved, and committed in api alone
        let two = |operation| {
            let mut request = request_two(operation);
            request.repositories[1].pull_request = None;
            request.folder.pop();
            request
        };
        let hosting = || FakeHosting {
            on_base: vec!["web"],
            listed: RefCell::new([("api".into(), open(COMMIT))].into()),
            polls: RefCell::new([Ok((open(COMMIT), Checks::Green))].into()),
            ..FakeHosting::default()
        };
        let walked = hosting();
        let mut publisher = FakePublisher::default();
        let mut turn = |operation| run(&walked, &mut publisher, 0, &two(operation));
        let opened = turn(Operation::OpenPullRequest);
        assert_eq!(pull_requests(&opened), [recorded("api", None)]);
        assert_eq!(turn(Operation::WaitForChecks), NOT_YET);
        let green = turn(Operation::WaitForChecks);
        assert_eq!(pull_requests(&green), [recorded("api", Some(true))]);
        assert_eq!(verdict(&turn(Operation::Merge)), &PASSED);
        assert_eq!(merged(&walked), ["api"]);
        assert_eq!(verdict(&turn(Operation::WaitForMerge)), &PASSED);
        assert_eq!(publisher.pushed, [(BRANCH.into(), COMMIT.into())]);

        // the owner passed an Open pull request that recorded none, as every repository only took in its base
        let none = FakeHosting {
            on_base: vec!["api", "web"],
            ..FakeHosting::default()
        };
        let mut turn = |operation| {
            let mut request = two(operation);
            request.repositories[0].pull_request = None;
            run(&none, &mut publisher, 0, &request)
        };
        let checks = turn(Operation::WaitForChecks);
        let StopReason::ChecksWithoutResult { cause } = stop(&checks) else {
            panic!("{checks:?}")
        };
        assert_eq!(
            cause,
            "no repository of the work has a recorded commit, so no pull request has checks"
        );
        assert_eq!(verdict(&turn(Operation::Merge)), &PASSED);
        assert_eq!(verdict(&turn(Operation::WaitForMerge)), &PASSED);

        // a comparison that fails for a while ends the turn, and it is no green poll
        let failing = FakeHosting {
            fails_at: Some(6),
            ..hosting()
        };
        let request = two(Operation::WaitForChecks);
        let mut publisher = FakePublisher::default();
        assert_eq!(run(&failing, &mut publisher, 0, &request), NOT_YET);
        cut(&failing, &mut publisher, &request, "502 at 6");
        assert_eq!(run(&failing, &mut publisher, 0, &request), NOT_YET);
        assert_eq!(
            verdict(&run(&failing, &mut publisher, 0, &request)),
            &PASSED
        );
    }

    #[test]
    fn open_pull_request_tells_a_commit_the_base_holds_from_one_that_was_merged_unrecorded() {
        let request = request(Operation::OpenPullRequest, Some("Title\n"));
        let mut publisher = FakePublisher::default();
        let hosting = |earlier| FakeHosting {
            on_base: vec!["api"],
            earlier,
            ..FakeHosting::default()
        };
        let end = run(&hosting(Vec::new()), &mut publisher, 0, &request);
        assert_eq!(
            file(&end, OPEN_REPORT),
            "No repository of the work has a recorded commit, so there is no branch to publish.\n"
        );
        // the owner merged the pull request of a step that stopped before it recorded it
        let merged = hosting(vec![with(PullState::Merged)]);
        let end = run(&merged, &mut publisher, 0, &request);
        assert_eq!(pull_requests(&end), [recorded_merged("api")]);
        assert!(publisher.pushed.is_empty());

        // a refused comparison leaves the refusal to the requests that publish
        let refused = FakeHosting {
            refused_at: Some(1),
            ..FakeHosting::default()
        };
        assert_eq!(
            verdict(&run(&refused, &mut publisher, 0, &request)),
            &PASSED
        );
        assert_eq!(publisher.pushed.len(), 1);
    }

    #[test]
    fn a_title_or_a_description_longer_than_the_hosting_takes_does_not_pass_with_a_line_for_each() {
        let title_line = "The first line of `steps/pull-request/api.md` is the title of the pull request and has 257 characters, but the hosting takes at most 256.\n";
        let description_line = "The rest of `steps/pull-request/api.md` is the description of the pull request and has 65537 characters, but the hosting takes at most 65536.\n";
        for (title, description, report) in [
            (256, 65_536, String::new()),
            (257, 65_536, title_line.into()),
            (256, 65_537, description_line.into()),
            (257, 65_537, format!("{title_line}{description_line}")),
        ] {
            // a letter of two bytes is one character
            let [title, description] = [title, description].map(|length| "ł".repeat(length));
            let text = format!("# {title}\n\n{description}\n");
            let request = request(Operation::OpenPullRequest, Some(&text));
            let hosting = FakeHosting::default();
            let mut publisher = FakePublisher::default();
            let end = run(&hosting, &mut publisher, 0, &request);
            if report.is_empty() {
                assert_eq!(verdict(&end), &PASSED);
                assert_eq!(*hosting.opened.borrow(), [(title, description)]);
                continue;
            }
            assert_eq!(file(&end, OPEN_REPORT), report);
            assert!(publisher.pushed.is_empty(), "nothing is published");
            assert_eq!(*hosting.requests.borrow(), 1, "after the comparison");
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
        let end = run(&hosting, &mut publisher, 0, &request);
        assert!(refusal(&end).contains("protected branch"), "{end:?}");
        assert!(hosting.opened.borrow().is_empty());
        assert!(hosting.told.borrow().is_empty(), "the state names it");
    }

    #[test]
    fn a_refused_push_stops_no_work_whose_branch_holds_the_commit_already() {
        let refused_push = || FakePublisher {
            answers: VecDeque::from([Err(HostingError::Refused("lost".into()))]),
            ..FakePublisher::default()
        };
        let step = request(Operation::OpenPullRequest, Some("Title\n"));
        for (existing, opened) in [(Some(open(COMMIT)), 0), (None, 1)] {
            let hosting = FakeHosting {
                existing: RefCell::new(existing),
                tip: Some(COMMIT.into()),
                ..FakeHosting::default()
            };
            let end = run(&hosting, &mut refused_push(), 0, &step);
            assert_eq!(verdict(&end), &PASSED);
            assert_eq!(hosting.opened.borrow().len(), opened);
        }
        // a branch that is not there, and one at another commit
        for tip in [None, Some(BASE.into())] {
            let hosting = FakeHosting {
                tip,
                ..FakeHosting::default()
            };
            let end = run(&hosting, &mut refused_push(), 0, &step);
            assert_eq!(refusal(&end), "lost (repository api)");
            assert!(hosting.opened.borrow().is_empty());
        }
        let hosting = FakeHosting {
            fails_at: Some(2),
            ..FakeHosting::default()
        };
        cut(&hosting, &mut refused_push(), &step, "502 at 2");
    }

    #[test]
    fn a_refused_pull_request_stops_the_work() {
        // also where the read that looks for one opened meanwhile is refused too
        for refused_at in [None, Some(4)] {
            let hosting = FakeHosting {
                open_refusal: Some("422 base invalid".into()),
                refused_at,
                ..FakeHosting::default()
            };
            let end = run(
                &hosting,
                &mut FakePublisher::default(),
                0,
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
            0,
            &request(Operation::OpenPullRequest, Some("Title\n")),
        );
        assert_eq!(verdict(&end), &PASSED);
        assert!(file(&end, PULL_REQUESTS_FILE).contains("api: https://hosting/pull/7 #7"));
    }

    #[test]
    fn a_closed_pull_request_stops_the_work_and_the_answer_opens_it_again() {
        // after a retry it holds the commit, and after a way back that of the round before
        for head in [COMMIT, BASE] {
            let hosting = FakeHosting {
                existing: RefCell::new(Some(PullRequest {
                    state: PullState::Closed,
                    ..open(head)
                })),
                ..FakeHosting::default()
            };
            let mut publisher = FakePublisher::default();
            let mut request = request(Operation::OpenPullRequest, Some("Title\n"));
            request.repositories[0].pull_request = Some(7);
            let end = run(&hosting, &mut publisher, 0, &request);
            assert_eq!(
                stop(&end),
                &StopReason::PullRequestClosed {
                    repository: "api".into()
                }
            );
            assert!(publisher.pushed.is_empty());

            reopening(&mut request, true);
            let end = run(&hosting, &mut publisher, 0, &request);
            assert_eq!(verdict(&end), &PASSED);
            assert_eq!(*hosting.reopened.borrow(), [7]);
            assert_eq!(publisher.pushed.len(), 1);
            assert!(hosting.opened.borrow().is_empty());
        }
    }

    fn waiting(polls: Vec<Result<(PullRequest, Checks), HostingError>>) -> StepEnd {
        waiting_after(polls, 60, 0)
    }

    // The wait with a time limit, one turn for each poll: the first after the work already waited `waited` seconds at
    // the step, each other one 10 seconds later. Every turn but the last lets the walker go until the next.
    fn waiting_after(
        polls: Vec<Result<(PullRequest, Checks), HostingError>>,
        limit: u64,
        waited: u64,
    ) -> StepEnd {
        let hosting = FakeHosting::default();
        let mut request = request(Operation::WaitForChecks, None);
        request.repositories[0].pull_request = Some(7);
        request.waited = Duration::from_secs(waited);
        let mut end = NOT_YET;
        for poll in polls {
            let not_yet = matches!(end, StepEnd::NotYet { .. });
            assert!(not_yet, "before {:?}, {poll:?}: {end:?}", request.waited);
            *hosting.polls.borrow_mut() = [poll].into();
            let now = request.waited.as_secs();
            end = run_with_limit(
                &hosting,
                &mut FakePublisher::default(),
                now,
                &request,
                limit,
            );
            request.waited += Duration::from_secs(10);
        }
        end
    }

    // The same for a work that writes to api and to web, each with its own answer to a poll.
    fn waiting_two(polls: Vec<[(PullRequest, Checks); 2]>, limit: u64, waited: u64) -> StepEnd {
        let hosting = FakeHosting {
            // one that is merged on another commit holds that of the work
            on_base: vec!["api"],
            ..FakeHosting::default()
        };
        let mut request = request_two(Operation::WaitForChecks);
        request.waited = Duration::from_secs(waited);
        let mut end = NOT_YET;
        for [api, mut web] in polls {
            assert_eq!(end, NOT_YET, "before {:?}", request.waited);
            web.0.head = WEB_COMMIT.into();
            // the checks are read of an open pull request that is known to have no conflict
            let read = [&api, &web]
                .into_iter()
                .filter(|(pull, _)| pull.state == PullState::Open && pull.conflicts == Some(false));
            *hosting.polls.borrow_mut() = read.cloned().map(Ok).collect();
            *hosting.listed.borrow_mut() =
                [("api".into(), api.0), ("web".into(), of_web(web.0))].into();
            end = run_with_limit(&hosting, &mut FakePublisher::default(), 0, &request, limit);
            request.waited += Duration::from_secs(10);
        }
        end
    }

    fn conflicts(end: &StepEnd) -> &[Conflict] {
        match end {
            StepEnd::Handed(outcome) => &outcome.conflicts,
            other => panic!("expected a result, found {other:?}"),
        }
    }

    #[test]
    fn green_checks_pass_after_polling() {
        let end = waiting(vec![
            Ok((open(COMMIT), Checks::Unlisted)),
            Ok((open(COMMIT), Checks::Pending)),
            Ok((open(COMMIT), Checks::Pending)),
            Ok((open(COMMIT), Checks::Green)),
            Ok((open(COMMIT), Checks::Green)),
        ]);
        assert_eq!(verdict(&end), &PASSED);
    }

    #[test]
    fn green_checks_pass_at_the_second_green_poll_in_a_row() {
        // a job of the CI that waits for another is listed only once that one has ended
        let green = || Ok((open(COMMIT), Checks::Green));
        for between in [
            Ok((open(COMMIT), Checks::Pending)),
            Ok((open(COMMIT), Checks::Unlisted)),
            Ok((unknown(), Checks::Green)),
            Err(HostingError::Transient("502".into())),
        ] {
            let mut polls = vec![green(), between.clone(), green()];
            assert_eq!(waiting(polls.clone()), NOT_YET, "after {between:?}");
            polls.push(green());
            assert_eq!(verdict(&waiting(polls)), &PASSED, "after {between:?}");
        }

        // the 502 above meets the read of the pull request, this one the read of its checks
        let hosting = FakeHosting {
            fails_at: Some(5),
            polls: RefCell::new([green()].into()),
            ..FakeHosting::default()
        };
        let mut request = request(Operation::WaitForChecks, None);
        request.repositories[0].pull_request = Some(7);
        let turn = || run(&hosting, &mut FakePublisher::default(), 0, &request);
        assert_eq!([turn(), turn(), turn()], [NOT_YET; 3]);
        assert_eq!(hosting.told.take(), ["502 at 5"]);
        assert_eq!(verdict(&turn()), &PASSED);

        // a turn that the spent budget cuts short is no poll between the two
        let spent = Err(HostingError::Spent { resets_at: 15 });
        assert_eq!(verdict(&waiting(vec![green(), spent, green()])), &PASSED);

        let lint = red("lint");
        let end = waiting(vec![green(), Ok((open(COMMIT), lint))]);
        assert!(file(&end, "checks/api.md").ends_with("\n\nlint\n"));

        // the first of the two ends no wait past the time limit either
        let end = waiting_after(vec![green(), green()], 60, 60);
        assert_eq!(verdict(&end), &PASSED);
    }

    #[test]
    fn what_a_turn_reads_before_the_budget_cuts_it_short_can_start_the_count_of_green_polls_again()
    {
        let green = || Ok((open(COMMIT), Checks::Green));
        let lint = red("lint");
        let checks = "build cancelled".into();
        // the pull request of api and its checks, the requests that read them, and whether the count goes on
        for (pull, checks, requests, goes_on) in [
            (open(COMMIT), Checks::Green, 3, true),
            (open(COMMIT), Checks::Pending, 3, false),
            (open(COMMIT), Checks::Unlisted, 3, false),
            (open(COMMIT), Checks::NoResult { checks }, 3, false),
            (open(COMMIT), lint, 3, false),
            (conflicting(COMMIT), Checks::Green, 2, false),
            (unknown(), Checks::Green, 1, false),
        ] {
            let mut hosting = hosting_two(open(COMMIT), open(WEB_COMMIT));
            let request = request_two(Operation::WaitForChecks);
            let turn = |hosting: &FakeHosting, now| {
                let mut publisher = FakePublisher::default();
                run(hosting, &mut publisher, now, &request)
            };
            hosting.polls = RefCell::new([green()].into());
            assert_eq!(turn(&hosting, 0), NOT_YET);

            // the first request for web meets the spent budget
            let read = format!("after {checks:?} at {:?}", pull.conflicts);
            hosting.spent_at = Some(*hosting.requests.borrow() + requests + 1);
            hosting.listed.borrow_mut().insert("api".into(), pull);
            hosting.polls = RefCell::new([Ok((open(COMMIT), checks))].into());
            assert_eq!(turn(&hosting, 0), held(RESET + 1), "{read}");

            hosting.listed = hosting_two(open(COMMIT), open(WEB_COMMIT)).listed;
            hosting.polls = RefCell::new([green()].into());
            let end = turn(&hosting, RESET + 1);
            assert_eq!(end != NOT_YET, goes_on, "{read}: {end:?}");
        }
    }

    #[test]
    fn a_poll_is_green_only_where_the_checks_of_every_repository_are() {
        let read = |checks| (open(COMMIT), checks);
        for api in [
            read(Checks::Green),
            (with(PullState::Merged), Checks::Green),
        ] {
            let poll = |web| [api.clone(), read(web)];
            let mut polls = vec![poll(Checks::Pending), poll(Checks::Green)];
            assert_eq!(waiting_two(polls.clone(), 60, 0), NOT_YET);
            polls.push(poll(Checks::Green));
            assert_eq!(verdict(&waiting_two(polls, 60, 0)), &PASSED);

            // two polls in a row do not pass an empty list, and the third stops the work at 300 s
            let end = waiting_two(vec![poll(Checks::Unlisted); 3], 3600, 280);
            let cause = format!("the hosting lists no check for the commit {WEB_COMMIT} of web");
            assert_eq!(stop(&end), &StopReason::ChecksWithoutResult { cause });

            let end = waiting_two(vec![poll(without())], 60, 0);
            let cause = "the checks of web ended with no result: build cancelled".into();
            assert_eq!(stop(&end), &StopReason::ChecksWithoutResult { cause });
        }

        // nor does an empty list or a check with no result end the wait while the checks of another repository run,
        // which the time limit does
        for (api, late) in [(Checks::Unlisted, "web, api"), (without(), "web")] {
            let polls = vec![[read(api), read(Checks::Pending)]];
            assert_eq!(waiting_two(polls.clone(), 3600, 300), NOT_YET);
            let cause = format!("the checks of {late} did not end within the limit of 3600 s");
            let end = waiting_two(polls, 3600, 3600);
            assert_eq!(stop(&end), &StopReason::ChecksWithoutResult { cause });
        }
    }

    #[test]
    fn wait_for_checks_hands_back_each_pull_request_with_the_checks_it_read() {
        let beside = |api| vec![api, recorded("web", Some(true))];
        for (api, checks, read) in [
            (
                open(COMMIT),
                vec![Checks::Green, red("lint")],
                vec![recorded("api", Some(true)), recorded("web", Some(false))],
            ),
            (
                open(COMMIT),
                vec![without(), red("lint")],
                vec![recorded("api", None), recorded("web", Some(false))],
            ),
            (
                with(PullState::Merged),
                vec![Checks::Green],
                beside(recorded_merged("api")),
            ),
            (
                conflicting(COMMIT),
                vec![Checks::Green],
                beside(recorded("api", None)),
            ),
        ] {
            let polls = checks.into_iter().map(|checks| Ok((open(COMMIT), checks)));
            let hosting = FakeHosting {
                polls: RefCell::new(polls.collect()),
                ..hosting_two(api, open(WEB_COMMIT))
            };
            let mut request = request(Operation::WaitForChecks, None);
            request.repositories[1].writable = true;
            request.repositories[1].commit = Some(WEB_COMMIT.into());
            let end = resumed(&hosting, &mut FakePublisher::default(), &request);
            assert_eq!(pull_requests(&end), read);
        }
    }

    #[test]
    fn red_checks_do_not_pass_with_the_log() {
        let end = waiting(vec![Ok((open(COMMIT), red("check: failure\nFAIL exists")))]);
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

    fn reports(end: &StepEnd) -> Vec<&str> {
        match end {
            StepEnd::Handed(outcome) => outcome.files.iter().map(|f| f.path.as_str()).collect(),
            other => panic!("expected a result, found {other:?}"),
        }
    }

    #[test]
    fn red_checks_are_judged_once_every_check_of_every_repository_has_ended() {
        let read = |checks| (open(COMMIT), checks);
        let beside = |web| [read(red("lint")), read(web)];

        // one way back carries the logs of both
        let end = waiting_two(vec![beside(Checks::Pending), beside(red("types"))], 3600, 0);
        assert_eq!(reports(&end), ["checks/api.md", "checks/web.md"]);
        assert!(file(&end, "checks/api.md").ends_with(" are red\n\nlint\n"));
        assert!(file(&end, "checks/web.md").ends_with(" are red\n\ntypes\n"));
        assert!(conflicts(&end).is_empty(), "red checks use a round");
        assert_eq!(
            verdict(&end),
            &Verdict::NotPassed {
                report: "checks/api.md".into()
            }
        );

        // a log that no session gets yet is not read
        let hosting = FakeHosting {
            polls: RefCell::new([Ok(read(red("lint"))), Ok(read(Checks::Pending))].into()),
            ..hosting_two(open(COMMIT), open(WEB_COMMIT))
        };
        let request = request_two(Operation::WaitForChecks);
        let end = run(&hosting, &mut FakePublisher::default(), 0, &request);
        assert_eq!((end, hosting.requests.take()), (NOT_YET, 6));

        // checks that still run at the time limit, and an empty list after its 300 seconds, hold red ones no longer
        for (web, limit, last) in [(Checks::Pending, 60, 60), (Checks::Unlisted, 3600, 300)] {
            let polls = vec![beside(web); 2];
            let end = waiting_two(polls.clone(), limit, last - 10);
            assert_eq!(reports(&end), ["checks/api.md"], "{polls:?}");
            assert_eq!(waiting_two(polls, limit, last - 20), NOT_YET);
        }
        // a conflict that the hosting was first asked for past the limit does so for one more poll
        let asked = [read(red("lint")), (unknown(), Checks::Green)];
        assert_eq!(waiting_two(vec![asked.clone()], 60, 60), NOT_YET);
        let end = waiting_two(vec![asked; 2], 60, 60);
        assert_eq!(reports(&end), ["checks/api.md"]);

        // they win over checks that ended with no result
        let end = waiting_two(vec![beside(without())], 60, 0);
        assert_eq!(reports(&end), ["checks/api.md"]);
    }

    #[test]
    fn a_conflict_sends_the_work_back_at_once_and_without_a_round_unless_red_checks_are_judged() {
        let conflict = || (conflicting(COMMIT), Checks::Green);
        for web in [Checks::Pending, Checks::Unlisted, without()] {
            let end = waiting_two(vec![[conflict(), (open(COMMIT), web)]], 60, 0);
            assert_eq!(reports(&end), ["conflicts/api.md"]);
            assert_eq!(conflicts(&end).len(), 1);
        }
        let end = waiting_two(vec![[conflict(), (open(COMMIT), red("lint"))]], 60, 0);
        assert_eq!(reports(&end), ["checks/web.md", "conflicts/api.md"]);
        let beside = Conflict {
            repository: "api".into(),
            base: "main".into(),
            commit: BASE.into(),
        };
        assert_eq!(conflicts(&end), [beside]);

        // the red checks of web are not judged while those of docs run, so their log is not read
        let polls = [red("lint"), Checks::Pending].map(|checks| Ok((open(COMMIT), checks)));
        let hosting = FakeHosting {
            polls: RefCell::new(polls.into()),
            ..hosting_two(conflicting(COMMIT), open(WEB_COMMIT))
        };
        let docs = of_web(open(WEB_COMMIT));
        hosting.listed.borrow_mut().insert("docs".into(), docs);
        let mut request = request_two(Operation::WaitForChecks);
        request.repositories.push(StepRepository {
            name: "docs".into(),
            ..request.repositories[1].clone()
        });
        let end = run(&hosting, &mut FakePublisher::default(), 0, &request);
        assert_eq!(reports(&end), ["conflicts/api.md"]);
        assert_eq!(conflicts(&end).len(), 1);
        assert_eq!(hosting.requests.take(), 2 + 3 + 3);
    }

    #[test]
    fn a_base_that_cannot_be_read_for_a_while_holds_the_conflict_of_both_repositories() {
        let hosting = FakeHosting {
            fails_at: Some(4),
            ..hosting_two(conflicting(COMMIT), conflicting(WEB_COMMIT))
        };
        let mut publisher = FakePublisher::default();
        let request = request_two(Operation::WaitForChecks);
        cut(&hosting, &mut publisher, &request, "502 at 4");
        let end = run(&hosting, &mut publisher, 0, &request);
        assert_eq!(reports(&end), ["conflicts/api.md", "conflicts/web.md"]);
        assert_eq!(conflicts(&end).len(), 2);
    }

    #[test]
    fn a_pull_request_merged_on_another_commit_leaves_the_checks_of_the_other_to_judge() {
        // somebody pushed to the branch of api and merged it
        let api = PullRequest {
            state: PullState::Merged,
            ..open("4444")
        };
        let poll = |web| vec![[(api.clone(), Checks::Pending), (open(COMMIT), web)]; 2];
        let end = waiting_two(poll(Checks::Green), 60, 0);
        assert_eq!(verdict(&end), &PASSED);
        let merged = [recorded_merged("api"), recorded("web", Some(true))];
        assert_eq!(pull_requests(&end), merged);
        assert_eq!(waiting_two(poll(Checks::Pending), 60, 0), NOT_YET);
    }

    // the review with this number, which counts where it requests changes
    fn review(id: u64, reviewer: &str, requests_changes: bool) -> Review {
        Review {
            id,
            reviewer: reviewer.into(),
            requests_changes,
            trusted: true,
            text: format!("Remark {id}."),
        }
    }

    fn reviewing(hosting: &FakeHosting, repository: &str, reviews: Vec<Review>) {
        let mut of = hosting.reviews.borrow_mut();
        of.insert(repository.into(), reviews);
    }

    // the numbers of the reviews that the end hands back, each with its repository
    fn handed_back(end: &StepEnd) -> Vec<(&str, u64)> {
        let StepEnd::Handed(outcome) = end else {
            panic!("expected a result, found {end:?}");
        };
        let reviews = outcome.reviews.iter();
        reviews
            .map(|found| (found.repository.as_str(), found.review))
            .collect()
    }

    // a work whose checks are green in both repositories, or as `web` says there
    fn checked(web: Checks) -> FakeHosting {
        let polls = [Checks::Green, web.clone(), Checks::Green, web];
        let polls = polls.map(|checks| Ok((open(COMMIT), checks)));
        FakeHosting {
            polls: RefCell::new(polls.into()),
            ..hosting_two(open(COMMIT), open(WEB_COMMIT))
        }
    }

    #[test]
    fn a_request_for_changes_sends_the_work_back_with_the_remarks_of_every_reviewer() {
        let comment = |review, path: &str, line, text: &str| ReviewComment {
            review,
            path: path.into(),
            line,
            text: text.into(),
        };
        let hosting = FakeHosting {
            comments: vec![
                comment(5, "src/main.rs", Some(12), "Name it.\nOr drop it."),
                comment(4, "src/main.rs", Some(1), "Rename it."),
                comment(5, "README.md", None, "Say why."),
            ],
            ..checked(Checks::Green)
        };
        let silent = Review {
            text: String::new(),
            ..review(6, "ola", true)
        };
        let reviews = vec![review(4, "ola", true), review(5, "jan", true), silent];
        reviewing(&hosting, "web", reviews);
        let request = request_two(Operation::WaitForChecks);
        let turn = || run(&hosting, &mut FakePublisher::default(), 0, &request);
        assert_eq!(turn(), NOT_YET);
        assert_eq!(hosting.requests.take(), 6, "a poll that judges nothing");
        let end = turn();
        assert_eq!(
            verdict(&end),
            &Verdict::NotPassed {
                report: "reviews/web.md".into()
            }
        );
        assert_eq!(
            file(&end, "reviews/web.md"),
            "# web: a reviewer requested changes on https://hosting/pull/9

## ola

Remark 4.

- src/main.rs:1: Rename it.

## jan

Remark 5.

- src/main.rs:12: Name it.
  Or drop it.
- README.md: Say why.

## ola
"
        );
        assert_eq!(handed_back(&end), [("web", 4), ("web", 5), ("web", 6)]);
        assert!(conflicts(&end).is_empty());
        assert_eq!(pull_requests(&end).len(), 2);
    }

    #[test]
    fn a_request_for_changes_counts_until_its_reviewer_takes_it_back_or_it_was_handed_back() {
        let stranger = || Review {
            trusted: false,
            ..review(9, "eve", true)
        };
        for (reviews, counts) in [
            (vec![], vec![]),
            (vec![review(4, "jan", false)], vec![]),
            (vec![review(4, "jan", true)], vec![4]),
            (
                vec![review(4, "jan", true), review(5, "jan", false)],
                vec![],
            ),
            (
                vec![review(4, "jan", true), review(5, "jan", true)],
                vec![4, 5],
            ),
            (
                vec![
                    review(4, "jan", true),
                    review(5, "jan", false),
                    review(6, "jan", true),
                ],
                vec![6],
            ),
            (
                vec![review(4, "jan", true), review(5, "ola", false)],
                vec![4],
            ),
            // #3 went back before
            (vec![review(3, "jan", true)], vec![]),
            (
                vec![review(3, "jan", true), review(4, "ola", true)],
                vec![4],
            ),
            (
                vec![review(3, "jan", true), review(6, "jan", true)],
                vec![6],
            ),
            (vec![stranger()], vec![]),
            (vec![stranger(), review(4, "jan", true)], vec![4]),
        ] {
            let hosting = hosting_two(open(COMMIT), open(WEB_COMMIT));
            let read = format!("{reviews:?}");
            reviewing(&hosting, "web", reviews);
            let mut request = request_two(Operation::Merge);
            request.repositories[1].reviews = vec![3];
            let end = run(&hosting, &mut FakePublisher::default(), 0, &request);
            let found: Vec<_> = handed_back(&end)
                .iter()
                .map(|(_, review)| *review)
                .collect();
            assert_eq!(found, counts, "{read}");
            assert_eq!(merged(&hosting).is_empty(), !counts.is_empty(), "{read}");
        }
    }

    #[test]
    fn a_request_for_changes_goes_back_beside_red_checks_and_in_place_of_a_stop() {
        for (web, waited, files) in [
            (red("lint"), 0, vec!["checks/web.md", "reviews/api.md"]),
            (without(), 0, vec!["reviews/api.md"]),
            (Checks::Pending, 60, vec!["reviews/api.md"]),
            (Checks::Unlisted, 300, vec!["reviews/api.md"]),
        ] {
            let hosting = checked(web);
            reviewing(&hosting, "api", vec![review(5, "jan", true)]);
            let mut request = request_two(Operation::WaitForChecks);
            request.waited = Duration::from_secs(waited);
            let end = run(&hosting, &mut FakePublisher::default(), 0, &request);
            assert_eq!(reports(&end), files);
            assert_eq!(handed_back(&end), [("api", 5)]);
        }

        // a conflict goes back alone and at once, and the review once the checks are judged
        for operation in [
            Operation::WaitForChecks,
            Operation::WaitForMerge,
            Operation::Merge,
        ] {
            let hosting = hosting_two(conflicting(COMMIT), conflicting(WEB_COMMIT));
            reviewing(&hosting, "api", vec![review(5, "jan", true)]);
            let request = request_two(operation);
            let end = run(&hosting, &mut FakePublisher::default(), 0, &request);
            assert_eq!(reports(&end), ["conflicts/api.md", "conflicts/web.md"]);
            assert_eq!(handed_back(&end), []);
        }
    }

    #[test]
    fn a_request_for_changes_holds_every_merge_and_after_the_first_one_stops_the_work() {
        let hosting = hosting_two(open(COMMIT), open(WEB_COMMIT));
        reviewing(&hosting, "web", vec![review(5, "jan", true)]);
        let end = merging(&hosting, false);
        assert_eq!(reports(&end), ["reviews/web.md"]);
        assert_eq!(handed_back(&end), [("web", 5)]);
        assert!(merged(&hosting).is_empty());

        hosting.listed.borrow_mut().get_mut("api").unwrap().state = PullState::Merged;
        let cause = "a reviewer requested changes on the pull request https://hosting/pull/9 (repository web)";
        assert_eq!(stop(&merging(&hosting, false)), &incomplete(cause));
        assert!(merged(&hosting).is_empty());

        // the retry merges the rest once the reviewer approves
        reviewing(&hosting, "web", vec![review(6, "jan", false)]);
        assert_eq!(verdict(&merging(&hosting, false)), &PASSED);
        assert_eq!(merged(&hosting), ["web"]);
    }

    #[test]
    fn wait_for_merge_reads_the_reviews_at_every_poll() {
        let hosting = FakeHosting {
            // the first read of the comments
            fails_at: Some(5),
            ..hosting_two(open(COMMIT), open(WEB_COMMIT))
        };
        let request = request_two(Operation::WaitForMerge);
        let turn = || run(&hosting, &mut FakePublisher::default(), 0, &request);
        for _ in 0..2 {
            assert_eq!((turn(), hosting.requests.take()), (NOT_YET, 4));
        }
        // nothing else of the pull request tells that a review came
        reviewing(&hosting, "web", vec![review(5, "jan", true)]);
        assert_eq!(turn(), NOT_YET);
        let end = turn();
        assert_eq!(reports(&end), ["reviews/web.md"]);
        assert_eq!(handed_back(&end), [("web", 5)]);
    }

    #[test]
    fn red_checks_whose_log_keeps_failing_go_back_without_it_once_the_time_limit_has_run_out() {
        let hosting = |hosting| FakeHosting {
            polls: RefCell::new([Ok((open(COMMIT), red("(no log)")))].into()),
            log_fails: true,
            ..hosting
        };
        let mut publisher = FakePublisher::default();
        // the first poll past the limit may come late and be the first that judges the checks, so the log of each
        // repository is asked for twice from then on
        for first in [60, 900] {
            let hosting = hosting(hosting_two(open(COMMIT), open(WEB_COMMIT)));
            let mut request = request_two(Operation::WaitForChecks);
            for waited in [0, 50, first, first + 10] {
                request.waited = Duration::from_secs(waited);
                cut(&hosting, &mut publisher, &request, "no log");
            }
            request.waited += Duration::from_secs(10);
            let end = run(&hosting, &mut publisher, 0, &request);
            for report in ["checks/api.md", "checks/web.md"] {
                assert!(file(&end, report).ends_with(" are red\n\n(no log)\n"));
            }
            assert!(conflicts(&end).is_empty(), "red checks use a round");
        }

        // the spent budget asks for no log
        let hosting = FakeHosting {
            spent_at: Some(7),
            ..hosting(hosting_two(open(COMMIT), open(WEB_COMMIT)))
        };
        let mut request = request_two(Operation::WaitForChecks);
        request.waited = Duration::from_secs(60);
        cut(&hosting, &mut publisher, &request, SPENT);
        for repository in ["api", "web"] {
            let end = run(&hosting, &mut publisher, RESET + 1, &request);
            assert_eq!(end, NOT_YET, "the first read of {repository}");
        }
    }

    #[test]
    fn a_conflict_does_not_pass_with_a_report_of_its_own_and_the_commit_of_the_base() {
        let end = waiting(vec![Ok((conflicting(COMMIT), Checks::Pending))]);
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
    fn a_conflict_with_a_base_that_is_gone_stops_the_work_and_names_the_base() {
        let hosting = FakeHosting {
            existing: RefCell::new(Some(conflicting(COMMIT))),
            base_gone: true,
            ..FakeHosting::default()
        };
        let request = request(Operation::WaitForChecks, None);
        let end = run(&hosting, &mut FakePublisher::default(), 0, &request);
        let told = "the hosting has no branch main (repository api)";
        assert_eq!(refusal(&end), told);
    }

    #[test]
    fn a_conflict_the_hosting_has_not_worked_out_yet_is_waited_for() {
        let asked = || Ok((unknown(), Checks::Green));
        let poll = |checks| Ok((open(COMMIT), checks));
        let green = || poll(Checks::Green);
        // green checks do not pass before it is known
        let end = waiting(vec![asked(), asked(), green(), green()]);
        assert_eq!(verdict(&end), &PASSED);

        let end = waiting(vec![asked(), Ok((conflicting(COMMIT), Checks::Green))]);
        assert_eq!(
            verdict(&end),
            &Verdict::NotPassed {
                report: "conflicts/api.md".into()
            }
        );

        // the time limit has run out at the poll that only asks, the first one or a later one
        let failed = || Err(HostingError::Transient("502".into()));
        for before in [
            vec![],
            vec![asked(), poll(Checks::Pending)],
            vec![asked(), failed()],
        ] {
            let waited = 60 - 10 * before.len() as u64;
            let polls = [before.clone(), vec![asked(), green(), green()]].concat();
            let end = waiting_after(polls, 60, waited);
            assert_eq!(verdict(&end), &PASSED);

            // a conflict that stays unknown
            let end = waiting_after([before, vec![asked(), asked()]].concat(), 60, waited);
            assert_eq!(stop(&end), &past_the_limit());
        }
        let end = waiting_after(vec![asked(), asked()], 60, 50);
        assert_eq!(stop(&end), &past_the_limit(), "asked for before the limit");
        let spent = Err(HostingError::Spent { resets_at: 55 });
        let end = waiting_after(vec![asked(), spent, asked()], 60, 40);
        assert_eq!(stop(&end), &past_the_limit(), "and the budget spent since");

        // asked for of api by the last poll before the limit, which then failed at web
        let hosting = FakeHosting {
            fails_at: Some(2),
            polls: RefCell::new([green()].into()),
            ..hosting_two(unknown(), open(WEB_COMMIT))
        };
        let mut publisher = FakePublisher::default();
        let mut request = request_two(Operation::WaitForChecks);
        request.waited = Duration::from_secs(50);
        cut(&hosting, &mut publisher, &request, "502 at 2");
        request.waited = Duration::from_secs(60);
        let end = run(&hosting, &mut publisher, 0, &request);
        assert_eq!(stop(&end), &past_the_limit());

        // the base moves after each poll that finds the checks green, or during an outage
        for between in [green(), failed()] {
            let end = waiting_after(vec![asked(), between, asked()], 60, 60);
            assert_eq!(stop(&end), &past_the_limit(), "asked for twice past it");
        }
    }

    #[test]
    fn a_conflict_first_asked_for_past_the_time_limit_ends_no_wait_beside_one_asked_for_before() {
        let asked = || (unknown(), Checks::Green);
        let green = || (open(COMMIT), Checks::Green);
        let both = || [green(), green()];
        for before_the_limit in [[asked(), green()], [green(), asked()]] {
            let polls = vec![before_the_limit, [asked(), asked()], both(), both()];
            assert_eq!(verdict(&waiting_two(polls, 60, 50)), &PASSED);
        }
    }

    fn past_the_limit() -> StopReason {
        StopReason::ChecksWithoutResult {
            cause: "the checks of api did not end within the limit of 60 s".into(),
        }
    }

    #[test]
    fn a_pull_request_closed_by_hand_stops_the_work() {
        let end = waiting(vec![Ok((with(PullState::Closed), Checks::Pending))]);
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
        reopening(&mut request, true);
        let end = resumed(&hosting, &mut FakePublisher::default(), &request);
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(*hosting.reopened.borrow(), [7]);
    }

    #[test]
    fn a_pull_request_closed_again_after_the_retry_opened_it_stops_the_work_again() {
        let closed = StopReason::PullRequestClosed {
            repository: "api".into(),
        };
        let cuts = [("502 at 3", Some(3), None), (SPENT, None, Some(3))];
        let cases = Operation::ALL.map(|operation| cuts.map(|cut| (operation, cut)));
        for (operation, (cause, fails_at, spent_at)) in cases.into_iter().flatten() {
            // the third request, the first after #7 is open again, fails for a while or meets the spent budget and
            // splits the step
            let hosting = FakeHosting {
                fails_at,
                spent_at,
                polls: RefCell::new([Ok((open(COMMIT), Checks::Pending))].into()),
                ..hosting_two(with(PullState::Closed), open(WEB_COMMIT))
            };
            let mut request = request_two(operation);
            reopening(&mut request, true);
            let turn = || run(&hosting, &mut FakePublisher::default(), RESET + 1, &request);
            cut(&hosting, &mut FakePublisher::default(), &request, cause);
            assert_eq!(*hosting.reopened.borrow(), [7]);

            hosting.listed.borrow_mut().get_mut("api").unwrap().state = PullState::Closed;
            // twice: the store may refuse the record of the stop
            assert_eq!([turn(), turn()].each_ref().map(stop), [&closed, &closed]);
            assert_eq!(*hosting.reopened.borrow(), [7], "{operation:?}");
            assert!(merged(&hosting).is_empty());

            // the next retry starts a visit that remembers nothing
            hosting.remembered.take();
            turn();
            assert_eq!(*hosting.reopened.borrow(), [7, 7], "{operation:?}");
        }
    }

    #[test]
    fn a_failure_of_the_turn_that_finds_a_pull_request_closed_again_opens_it_no_more() {
        // no step recorded #7: the first turn compares with the base, finds it by its name, opens it again and reads its
        // reviews in five requests, and the second reads it by its number and then looks for another one
        for fails_at in 6..=8 {
            let hosting = FakeHosting {
                fails_at: Some(fails_at),
                existing: RefCell::new(Some(with(PullState::Closed))),
                ..FakeHosting::default()
            };
            let mut request = request(Operation::WaitForMerge, None);
            reopening(&mut request, true);
            let turn = || run(&hosting, &mut FakePublisher::default(), 0, &request);
            assert_eq!(turn(), NOT_YET);
            assert_eq!(*hosting.requests.borrow(), 5);

            *hosting.existing.borrow_mut() = Some(with(PullState::Closed));
            let cause = format!("502 at {fails_at}");
            cut(&hosting, &mut FakePublisher::default(), &request, &cause);
            let repository = "api".to_string();
            assert_eq!(stop(&turn()), &StopReason::PullRequestClosed { repository });
            assert_eq!(*hosting.reopened.borrow(), [7]);
        }
    }

    #[test]
    fn the_answer_opens_only_a_pull_request_that_no_operation_has_found_open_since() {
        for operation in Operation::ALL {
            let hosting = FakeHosting {
                polls: RefCell::new([Ok((open(COMMIT), Checks::Pending))].into()),
                ..hosting_two(with(PullState::Closed), with(PullState::Closed))
            };
            let mut request = request_two(operation);
            // an earlier visit found that of web open
            request.repositories[0].reopen = true;
            let end = run(&hosting, &mut FakePublisher::default(), 0, &request);
            let repository = "web".to_string();
            assert_eq!(stop(&end), &StopReason::PullRequestClosed { repository });
            assert_eq!(*hosting.reopened.borrow(), [7], "{operation:?}");
        }
    }

    #[test]
    fn a_refusal_names_the_repositories_whose_pull_request_the_visit_has_found_open() {
        // the first request reads #7 of api, which is open, the third opens #9 of web again, and the fourth is the
        // first one of the next turn
        for (refused_at, names) in [(1, &[][..]), (3, &["api"]), (4, &["api", "web"])] {
            let hosting = FakeHosting {
                refused_at: Some(refused_at),
                ..hosting_two(open(COMMIT), with(PullState::Closed))
            };
            let mut request = request_two(Operation::WaitForMerge);
            reopening(&mut request, true);
            let end = resumed(&hosting, &mut FakePublisher::default(), &request);
            let StopReason::HostingRefused { open, .. } = stop(&end) else {
                panic!("expected a refusal, found {end:?}");
            };
            assert_eq!(open, names, "at the request {refused_at}");
        }
    }

    #[test]
    fn a_push_that_fails_beside_an_open_pull_request_leaves_the_retry_none_to_open_again() {
        let hosting = FakeHosting {
            existing: RefCell::new(Some(open(COMMIT))),
            ..FakeHosting::default()
        };
        let failed = Err(HostingError::Transient("network".into()));
        let mut publisher = FakePublisher {
            answers: [failed].into(),
            ..FakePublisher::default()
        };
        let mut request = request(Operation::OpenPullRequest, Some("Title\n"));
        reopening(&mut request, true);
        cut(&hosting, &mut publisher, &request, "network");

        *hosting.existing.borrow_mut() = Some(with(PullState::Closed));
        let end = run(&hosting, &mut publisher, 0, &request);
        let repository = "api".to_string();
        assert_eq!(stop(&end), &StopReason::PullRequestClosed { repository });
        assert!(hosting.reopened.borrow().is_empty());
    }

    #[test]
    fn a_poll_costs_three_requests_once_the_number_of_the_pull_request_is_remembered() {
        let mut request = request(Operation::WaitForChecks, None);
        let requests_of_polls = |hosting: &FakeHosting, request: &StepRequest| {
            [(); 2].map(|()| {
                hosting.requests.take();
                let mut publisher = FakePublisher::default();
                let end = run(hosting, &mut publisher, 0, request);
                assert_eq!(end, NOT_YET);
                hosting.requests.take()
            })
        };
        let pending = || RefCell::new([Ok((open(COMMIT), Checks::Pending))].into());
        for (recorded, requests) in [(Some(7), [3, 3]), (None, [5, 3])] {
            let hosting = FakeHosting {
                existing: RefCell::new(Some(open(COMMIT))),
                polls: pending(),
                ..FakeHosting::default()
            };
            request.repositories[0].pull_request = recorded;
            assert_eq!(requests_of_polls(&hosting, &request), requests);
        }

        // #7 was merged before the work committed again, and the step that opened #8 did not record it
        let merged = PullRequest {
            state: PullState::Merged,
            ..open(BASE)
        };
        let numbered = |number| PullRequest {
            number,
            ..open(COMMIT)
        };
        let mut hosting = FakeHosting {
            earlier: vec![merged, numbered(8)],
            polls: pending(),
            ..FakeHosting::default()
        };
        request.repositories[0].pull_request = Some(7);
        assert_eq!(requests_of_polls(&hosting, &request), [5, 3]);

        // the owner closed #8, or merged #9 on a commit of their own, and the one opened in its place is found
        for (state, head) in [(PullState::Closed, COMMIT), (PullState::Merged, BASE)] {
            let last = hosting.earlier.last_mut().unwrap();
            (last.state, last.head) = (state, head.into());
            let next = numbered(last.number + 1);
            hosting.earlier.push(next);
            assert_eq!(requests_of_polls(&hosting, &request), [6, 3]);
        }

        // the owner merges #7 of api by hand and leaves #9 of web open
        let hosting = hosting_two(open(COMMIT), open(WEB_COMMIT));
        let request = request_two(Operation::WaitForMerge);
        assert_eq!(requests_of_polls(&hosting, &request), [4, 4]);
        hosting.listed.borrow_mut().get_mut("api").unwrap().state = PullState::Merged;
        assert_eq!(requests_of_polls(&hosting, &request), [3, 2]);

        // or on top of a commit that somebody added: the first poll asks for #7 twice and by the name, and looks for the
        // commit of the work
        let on_top = PullRequest {
            state: PullState::Merged,
            ..open(THEIRS)
        };
        let hosting = FakeHosting {
            on_base: vec!["api"],
            ..hosting_two(on_top, open(WEB_COMMIT))
        };
        assert_eq!(requests_of_polls(&hosting, &request), [6, 2]);
    }

    #[test]
    fn each_operation_costs_these_requests_for_one_repository_and_for_two() {
        // the turns of each operation, with the requests of one repository and of two
        let first = |operation| {
            let mut request = request_two(operation);
            for repository in &mut request.repositories {
                repository.pull_request = None;
            }
            request
        };
        for (request, turns) in [
            // whether the base holds the commit, the search and the opening; with two, the links of each
            (first(Operation::OpenPullRequest), vec![(3, 8)]),
            // the read of the pull request and its checks, and at the poll that judges them its reviews
            (request_two(Operation::WaitForChecks), vec![(3, 6), (4, 8)]),
            (request_two(Operation::WaitForMerge), vec![(2, 4)]),
            // the read, the reviews and the merge
            (request_two(Operation::Merge), vec![(3, 6)]),
        ] {
            for repositories in [1, 2] {
                let hosting = match request.repositories[0].pull_request {
                    None => FakeHosting::default(),
                    Some(_) => checked(Checks::Green),
                };
                let mut request = request.clone();
                request.repositories.truncate(repositories);
                for (one, two) in &turns {
                    run(&hosting, &mut FakePublisher::default(), 0, &request);
                    let requests = [one, two][repositories - 1];
                    assert_eq!(hosting.requests.take(), *requests, "{:?}", request.kind);
                }
            }
        }

        // the end of a work reads each pull request and deletes the branch of a merged one
        let web = PullRequest {
            state: PullState::Merged,
            ..open(WEB_COMMIT)
        };
        let hosting = hosting_two(with(PullState::Merged), web);
        let mut request = request_two(Operation::Merge);
        for requests in [4, 2] {
            assert!(clean_up(&hosting, &request, false).is_empty());
            assert_eq!(hosting.requests.take(), requests);
            request.repositories.truncate(1);
        }
    }

    #[test]
    fn a_wait_with_no_pull_request_stops_the_work() {
        let hosting = FakeHosting::default();
        let end = run(
            &hosting,
            &mut FakePublisher::default(),
            0,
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
        let end = waiting(vec![Ok((with(PullState::Merged), Checks::Pending))]);
        assert_eq!(verdict(&end), &PASSED);
    }

    // one poll of Wait for merge with the pull request the hosting lists
    fn waiting_for_merge(existing: Option<PullRequest>, reopen: bool) -> (StepEnd, FakeHosting) {
        let hosting = FakeHosting {
            existing: RefCell::new(existing),
            ..FakeHosting::default()
        };
        let mut request = request(Operation::WaitForMerge, None);
        request.repositories[0].pushed = true;
        reopening(&mut request, reopen);
        let end = run(&hosting, &mut FakePublisher::default(), 0, &request);
        (end, hosting)
    }

    #[test]
    fn an_open_pull_request_lets_the_walker_go_until_the_next_poll() {
        // also while the hosting works out whether it conflicts
        for pull in [open(COMMIT), unknown()] {
            let (end, _) = waiting_for_merge(Some(pull), false);
            assert_eq!(end, NOT_YET);
        }
    }

    #[test]
    fn a_conflict_ends_wait_for_merge_as_it_ends_wait_for_checks() {
        let conflict = waiting(vec![Ok((conflicting(COMMIT), Checks::Pending))]);
        assert_eq!(conflicts(&conflict).len(), 1);
        let (end, _) = waiting_for_merge(Some(conflicting(COMMIT)), false);
        assert_eq!(end, conflict);

        let turn = |hosting: &FakeHosting, request: &StepRequest| {
            run(hosting, &mut FakePublisher::default(), 0, request)
        };
        // also beside a pull request that is merged already, or that the owner can still merge
        for api in [with(PullState::Merged), open(COMMIT)] {
            let hosting = hosting_two(api, conflicting(WEB_COMMIT));
            let end = turn(&hosting, &request_two(Operation::WaitForMerge));
            let names = conflicts(&end).iter().map(|found| &found.repository);
            assert_eq!(names.collect::<Vec<_>>(), ["web"]);
        }
    }

    // A fix on the recorded commit could never be pushed, so no session starts one.
    #[test]
    fn wait_for_merge_sends_nothing_back_from_a_branch_that_holds_a_commit_of_somebody_else() {
        let moved = "the branch factory/main/w1 moved under the factory: the pull request holds 4444, the factory verified ";
        let request = request_two(Operation::WaitForMerge);
        let turn = |hosting: &FakeHosting| run(hosting, &mut FakePublisher::default(), 0, &request);

        let hosting = hosting_two(open(COMMIT), conflicting("4444"));
        assert_eq!(turn(&hosting), NOT_YET, "the hosting may lag behind a push");
        let refused = format!("{moved}{WEB_COMMIT} (repository web)");
        assert_eq!(refusal(&turn(&hosting)), refused);

        // with neither a conflict nor a request for changes the owner can still merge it
        let hosting = hosting_two(open(COMMIT), open("4444"));
        for _ in 0..3 {
            assert_eq!(turn(&hosting), NOT_YET);
        }
        reviewing(&hosting, "web", vec![review(5, "jan", true)]);
        assert_eq!(refusal(&turn(&hosting)), refused);

        // nor from the other repository, since the commits of both are pushed after the fix
        let conflict = hosting_two(open("4444"), conflicting(WEB_COMMIT));
        let reviewed = hosting_two(open("4444"), open(WEB_COMMIT));
        reviewing(&reviewed, "web", vec![review(5, "jan", true)]);
        for hosting in [conflict, reviewed] {
            assert_eq!(turn(&hosting), NOT_YET);
            let refused = format!("{moved}{COMMIT} (repository api)");
            assert_eq!(refusal(&turn(&hosting)), refused);
        }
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
        let end = run(&hosting, &mut FakePublisher::default(), 0, &request);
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
    fn merging(hosting: &FakeHosting, reopen: bool) -> StepEnd {
        let mut request = request_two(Operation::Merge);
        reopening(&mut request, reopen);
        run(hosting, &mut FakePublisher::default(), 0, &request)
    }

    // a work that writes to api and to web, whose pull requests #7 and #9 are recorded
    fn request_two(operation: Operation) -> StepRequest {
        let mut request = request(operation, Some("Title\n"));
        request.folder.push(FileEntry {
            path: "steps/pull-request/web.md".into(),
            content: b"Title\n".to_vec(),
        });
        request.repositories[1].writable = true;
        request.repositories[1].commit = Some(WEB_COMMIT.into());
        request.repositories[0].pull_request = Some(7);
        request.repositories[1].pull_request = Some(9);
        request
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

    // the hosting works out a conflict only after it is asked
    fn unknown() -> PullRequest {
        PullRequest {
            conflicts: None,
            ..open(COMMIT)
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
        let mut request = request_two(Operation::Merge);
        // the order of the project, which is not that of the alphabet
        request.repositories.reverse();
        let end = run(&hosting, &mut FakePublisher::default(), 0, &request);
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(
            *hosting.merges.borrow(),
            [
                ("web".into(), WEB_COMMIT.into()),
                ("api".into(), COMMIT.into())
            ]
        );
        assert_eq!(
            pull_requests(&end),
            [recorded_merged("web"), recorded_merged("api")]
        );
    }

    #[test]
    fn merge_passes_a_pull_request_merged_by_hand_and_a_work_with_nothing_published() {
        let hosting = hosting_two(with(PullState::Merged), open(WEB_COMMIT));
        let end = merging(&hosting, false);
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(merged(&hosting), ["web"]);

        let hosting = FakeHosting::default();
        let mut request = request(Operation::Merge, None);
        request.repositories[0].commit = None;
        let end = run(&hosting, &mut FakePublisher::default(), 0, &request);
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(*hosting.requests.borrow(), 0);
    }

    #[test]
    fn a_conflict_before_the_first_merge_sends_the_work_back_and_merges_nothing() {
        let hosting = hosting_two(open(COMMIT), conflicting(WEB_COMMIT));
        let end = merging(&hosting, false);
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
        let end = merging(&hosting, false);
        assert_eq!(
            stop(&end),
            &incomplete(
                "the pull request https://hosting/pull/9 conflicts with its base branch main (repository web)"
            )
        );
    }

    #[test]
    fn merge_lets_the_walker_go_until_the_hosting_knows_of_every_conflict() {
        let hosting = hosting_two(unknown(), conflicting(WEB_COMMIT));
        assert_eq!(merging(&hosting, false), NOT_YET);
        assert!(merged(&hosting).is_empty());
    }

    #[test]
    fn a_branch_moved_under_the_factory_is_a_refusal_and_merges_nothing() {
        let hosting = hosting_two(open(COMMIT), open("4444"));
        assert_eq!(merging(&hosting, false), NOT_YET);
        let end = merging(&hosting, false);
        assert!(refusal(&end).contains("moved under the factory"), "{end:?}");
        assert!(merged(&hosting).is_empty());
    }

    #[test]
    fn a_closed_pull_request_stops_merge_and_a_retry_opens_it_again() {
        let closed = || hosting_two(open(COMMIT), with(PullState::Closed));
        let hosting = closed();
        let end = merging(&hosting, false);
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
        let end = merging(&hosting, false);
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
            refused_at: Some(6),
            ..hosting_two(open(COMMIT), open(WEB_COMMIT))
        };
        hosting.merge_answers.borrow_mut().push_back(refused());
        let end = merging(&hosting, false);
        assert_eq!(refusal(&end), "405 protected (repository api)");
        assert!(merged(&hosting).is_empty(), "web is not tried");

        let hosting = hosting_two(open(COMMIT), open(WEB_COMMIT));
        hosting
            .merge_answers
            .borrow_mut()
            .extend([Ok(()), refused()]);
        let end = merging(&hosting, false);
        assert_eq!(stop(&end), &incomplete("405 protected (repository web)"));
        assert_eq!(
            pull_requests(&end),
            [recorded_merged("api"), recorded("web", None)]
        );

        let end = merging(&hosting, false);
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(
            merged(&hosting),
            ["api", "web"],
            "a retry merges only what is not merged yet"
        );
    }

    #[test]
    fn a_refusal_in_a_later_turn_of_a_merge_is_an_incomplete_one_after_the_merge_of_an_earlier_turn()
     {
        let failure = || Err(HostingError::Transient("502".into()));
        let web = |state| PullRequest {
            state,
            ..open(WEB_COMMIT)
        };
        // that turn merged #7, so the next one reads #9 alone, or it found #9 merged by hand and the next one reads #7
        for (state, answers, before, unread) in [
            (PullState::Open, vec![Ok(()), failure()], "api", "web"),
            (PullState::Merged, vec![failure()], "web", "api"),
        ] {
            let mut hosting = hosting_two(open(COMMIT), web(state));
            hosting.merge_answers.borrow_mut().extend(answers);
            let mut publisher = FakePublisher::default();
            let request = request_two(Operation::Merge);
            cut(&hosting, &mut publisher, &request, "502");
            let next = *hosting.requests.borrow() + 1;
            hosting.refused_at = Some(next);
            let end = run(&hosting, &mut publisher, 0, &request);
            let incomplete = StopReason::MergeIncomplete {
                repository: before.into(),
                cause: format!("404 at {next} (repository {unread})"),
            };
            assert_eq!(stop(&end), &incomplete);
        }
    }

    #[test]
    fn a_merge_refused_as_its_pull_request_changed_meanwhile_is_judged_again_by_the_next_turn() {
        // the turn after the refusal, which found #9 as it is `now`; the work has none in api, or merged #7 before
        let next = |merged: bool, now: PullRequest| {
            let refusal = "405 Pull Request is not mergeable";
            let polls = [open(WEB_COMMIT), now].map(|pull| Ok((of_web(pull), Checks::Green)));
            let hosting = FakeHosting {
                existing: RefCell::new(polls[1].clone().ok().map(|(pull, _)| pull)),
                listed: RefCell::new([("api".into(), with(PullState::Merged))].into()),
                polls: RefCell::new(polls.into()),
                merge_answers: RefCell::new([Err(HostingError::Refused(refusal.into()))].into()),
                ..FakeHosting::default()
            };
            let mut request = request_two(Operation::Merge);
            if !merged {
                request.repositories[0].commit = None;
            }
            let mut publisher = FakePublisher::default();
            cut(&hosting, &mut publisher, &request, refusal);
            run(&hosting, &mut publisher, 0, &request)
        };

        // another work was merged into the base, and the hosting may still work out what that means for this one
        let end = next(false, conflicting(WEB_COMMIT));
        assert_eq!(conflicts(&end)[0].repository, "web");
        let unknown = PullRequest {
            conflicts: None,
            ..open(WEB_COMMIT)
        };
        assert_eq!(next(false, unknown), NOT_YET);

        // the owner closed it, or pushed to its branch
        let repository = "web".to_string();
        let closed = StopReason::PullRequestClosed { repository };
        assert_eq!(stop(&next(false, with(PullState::Closed))), &closed);
        let end = next(false, open("4444"));
        assert!(refusal(&end).contains("moved under the factory"), "{end:?}");
        // or put another commit in the place of that of the work and merged it
        let other = PullRequest {
            state: PullState::Merged,
            ..open("4444")
        };
        let end = next(false, other);
        assert!(refusal(&end).contains("was merged without"), "{end:?}");

        // after the first merge of the work nothing sends it back
        let cause = "the pull request https://hosting/pull/9 conflicts with its base branch main (repository web)";
        let end = next(true, conflicting(WEB_COMMIT));
        assert_eq!(stop(&end), &incomplete(cause));
    }

    #[test]
    fn a_merge_whose_answer_was_lost_counts_as_merged() {
        let hosting = FakeHosting {
            answer_lost: true,
            ..hosting_two(
                open(COMMIT),
                PullRequest {
                    state: PullState::Merged,
                    ..open(WEB_COMMIT)
                },
            )
        };
        hosting
            .merge_answers
            .borrow_mut()
            .push_back(Err(HostingError::Refused("405 not mergeable".into())));
        let end = merging(&hosting, false);
        assert_eq!(verdict(&end), &PASSED);
    }

    // a work that writes to api and to web, where an earlier step found #9 of web merged
    fn closed_web(operation: Operation) -> StepRequest {
        let mut request = request_two(operation);
        request.repositories[1].closed = Some(Closed {
            url: "https://hosting/pull/9".into(),
            head: None,
            remerges: false,
        });
        request
    }

    #[test]
    fn a_closed_repository_costs_no_request_needs_no_description_and_keeps_its_line_and_its_links()
    {
        let lines = |request: &StepRequest, hosting: &FakeHosting| {
            let mut publisher = FakePublisher::default();
            let end = resumed(hosting, &mut publisher, request);
            assert_eq!(verdict(&end), &PASSED, "{:?}", request.kind);
            assert!(
                !publisher
                    .pushed
                    .contains(&(BRANCH.into(), WEB_COMMIT.into()))
            );
            assert_eq!(hosting.compared.take(), []);
            assert!(!merged(hosting).contains(&"web".into()));
            end
        };
        for (operation, state, requests) in [
            // reads #7, and again after the push
            (Operation::OpenPullRequest, PullState::Open, 2),
            // two polls of three requests, and the reviews
            (Operation::WaitForChecks, PullState::Open, 7),
            (Operation::WaitForMerge, PullState::Merged, 1),
            // with the reviews and the merge
            (Operation::Merge, PullState::Open, 3),
        ] {
            let api = PullRequest {
                body: LINK_TO_WEB.into(),
                ..with(state)
            };
            // that of web would be another number
            let hosting = FakeHosting {
                listed: RefCell::new([("api".into(), api)].into()),
                polls: RefCell::new([Ok((with(state), Checks::Green))].into()),
                ..FakeHosting::default()
            };
            let mut request = closed_web(operation);
            request.folder.pop();
            let end = lines(&request, &hosting);
            assert_eq!(*hosting.requests.borrow(), requests, "{operation:?}");
            if operation == Operation::OpenPullRequest {
                assert_eq!(
                    file(&end, PULL_REQUESTS_FILE),
                    "api: https://hosting/pull/7 #7 factory/main/w1 -> main\nweb: https://hosting/pull/9 #9 factory/main/w1 -> main\n"
                );
                // the links stand as they were
                assert_eq!(hosting.described.take(), []);
            }

            // with every repository closed the step passes, whatever the budget
            for repository in &mut request.repositories {
                let url = format!("https://hosting/pull/{}", repository.pull_request.unwrap());
                repository.closed = Some(Closed {
                    url,
                    head: None,
                    remerges: false,
                });
            }
            request.folder.clear();
            let hosting = FakeHosting::default();
            hosting.budget.spend(RESET + 100);
            let end = lines(&request, &hosting);
            assert_eq!(*hosting.requests.borrow(), 0);
            assert_eq!(
                pull_requests(&end),
                [recorded_merged("api"), recorded_merged("web")]
            );
            if operation == Operation::OpenPullRequest {
                assert_eq!(file(&end, PULL_REQUESTS_FILE).lines().count(), 2);
            }
        }
    }

    #[test]
    fn a_pull_request_that_joins_later_is_linked_to_that_of_a_closed_repository() {
        let mut request = closed_web(Operation::OpenPullRequest);
        request.repositories[0].pull_request = None;
        let hosting = FakeHosting::default();
        let end = run(&hosting, &mut FakePublisher::default(), 0, &request);
        assert_eq!(verdict(&end), &PASSED);
        let described = [("api".to_string(), LINK_TO_WEB.to_string())];
        assert_eq!(hosting.described.take(), described);
    }

    #[test]
    fn a_failure_of_merge_beside_a_closed_repository_is_an_incomplete_one_only_at_the_retry_of_one()
    {
        let turn = |remerges: bool, api: PullRequest, reviews: Vec<Review>| {
            let hosting = hosting_two(api, open(WEB_COMMIT));
            hosting.reviews.borrow_mut().insert("api".into(), reviews);
            let mut request = closed_web(Operation::Merge);
            request.repositories[1].closed.as_mut().unwrap().remerges = remerges;
            let end = run(&hosting, &mut FakePublisher::default(), 0, &request);
            assert!(merged(&hosting).is_empty());
            end
        };
        let web = |cause: &str| StopReason::MergeIncomplete {
            repository: "web".into(),
            cause: cause.into(),
        };
        let conflict = || conflicting(COMMIT);
        let end = turn(false, conflict(), Vec::new());
        assert_eq!(reports(&end), ["conflicts/api.md"]);
        assert_eq!(conflicts(&end)[0].repository, "api");
        let cause = "the pull request https://hosting/pull/7 conflicts with its base branch main (repository api)";
        assert_eq!(stop(&turn(true, conflict(), Vec::new())), &web(cause));

        // the way back stays open where an earlier turn of the visit remembers the closed one as merged
        let hosting = hosting_two(unknown(), open(WEB_COMMIT));
        let request = closed_web(Operation::Merge);
        let turn_again = || run(&hosting, &mut FakePublisher::default(), 0, &request);
        assert_eq!(turn_again(), NOT_YET);
        hosting.listed.borrow_mut().insert("api".into(), conflict());
        assert_eq!(reports(&turn_again()), ["conflicts/api.md"]);

        let asked = || vec![review(3, "ola", true)];
        let end = turn(false, open(COMMIT), asked());
        assert_eq!(reports(&end), ["reviews/api.md"]);
        let end = turn(true, open(COMMIT), asked());
        assert!(matches!(stop(&end), StopReason::MergeIncomplete { .. }));

        let end = turn(false, with(PullState::Closed), Vec::new());
        let repository = "api".to_string();
        assert_eq!(stop(&end), &StopReason::PullRequestClosed { repository });

        // one that this step merges, or is the first to find merged, still counts
        let hosting = hosting_two(open(COMMIT), open(WEB_COMMIT));
        let answers = [Ok(()), Err(HostingError::Refused("405 protected".into()))];
        hosting.merge_answers.borrow_mut().extend(answers);
        let mut request = closed_web(Operation::Merge);
        let docs = PullRequest {
            number: 11,
            ..open(COMMIT)
        };
        hosting.listed.borrow_mut().insert("docs".into(), docs);
        request.repositories.push(StepRepository {
            name: "docs".into(),
            pull_request: Some(11),
            ..request.repositories[0].clone()
        });
        let end = run(&hosting, &mut FakePublisher::default(), 0, &request);
        assert_eq!(stop(&end), &incomplete("405 protected (repository docs)"));
    }

    #[test]
    fn a_commit_that_came_after_the_merge_stops_a_work_that_writes_to_several() {
        const LATE: &str = "the pull request https://hosting/pull/9 was merged without the commit 3333333333333333333333333333333333333333. A merged repository is closed for the work, so this change needs a new work, and `retry` goes on without it (repository web)";
        let web = |head: &str| PullRequest {
            state: PullState::Merged,
            ..open(head)
        };
        for operation in Operation::ALL {
            let turn = |hosting: &FakeHosting, request: &StepRequest| {
                let mut publisher = FakePublisher::default();
                let end = run(hosting, &mut publisher, 0, request);
                assert!(
                    !publisher
                        .pushed
                        .contains(&(BRANCH.into(), WEB_COMMIT.into()))
                );
                assert!(hosting.opened.borrow().is_empty());
                end
            };
            let hosting = |on_base: &[&'static str]| FakeHosting {
                polls: RefCell::new([Ok((open(COMMIT), Checks::Green))].into()),
                on_base: on_base.to_vec(),
                ..hosting_two(open(COMMIT), web(EARLIER))
            };
            let late = hosting(&[]);
            let end = turn(&late, &request_two(operation));
            assert_eq!(refusal(&end), LATE, "{operation:?}");
            assert_eq!(
                pull_requests(&end),
                [recorded("api", None), recorded_merged("web")]
            );
            assert!(merged(&late).is_empty());
            let looked_in = [EARLIER, "main"].map(|place| (place.into(), WEB_COMMIT.into()));
            assert_eq!(late.compared.take(), looked_in);

            // somebody pushed on top of the commit of the work and merged both, or a session took in the base after the
            // merge and committed nothing
            for holds in ["web", "main"] {
                let within = hosting(&[holds]);
                let end = turn(&within, &request_two(operation));
                let end = match end {
                    StepEnd::NotYet { .. } => turn(&within, &request_two(operation)),
                    end => end,
                };
                if operation != Operation::WaitForMerge {
                    assert_eq!(verdict(&end), &PASSED, "{operation:?}");
                    assert_eq!(pull_requests(&end)[1], recorded_merged("web"));
                }
            }

            let api_first = match operation {
                Operation::OpenPullRequest => 2,
                Operation::WaitForChecks => 3,
                _ => 1,
            };
            // the read of #9 by its number finds the merge, the two requests by the name find no later one, and then
            // the commit is looked for in the merged head and in the base
            for compared in [1, 2] {
                let at = api_first + 3 + compared;
                let asked = &looked_in[..compared as usize];

                // whether one holds the commit cannot be read for a while
                let failing = FakeHosting {
                    fails_at: Some(at),
                    ..hosting(&[])
                };
                let mut publisher = FakePublisher::default();
                let cause = format!("502 at {at}");
                cut(&failing, &mut publisher, &request_two(operation), &cause);
                assert_eq!(failing.compared.take(), asked);

                // nor at all, so the stop records no merge, which would close the repository with the commit forgotten
                let unread = FakeHosting {
                    refused_at: Some(at),
                    ..hosting(&[])
                };
                let end = turn(&unread, &request_two(operation));
                let cause = format!("404 at {at} (repository web)");
                assert_eq!(refusal(&end), cause);
                assert_eq!(unread.compared.take(), asked);
                assert_eq!(pull_requests(&end), [recorded("api", None)]);
            }
        }
    }

    #[test]
    fn a_merge_found_right_after_a_push_is_recorded_only_once_the_commit_was_looked_for() {
        // somebody merges #7 on the commit of the round before while the next one is pushed, and closes #9, which stops
        // the work in the same turn or, where web comes first, in the next one
        for web_first in [false, true] {
            let merged = PullRequest {
                state: PullState::Merged,
                ..open(EARLIER)
            };
            let polls = [open(EARLIER), merged.clone()].map(|pull| Ok((pull, Checks::Pending)));
            let hosting = FakeHosting {
                existing: RefCell::new(Some(merged)),
                polls: RefCell::new(polls.into()),
                listed: RefCell::new([("web".into(), of_web(open(WEB_COMMIT)))].into()),
                ..FakeHosting::default()
            };
            let mut request = request_two(Operation::OpenPullRequest);
            let mut publisher = FakePublisher::default();
            let mut turn = |request: &StepRequest| run(&hosting, &mut publisher, 0, request);
            let set_web = |state| hosting.listed.borrow_mut().get_mut("web").unwrap().state = state;
            if web_first {
                request.repositories.reverse();
                assert_eq!(turn(&request), NOT_YET);
            }
            set_web(PullState::Closed);
            let end = turn(&request);
            let repository = "web".to_string();
            assert_eq!(stop(&end), &StopReason::PullRequestClosed { repository });
            let api = pull_requests(&end).iter().find(|p| p.repository == "api");
            assert_eq!(api, Some(&recorded("api", None)), "web first: {web_first}");

            // so the visit of the retry tells that the merge left the commit out
            set_web(PullState::Open);
            hosting.remembered.take();
            let end = turn(&request);
            let late = format!("https://hosting/pull/7 was merged without the commit {COMMIT}");
            assert!(refusal(&end).contains(&late), "{end:?}");
            assert!(pull_requests(&end).contains(&recorded_merged("api")));
        }
    }

    #[test]
    fn a_work_on_one_repository_has_nothing_to_open_where_the_base_holds_its_commit_after_the_merge()
     {
        // the owner merged #7 on the commit of the round before, and the session that followed only took in the base
        let hosting = || FakeHosting {
            earlier: vec![PullRequest {
                state: PullState::Merged,
                ..open(EARLIER)
            }],
            on_base: vec!["main"],
            ..FakeHosting::default()
        };
        let request = |operation| {
            let mut request = request(operation, Some("Title\n"));
            request.repositories[0].pull_request = Some(7);
            request
        };
        for operation in Operation::ALL {
            let hosting = hosting();
            let mut publisher = FakePublisher::default();
            let end = run(&hosting, &mut publisher, 0, &request(operation));
            assert_eq!(verdict(&end), &PASSED, "{operation:?}");
            assert_eq!(pull_requests(&end), [recorded_merged("api")]);
            assert_eq!(publisher.pushed, []);
            assert!(hosting.opened.borrow().is_empty());
        }

        // a comparison that fails for a while ends the turn, and a refused one leaves the refusal to the requests that
        // publish; before it #7 is read by its number and then by the name of the branch
        let failing = FakeHosting {
            fails_at: Some(4),
            ..hosting()
        };
        let request = request(Operation::OpenPullRequest);
        let mut publisher = FakePublisher::default();
        cut(&failing, &mut publisher, &request, "502 at 4");
        assert_eq!(publisher.pushed, []);
        let refused = FakeHosting {
            refused_at: Some(4),
            ..hosting()
        };
        let end = run(&refused, &mut publisher, 0, &request);
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(publisher.pushed, [(BRANCH.into(), COMMIT.into())]);
        assert_eq!(refused.opened.borrow().len(), 1);
    }

    #[test]
    fn a_work_on_one_repository_opens_another_pull_request_after_a_merge_and_a_failed_push() {
        // the owner merged #7 on the commit of the round before, which the first turn remembers before its push fails
        let hosting = FakeHosting {
            earlier: vec![PullRequest {
                state: PullState::Merged,
                ..open(EARLIER)
            }],
            ..FakeHosting::default()
        };
        let mut request = request(Operation::OpenPullRequest, Some("Title\n"));
        request.repositories[0].pull_request = Some(7);
        let failed = Err(HostingError::Transient("network".into()));
        let mut publisher = FakePublisher {
            answers: [failed].into(),
            ..FakePublisher::default()
        };
        cut(&hosting, &mut publisher, &request, "network");
        let end = run(&hosting, &mut publisher, 0, &request);
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(publisher.pushed.len(), 2);
        assert_eq!(hosting.opened.borrow().len(), 1);
    }

    #[test]
    fn a_pull_request_that_this_visit_opened_and_somebody_merged_on_top_gets_no_second_one() {
        // the read of #9 after its push fails for a while
        let hosting = FakeHosting {
            fails_at: Some(8),
            on_base: vec!["web"],
            ..hosting_two(open(COMMIT), open(WEB_COMMIT))
        };
        let mut request = request_two(Operation::OpenPullRequest);
        request.repositories[1].pull_request = None;
        let mut publisher = FakePublisher::default();
        cut(&hosting, &mut publisher, &request, "502 at 8");
        let merged = PullRequest {
            state: PullState::Merged,
            ..open(THEIRS)
        };
        let mut listed = hosting.listed.borrow_mut();
        listed.insert("web".into(), of_web(merged));
        drop(listed);
        let end = run(&hosting, &mut publisher, 0, &request);
        assert_eq!(verdict(&end), &PASSED);
        assert_eq!(pull_requests(&end)[1], recorded_merged("web"));
        assert!(hosting.opened.borrow().is_empty());
    }

    // what the engine learns of the merges before a session of the work
    fn merges(
        hosting: &FakeHosting,
        request: &StepRequest,
    ) -> Result<Vec<RecordedPullRequest>, Box<StepEnd>> {
        Operations {
            hosting,
            publisher: &mut FakePublisher::default(),
            budget: &hosting.budget,
            now: &|| 0,
            remembered: &mut Remembered::default(),
            waiting: Waiting {
                interval: Duration::from_secs(10),
                limit: Duration::from_secs(60),
            },
            branch: BRANCH,
            log: &|problem, _| hosting.told.borrow_mut().push(problem.into()),
        }
        .merges(request)
        .unwrap()
        .map_err(Box::new)
    }

    #[test]
    fn before_a_session_each_open_recorded_pull_request_is_asked_once_whether_it_was_merged() {
        let request = || request_two(Operation::Merge);
        let web = |head| PullRequest {
            state: PullState::Merged,
            ..open(head)
        };
        let hosting = hosting_two(open(COMMIT), web(WEB_COMMIT));
        assert_eq!(
            merges(&hosting, &request()),
            Ok(vec![recorded_merged("web")])
        );
        assert_eq!(hosting.requests.take(), 2);
        // a closed one is for the operations to tell, and one that was merged before is asked for no more
        let hosting = hosting_two(with(PullState::Closed), web(WEB_COMMIT));
        assert_eq!(merges(&hosting, &closed_web(Operation::Merge)), Ok(vec![]));
        assert_eq!(hosting.requests.take(), 1);
        // no pull request of the work is known in web, or it writes to api alone
        let mut unknown = request();
        unknown.repositories[1].pull_request = None;
        assert_eq!(merges(&hosting, &unknown), Ok(vec![]));
        assert_eq!(hosting.requests.take(), 1);
        let mut alone = request();
        alone.repositories[1].writable = false;
        assert_eq!(merges(&hosting, &alone), Ok(vec![]));
        assert_eq!(hosting.requests.take(), 0);

        // a failure that passes ends the turn, and a refusal stops the work with what was found before
        let failing = FakeHosting {
            fails_at: Some(2),
            ..hosting_two(open(COMMIT), web(WEB_COMMIT))
        };
        assert_eq!(merges(&failing, &request()), Err(Box::new(NOT_YET)));
        assert_eq!(failing.told.take(), ["502 at 2"]);
        // the spent budget holds the session until its reset, with no request
        let spent = hosting_two(open(COMMIT), web(WEB_COMMIT));
        spent.budget.spend(RESET);
        let until_reset = Err(Box::new(held(RESET + 1)));
        assert_eq!(merges(&spent, &request()), until_reset);
        assert_eq!(spent.requests.take(), 0);
        let refused = FakeHosting {
            refused_at: Some(2),
            ..hosting_two(web(COMMIT), open(WEB_COMMIT))
        };
        let end = merges(&refused, &request()).unwrap_err();
        assert_eq!(refusal(&end), "404 at 2 (repository web)");
        assert_eq!(pull_requests(&end), [recorded_merged("api")]);
        // so does a commit that the merge left out, before a session works on top of it
        let end = merges(&hosting_two(open(COMMIT), web(EARLIER)), &request()).unwrap_err();
        assert!(refusal(&end).contains("needs a new work"), "{end:?}");
        assert_eq!(pull_requests(&end)[1], recorded_merged("web"));
    }

    #[test]
    fn checks_past_the_time_limit_stop_the_work() {
        let end = waiting(vec![Ok((open(COMMIT), Checks::Pending)); 7]);
        assert_eq!(stop(&end), &past_the_limit());
    }

    #[test]
    fn the_time_limit_counts_from_the_event_that_set_the_work_waiting() {
        // the first poll of an engine that started again
        let pending = vec![Ok((open(COMMIT), Checks::Pending))];
        assert_eq!(waiting_after(pending.clone(), 60, 59), NOT_YET);
        assert_eq!(stop(&waiting_after(pending, 60, 60)), &past_the_limit());
    }

    #[test]
    fn a_poll_that_fails_for_a_while_past_the_time_limit_stops_no_wait() {
        let failed = Err(HostingError::Transient("502".into()));
        for (checks, reason) in [
            (vec![Checks::Pending], Some(past_the_limit())),
            (vec![Checks::Green, Checks::Green], None),
        ] {
            let mut polls = vec![failed.clone(), failed.clone()];
            polls.extend(checks.into_iter().map(|checks| Ok((open(COMMIT), checks))));
            let end = waiting_after(polls, 60, 60);
            match reason {
                Some(reason) => assert_eq!(stop(&end), &reason),
                None => assert_eq!(verdict(&end), &PASSED),
            }
        }
    }

    #[test]
    fn an_empty_list_of_checks_waits_300_seconds_and_then_stops_the_work() {
        let unlisted = vec![Ok((open(COMMIT), Checks::Unlisted))];
        assert_eq!(waiting_after(unlisted.clone(), 3600, 299), NOT_YET);
        // also where the first poll that answers comes past the time limit, as after a night with the machine off
        for (limit, waited) in [(3600, 300), (3600, 3600), (300, 300)] {
            assert_eq!(
                stop(&waiting_after(unlisted.clone(), limit, waited)),
                &StopReason::ChecksWithoutResult {
                    cause: format!("the hosting lists no check for the commit {COMMIT} of api")
                }
            );
        }
    }

    #[test]
    fn checks_listed_within_300_seconds_are_waited_for() {
        let polls = [
            Checks::Unlisted,
            Checks::Pending,
            Checks::Green,
            Checks::Green,
        ];
        let polls = polls.map(|checks| Ok((open(COMMIT), checks))).to_vec();
        assert_eq!(verdict(&waiting_after(polls, 3600, 290)), &PASSED);
    }

    #[test]
    fn a_time_limit_below_300_seconds_ends_an_empty_wait_with_its_own_reason() {
        // also where the first poll that answers comes after both
        for waited in [60, 300] {
            let end = waiting_after(vec![Ok((open(COMMIT), Checks::Unlisted))], 60, waited);
            assert_eq!(stop(&end), &past_the_limit());
        }
    }

    #[test]
    fn checks_ended_with_no_result_stop_the_work_with_no_round() {
        let checks = Checks::NoResult {
            checks: "build cancelled".into(),
        };
        let end = waiting(vec![Ok((open(COMMIT), checks))]);
        assert_eq!(
            stop(&end),
            &StopReason::ChecksWithoutResult {
                cause: "the checks of api ended with no result: build cancelled".into()
            }
        );
    }

    #[test]
    fn a_branch_moved_under_the_factory_is_a_refusal() {
        let moved = || Ok((open("2222"), Checks::Pending));
        // at once where an earlier turn of the visit read the pull request
        for before in [moved(), Ok((open(COMMIT), Checks::Pending))] {
            let end = waiting(vec![before, moved()]);
            assert!(refusal(&end).contains("moved under the factory"));
        }
    }

    #[test]
    fn a_pull_request_that_does_not_show_the_last_push_yet_is_read_again() {
        // that of the round before, whose conflict the push resolved
        let before = || conflicting(BASE);
        let green = || Ok((open(COMMIT), Checks::Green));
        let polls = vec![Ok((before(), Checks::Green)), green(), green()];
        // also where the time limit has run out
        assert_eq!(verdict(&waiting_after(polls, 60, 60)), &PASSED);

        let hosting = hosting_two(open(COMMIT), before());
        assert_eq!(merging(&hosting, false), NOT_YET);
        assert!(merged(&hosting).is_empty());
        let web = of_web(open(WEB_COMMIT));
        hosting.listed.borrow_mut().insert("web".into(), web);
        assert_eq!(verdict(&merging(&hosting, false)), &PASSED);

        let (end, _) = waiting_for_merge(Some(before()), false);
        assert_eq!(end, NOT_YET);
    }

    #[test]
    fn a_failure_or_the_spent_budget_at_any_request_ends_the_turn_and_the_next_turn_does_the_step()
    {
        let polled = |existing, pull| FakeHosting {
            existing: RefCell::new(Some(existing)),
            polls: RefCell::new([Ok((pull, Checks::Green))].into()),
            ..FakeHosting::default()
        };
        let green = || polled(open(COMMIT), open(COMMIT));
        let conflict = || polled(conflicting(COMMIT), conflicting(COMMIT));
        let closed = || polled(with(PullState::Closed), open(COMMIT));
        // red checks and a request for changes beside them
        let reviewed = || {
            let mut hosting = green();
            hosting.polls = RefCell::new([Ok((open(COMMIT), red("lint")))].into());
            reviewing(&hosting, "api", vec![review(5, "jan", true)]);
            hosting
        };
        let cases: [(Operation, bool, &dyn Fn() -> FakeHosting); 13] = [
            (Operation::OpenPullRequest, false, &FakeHosting::default),
            (Operation::OpenPullRequest, false, &green),
            (Operation::OpenPullRequest, true, &closed),
            (Operation::WaitForChecks, false, &green),
            (Operation::WaitForChecks, false, &conflict),
            (Operation::WaitForChecks, false, &reviewed),
            (Operation::WaitForChecks, true, &closed),
            (Operation::WaitForMerge, false, &|| {
                hosting_two(with(PullState::Merged), with(PullState::Merged))
            }),
            (Operation::WaitForMerge, false, &conflict),
            (Operation::WaitForMerge, true, &closed),
            (Operation::Merge, false, &|| {
                hosting_two(open(COMMIT), open(WEB_COMMIT))
            }),
            (Operation::Merge, false, &|| {
                hosting_two(open(COMMIT), conflicting(WEB_COMMIT))
            }),
            (Operation::Merge, true, &|| {
                hosting_two(open(COMMIT), with(PullState::Closed))
            }),
        ];
        for (operation, reopen, hosting) in cases {
            let undisturbed = hosting();
            let mut request = request(operation, Some("Title\n"));
            reopening(&mut request, reopen);
            // past the time limit of the checks, which only an answer of the hosting ends
            request.waited = Duration::from_secs(60);
            if undisturbed.listed.borrow().contains_key("web") {
                request.repositories[1].writable = true;
                request.repositories[1].commit = Some(WEB_COMMIT.into());
            }
            let end = resumed(&undisturbed, &mut FakePublisher::default(), &request);
            // those of its first turn
            let counted = hosting();
            run(&counted, &mut FakePublisher::default(), 0, &request);
            let requests = counted.requests.take();
            assert!(requests > 1, "{operation:?}: {end:?}");
            // the hosting did nothing, it did what it was asked and only its answer was lost, or the budget is spent
            for (at, answer_lost, spent) in (1..=requests)
                .flat_map(|at| [(at, false, false), (at, true, false), (at, false, true)])
            {
                let hosting = FakeHosting {
                    fails_at: (!spent).then_some(at),
                    spent_at: spent.then_some(at),
                    answer_lost,
                    ..hosting()
                };
                let mut publisher = FakePublisher::default();
                let cause = match spent {
                    true => SPENT.into(),
                    false => format!("502 at {at}"),
                };
                cut(&hosting, &mut publisher, &request, &cause);
                let next = resumed(&hosting, &mut publisher, &request);
                assert_eq!(next, end, "{operation:?} {cause}");
                // once, however many turns it took
                assert_eq!(hosting.opened, undisturbed.opened);
                assert_eq!(hosting.reopened, undisturbed.reopened);
                assert_eq!(hosting.merges, undisturbed.merges);
                // only the last request comes after the push
                let pushes = match operation {
                    Operation::OpenPullRequest => 1 + usize::from(at == requests),
                    _ => 0,
                };
                let push = (BRANCH.to_string(), COMMIT.to_string());
                assert_eq!(publisher.pushed, vec![push; pushes]);
            }
        }
    }

    #[test]
    fn a_refusal_stops_no_work_while_the_read_that_follows_it_fails_or_waits_for_the_budget() {
        for spent in [false, true] {
            // the request took place and its answer was lost, so the hosting refuses another
            for (operation, at, hosting) in [
                (
                    Operation::OpenPullRequest,
                    4,
                    FakeHosting {
                        open_refusal: Some("422 a pull request already exists".into()),
                        ..FakeHosting::default()
                    },
                ),
                (
                    Operation::Merge,
                    6,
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
                    fails_at: (!spent).then_some(at),
                    spent_at: spent.then_some(at),
                    ..hosting
                };
                let mut publisher = FakePublisher::default();
                let request = request(operation, Some("Title\n"));
                let cause = match spent {
                    true => SPENT.into(),
                    false => format!("502 at {at}"),
                };
                cut(&hosting, &mut publisher, &request, &cause);
                let end = run(&hosting, &mut publisher, RESET + 1, &request);
                assert_eq!(verdict(&end), &PASSED);
                let done = hosting.opened.borrow().len() + hosting.merges.borrow().len();
                assert_eq!(done, 1, "{operation:?}");
            }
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
                5,
                vec![],
                StopReason::HostingRefused {
                    cause: moved.clone(),
                    open: vec!["api".into(), "web".into()],
                },
            ),
            (6, vec!["api"], incomplete(&moved)),
        ] {
            let hosting = FakeHosting {
                fails_at: Some(fails_at),
                ..hosting_two(open(COMMIT), open(WEB_COMMIT))
            };
            let end = merging(&hosting, false);
            assert!(matches!(end, StepEnd::NotYet { .. }), "{end:?}");
            assert_eq!(merged(&hosting), before);

            hosting.listed.borrow_mut().get_mut("web").unwrap().head = "4444".into();
            let end = merging(&hosting, false);
            assert_eq!(stop(&end), &stopped);
            assert_eq!(merged(&hosting), before);
        }
    }

    #[test]
    fn a_spent_budget_holds_the_requests_of_every_work_until_one_second_past_its_reset() {
        let hosting = FakeHosting {
            spent_at: Some(1),
            ..hosting_two(open(COMMIT), open(WEB_COMMIT))
        };
        let mut publisher = FakePublisher::default();
        let mut turn = |operation, now| {
            // each is a turn of another work
            hosting.remembered.take();
            let request = request_two(operation);
            run(&hosting, &mut publisher, now, &request)
        };
        assert_eq!(turn(Operation::WaitForChecks, 40), held(61));
        for operation in Operation::ALL {
            assert_eq!(turn(operation, 70), held(31), "{operation:?}");
            assert_eq!(turn(operation, RESET), held(1), "{operation:?}");
        }
        assert_eq!(*hosting.requests.borrow(), 1, "before the reset");
        assert_eq!(hosting.told.take(), [SPENT; 9]);

        assert_eq!(turn(Operation::WaitForMerge, RESET + 1), NOT_YET);
        assert_eq!(*hosting.requests.borrow(), 5);
        assert!(publisher.pushed.is_empty());
    }

    #[test]
    fn a_budget_that_another_work_meets_spent_during_a_turn_holds_the_next_request_of_that_turn() {
        for operation in Operation::ALL {
            let hosting = FakeHosting {
                beside: Some((1, RESET)),
                ..hosting_two(open(COMMIT), open(WEB_COMMIT))
            };
            let request = request_two(operation);
            cut(&hosting, &mut FakePublisher::default(), &request, SPENT);
            assert_eq!(*hosting.requests.borrow(), 1, "{operation:?}");
        }

        // the requests after the search, which is one where it finds none and two where it finds #7: the opening, the
        // read after a refused one, the reopening, the commit of the base, the reviews, the merge and the read after a
        // refused one; a comparison with the base comes before it
        let none = FakeHosting::default;
        let found = |pull| FakeHosting {
            listed: RefCell::new([("api".into(), pull)].into()),
            ..none()
        };
        let refused = Err(HostingError::Refused("405 not mergeable".into()));
        for (operation, hosting, at) in [
            (Operation::OpenPullRequest, none(), 2),
            (
                Operation::OpenPullRequest,
                FakeHosting {
                    open_refusal: Some("422 a pull request already exists".into()),
                    ..none()
                },
                3,
            ),
            (
                Operation::OpenPullRequest,
                found(with(PullState::Closed)),
                3,
            ),
            (Operation::WaitForMerge, found(with(PullState::Closed)), 3),
            (Operation::WaitForChecks, found(conflicting(COMMIT)), 3),
            (Operation::Merge, found(open(COMMIT)), 3),
            (Operation::Merge, found(open(COMMIT)), 4),
            (
                Operation::Merge,
                FakeHosting {
                    merge_answers: RefCell::new([refused].into()),
                    ..found(open(COMMIT))
                },
                5,
            ),
        ] {
            let hosting = FakeHosting {
                beside: Some((at, RESET)),
                ..hosting
            };
            let mut request = request(operation, Some("Title\n"));
            reopening(&mut request, true);
            cut(&hosting, &mut FakePublisher::default(), &request, SPENT);
            assert_eq!(*hosting.requests.borrow(), at, "{operation:?}");
        }

        // in a cleanup the closing of #7 and the deletion of its branch
        for at in [2, 3] {
            let hosting = FakeHosting {
                beside: Some((at, RESET)),
                ..found(open(COMMIT))
            };
            clean_up(&hosting, &request(Operation::WaitForMerge, None), true);
            assert_eq!(*hosting.requests.borrow(), at);
        }
    }

    #[test]
    fn of_two_answers_that_name_a_reset_the_later_one_holds() {
        for (other, later) in [(60, RESET), (160, 160)] {
            let hosting = FakeHosting {
                beside: Some((1, other)),
                spent_at: Some(1),
                ..hosting_two(open(COMMIT), open(WEB_COMMIT))
            };
            let request = request_two(Operation::WaitForMerge);
            let turn = |now| {
                let mut publisher = FakePublisher::default();
                run(&hosting, &mut publisher, now, &request)
            };
            assert_eq!(turn(0), held(later + 1));
            assert_eq!(turn(later), held(1));
            assert_eq!(*hosting.requests.borrow(), 1);
            assert_eq!(turn(later + 1), NOT_YET);
        }
    }

    #[test]
    fn the_time_limit_keeps_counting_while_a_spent_budget_is_waited_out_until_its_reset() {
        for (waited, checks, stops) in [
            (50, Checks::Pending, true),
            (70, Checks::Pending, true),
            (50, Checks::Green, false),
        ] {
            let hosting = FakeHosting {
                spent_at: Some(1),
                polls: RefCell::new([Ok((open(COMMIT), checks))].into()),
                ..FakeHosting::default()
            };
            let mut publisher = FakePublisher::default();
            let mut request = request(Operation::WaitForChecks, None);
            request.repositories[0].pull_request = Some(7);
            request.waited = Duration::from_secs(waited);
            cut(&hosting, &mut publisher, &request, SPENT);

            // the first poll that answers is the one that judges the limit of 60 s
            request.waited += Duration::from_secs(RESET + 1);
            let end = run(&hosting, &mut publisher, RESET + 1, &request);
            match stops {
                true => assert_eq!(stop(&end), &past_the_limit()),
                false => assert_eq!(end, NOT_YET),
            }
        }
    }

    #[test]
    fn a_repository_with_no_address_on_github_leaves_the_work_waiting() {
        let mut request = request(Operation::OpenPullRequest, Some("Title\n"));
        request.repositories[0].address = "gitlab:owner/api".into();
        let outcome = Operations {
            hosting: &FakeHosting::default(),
            publisher: &mut FakePublisher::default(),
            budget: &Budget::default(),
            now: &|| 0,
            remembered: &mut Remembered::default(),
            waiting: Waiting {
                interval: Duration::from_secs(1),
                limit: Duration::from_secs(1),
            },
            branch: BRANCH,
            log: &|_, _| {},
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
            budget: &hosting.budget,
            now: &|| 0,
            remembered: &mut Remembered::default(),
            waiting: Waiting {
                interval: Duration::from_secs(1),
                limit: Duration::from_secs(1),
            },
            branch: BRANCH,
            log: &|_, _| {},
        }
        .clean_up(&request.work, &request.repositories, cancelled, false)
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

        // also in a repository that is closed for the work, and beside a commit that came after the merge
        for head in [WEB_COMMIT, EARLIER] {
            let web = PullRequest {
                state: PullState::Merged,
                ..open(head)
            };
            let hosting = hosting_two(open(COMMIT), web);
            assert!(clean_up(&hosting, &closed_web(Operation::Merge), false).is_empty());
            assert_eq!(hosting.deleted.borrow().len(), 1);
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
        let mut request = request(Operation::WaitForChecks, None);
        request.repositories[0].recorded.insert(0, EARLIER.into());
        let clean_up = |hosting: &FakeHosting| clean_up(hosting, &request, true);
        for (pull, closed) in [
            (Some(open(COMMIT)), 1),
            // of a step that stopped before its record, and the work has committed since
            (Some(open(EARLIER)), 1),
            (Some(with(PullState::Closed)), 0),
            (None, 0),
        ] {
            let hosting = FakeHosting {
                existing: RefCell::new(pull),
                tip: Some(COMMIT.into()),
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
            tip: Some(COMMIT.into()),
            ..FakeHosting::default()
        };
        assert_eq!(
            clean_up(&refusing),
            ["the branch factory/main/w1 of api stayed: the hosting answered 403"]
        );
    }

    #[test]
    fn cleanup_leaves_a_branch_the_work_never_pushed_to_with_its_pull_request_and_says_so() {
        let mut request = request(Operation::OpenPullRequest, None);
        request.repositories[0].recorded.insert(0, EARLIER.into());
        let pull_stayed = "the pull request https://hosting/pull/7 of api stayed open: it holds commits that are not of this work";
        let stayed =
            "the branch factory/main/w1 of api stayed: it holds commits that are not of this work";
        let maybe = "the branch factory/main/w1 of api may still be there: 502 at 2";
        let theirs = |state| vec![of_earlier_work(3, state)];
        // the requests look for a pull request, which is another one where one is found, read the tip and delete
        for (story, cancelled, earlier, tip, fails_at, left, deleted, requests) in [
            (
                "open",
                true,
                theirs(PullState::Open),
                Some(THEIRS),
                None,
                vec![pull_stayed, stayed],
                0,
                3,
            ),
            (
                "closed",
                true,
                theirs(PullState::Closed),
                Some(THEIRS),
                None,
                vec![stayed],
                0,
                3,
            ),
            (
                "merged",
                true,
                theirs(PullState::Merged),
                Some(THEIRS),
                None,
                vec![stayed],
                0,
                3,
            ),
            (
                "alone",
                true,
                vec![],
                Some(THEIRS),
                None,
                vec![stayed],
                0,
                2,
            ),
            (
                "at the start commit",
                true,
                vec![],
                Some(BASE),
                None,
                vec![stayed],
                0,
                2,
            ),
            (
                "of an earlier round",
                true,
                vec![],
                Some(EARLIER),
                None,
                vec![],
                1,
                3,
            ),
            (
                "of the last push",
                true,
                vec![],
                Some(COMMIT),
                None,
                vec![],
                1,
                3,
            ),
            ("no branch", true, vec![], None, None, vec![], 0, 2),
            (
                "no answer",
                true,
                vec![],
                Some(THEIRS),
                Some(2),
                vec![maybe],
                0,
                2,
            ),
            // a work that walked its flow deletes no branch without a merge
            (
                "walked",
                false,
                theirs(PullState::Open),
                Some(THEIRS),
                None,
                vec![],
                0,
                2,
            ),
        ] {
            let hosting = FakeHosting {
                earlier,
                tip: tip.map(String::from),
                fails_at,
                ..FakeHosting::default()
            };
            assert_eq!(clean_up(&hosting, &request, cancelled), left, "{story}");
            assert_eq!(hosting.deleted.borrow().len(), deleted, "{story}");
            assert!(hosting.closed.borrow().is_empty(), "{story}");
            assert_eq!(hosting.requests.take(), requests, "{story}");
        }
    }

    #[test]
    fn a_cleanup_the_hosting_cuts_short_names_the_pull_request_and_the_branch_that_stayed() {
        let maybe = "a pull request of api from factory/main/w1 may still be open: 502 at 1";
        let branch_maybe = "the branch factory/main/w1 of api may still be there: 502 at 1";
        let stayed = "the pull request https://hosting/pull/7 of api stayed open: 502 at 2";
        let branch_stayed = "the branch factory/main/w1 of api stayed: 502 at 2";
        for (recorded, cancelled, fails_at, left) in [
            // the search fails, also for one that no step recorded
            (Some(7), true, 1, vec![maybe, branch_maybe]),
            (None, true, 1, vec![maybe, branch_maybe]),
            // the open one of a work that walked its flow passes to the owner
            (Some(7), false, 1, vec![branch_maybe]),
            // the closing fails
            (Some(7), true, 2, vec![stayed, branch_stayed]),
        ] {
            let mut request = request(Operation::WaitForMerge, None);
            request.repositories[0].pull_request = recorded;
            let hosting = FakeHosting {
                existing: RefCell::new(Some(open(COMMIT))),
                polls: RefCell::new([Ok((open(COMMIT), Checks::Green))].into()),
                fails_at: Some(fails_at),
                ..FakeHosting::default()
            };
            assert_eq!(clean_up(&hosting, &request, cancelled), left);
            assert!(hosting.closed.borrow().is_empty() && hosting.deleted.borrow().is_empty());
        }
    }

    #[test]
    fn a_login_that_does_not_work_asks_for_a_retry_at_a_step_and_for_none_in_a_cleanup() {
        let hosting = FakeHosting {
            polls: RefCell::new([Err(HostingError::Login("401 at 1".into()))].into()),
            ..FakeHosting::default()
        };
        let mut request = request(Operation::WaitForMerge, None);
        request.repositories[0].pull_request = Some(7);
        let end = run(&hosting, &mut FakePublisher::default(), 0, &request);
        assert_eq!(
            refusal(&end),
            "401 at 1; log in to `gh` on this machine and answer `retry` (repository api)"
        );
        assert_eq!(
            clean_up(&hosting, &request, false),
            ["the branch factory/main/w1 of api may still be there: 401 at 1"]
        );
    }

    #[test]
    fn a_cleanup_asks_for_nothing_while_the_budget_is_spent_and_names_all_that_stayed() {
        let maybe = |name: &str| {
            format!("a pull request of {name} from {BRANCH} may still be open: {SPENT}")
        };
        let branch_maybe =
            |name: &str| format!("the branch {BRANCH} of {name} may still be there: {SPENT}");
        let open_still =
            format!("the pull request https://hosting/pull/7 of api stayed open: {SPENT}");
        let branch_stayed = format!("the branch {BRANCH} of api stayed: {SPENT}");
        let request = request_two(Operation::WaitForMerge);
        for (spent_at, cancelled, mut left) in [
            // before the cleanup begins, also that of a work which walked its flow
            (0, true, vec![maybe("api"), branch_maybe("api")]),
            (0, false, vec![branch_maybe("api")]),
            // at the read of the pull request of api, at its closing and at the deletion of its branch
            (1, true, vec![maybe("api"), branch_maybe("api")]),
            (2, true, vec![open_still, branch_stayed.clone()]),
            (3, true, vec![branch_stayed]),
        ] {
            let hosting = FakeHosting {
                spent_at: Some(spent_at),
                ..hosting_two(open(COMMIT), open(WEB_COMMIT))
            };
            if spent_at == 0 {
                hosting.budget.spend(RESET);
            }
            left.extend(cancelled.then(|| maybe("web")));
            left.push(branch_maybe("web"));
            assert_eq!(clean_up(&hosting, &request, cancelled), left);
            assert_eq!(*hosting.requests.borrow(), spent_at, "one went out for web");
            assert_eq!(hosting.closed.borrow().len(), usize::from(spent_at == 3));
            assert!(hosting.deleted.borrow().is_empty());
        }
    }
}
