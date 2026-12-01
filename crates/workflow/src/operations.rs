use std::time::Duration;

use domain::{Operation, Verdict};

use crate::{FileEntry, StepEnd, StepOutcome, StepRepository, StepRequest};

pub const DESCRIPTION_FILE: &str = "steps/pull-request.md";
pub const PULL_REQUESTS_FILE: &str = "pull-requests.md";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostingSetting {
    pub repository: String,
    pub slug: String,
    pub base: String,
    pub branches: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostedRepository {
    pub name: String,
    pub slug: String,
    pub base: String,
    pub branch: String,
}

impl HostingSetting {
    pub fn for_work(&self, work: &str) -> HostedRepository {
        HostedRepository {
            name: self.repository.clone(),
            slug: self.slug.clone(),
            base: self.base.clone(),
            branch: format!("{}{work}", self.branches),
        }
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
    Green,
    Red { log: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostingError {
    Transient(String),
    Refused(String),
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
    fn checks(&self, repository: &HostedRepository, commit: &str) -> Result<Checks, HostingError>;
    fn delete_branch(&self, repository: &HostedRepository) -> Result<(), HostingError>;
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
    pub settings: &'a [HostingSetting],
}

struct Target {
    hosted: HostedRepository,
    commit: String,
}

impl<H: Hosting, P: Publisher, C: Clock> Operations<'_, H, P, C> {
    pub fn run(&mut self, operation: Operation, request: &StepRequest) -> Result<StepEnd, String> {
        let targets = self.targets(request)?;
        if targets.is_empty() {
            return Ok(not_passed(
                "no-commits.md",
                "No repository of the work has a recorded commit, so there is no branch to publish.\n"
                    .into(),
            ));
        }
        match operation {
            Operation::OpenPullRequest => self.open(request, &targets),
            Operation::WaitForChecks => self.wait(request, &targets),
            Operation::Merge | Operation::WaitForMerge => {
                Err(format!("the factory does not run `{}` yet", operation.id()))
            }
        }
    }

    pub fn clean_up(&self, work: &str, repositories: &[StepRepository]) -> Vec<String> {
        let mut problems = Vec::new();
        for repository in repositories.iter().filter(|r| r.writable) {
            let Some(setting) = self
                .settings
                .iter()
                .find(|setting| setting.repository == repository.name)
            else {
                continue;
            };
            let hosted = setting.for_work(work);
            let merged = match self.hosting.find_pull_request(&hosted) {
                Ok(pull) => pull.is_some_and(|pull| pull.state == PullState::Merged),
                Err(HostingError::Transient(problem) | HostingError::Refused(problem)) => {
                    problems.push(format!("{}: {problem}", hosted.name));
                    continue;
                }
            };
            if merged
                && let Err(HostingError::Transient(problem) | HostingError::Refused(problem)) =
                    self.hosting.delete_branch(&hosted)
            {
                problems.push(format!("{}: {problem}", hosted.name));
            }
        }
        problems
    }

    fn targets(&self, request: &StepRequest) -> Result<Vec<Target>, String> {
        let mut targets = Vec::new();
        for repository in request.repositories.iter().filter(|r| r.writable) {
            let Some(commit) = &repository.commit else {
                continue;
            };
            let setting = self
                .settings
                .iter()
                .find(|setting| setting.repository == repository.name)
                .ok_or_else(|| {
                    format!(
                        "the repository {} has no hosting configured",
                        repository.name
                    )
                })?;
            targets.push(Target {
                hosted: setting.for_work(&request.work),
                commit: commit.clone(),
            });
        }
        Ok(targets)
    }

    fn retried<T>(
        &mut self,
        mut call: impl FnMut(&H) -> Result<T, HostingError>,
    ) -> Result<T, String> {
        loop {
            match call(self.hosting) {
                Ok(value) => return Ok(value),
                Err(HostingError::Transient(_)) => self.clock.sleep(self.waiting.interval),
                Err(HostingError::Refused(refusal)) => return Err(refusal),
            }
        }
    }

    fn pushed(&mut self, request: &StepRequest, target: &Target) -> Result<Option<String>, String> {
        loop {
            match self
                .publisher
                .push(&request.work, &target.hosted, &target.commit)?
            {
                Ok(()) => return Ok(None),
                Err(HostingError::Transient(_)) => self.clock.sleep(self.waiting.interval),
                Err(HostingError::Refused(refusal)) => return Ok(Some(refusal)),
            }
        }
    }

    fn open(&mut self, request: &StepRequest, targets: &[Target]) -> Result<StepEnd, String> {
        let Some((title, body)) = description(request) else {
            return Ok(not_passed(
                "pull-request.md",
                format!(
                    "Open pull request needs `{DESCRIPTION_FILE}` in the work folder: its first line is the title, the rest the description.\n"
                ),
            ));
        };
        let mut lines = String::new();
        for target in targets {
            let hosted = &target.hosted;
            let existing = match self.retried(|hosting| hosting.find_pull_request(hosted)) {
                Ok(existing) => existing,
                Err(refusal) => return Ok(refused(hosted, &refusal)),
            };
            let pull = match existing {
                Some(pull) if pull.state == PullState::Merged => pull,
                Some(pull) if pull.state == PullState::Closed => return Ok(closed(hosted, &pull)),
                existing => {
                    if let Some(refusal) = self.pushed(request, target)? {
                        return Ok(refused(hosted, &refusal));
                    }
                    match existing {
                        Some(pull) => pull,
                        None => {
                            match self
                                .retried(|hosting| hosting.open_pull_request(hosted, &title, &body))
                            {
                                Ok(pull) => pull,
                                Err(refusal) => return Ok(refused(hosted, &refusal)),
                            }
                        }
                    }
                }
            };
            lines.push_str(&format!(
                "{}: {} #{} {} -> {}\n",
                hosted.name, pull.url, pull.number, hosted.branch, hosted.base
            ));
        }
        Ok(StepEnd::Handed(StepOutcome {
            verdict: Verdict::Passed,
            files: vec![FileEntry {
                path: PULL_REQUESTS_FILE.into(),
                content: lines.into_bytes(),
            }],
            commits: Vec::new(),
        }))
    }

    fn wait(&mut self, request: &StepRequest, targets: &[Target]) -> Result<StepEnd, String> {
        let started = self.clock.elapsed();
        let mut numbers = Vec::new();
        for target in targets {
            let hosted = &target.hosted;
            match self.retried(|hosting| hosting.find_pull_request(hosted)) {
                Ok(Some(pull)) => numbers.push(pull.number),
                Ok(None) => {
                    return Ok(ask(
                        format!(
                            "Wait for checks found no pull request of {} from {} on {}. End the work, or open one in the hosting and answer to run the same step again?",
                            hosted.name, hosted.branch, hosted.slug
                        ),
                        "end the work",
                    ));
                }
                Err(refusal) => return Ok(refused(hosted, &refusal)),
            }
        }
        loop {
            let mut pending = Vec::new();
            let mut report = String::new();
            for (target, number) in targets.iter().zip(&numbers) {
                let hosted = &target.hosted;
                let pull = match self.retried(|hosting| hosting.pull_request(hosted, *number)) {
                    Ok(pull) => pull,
                    Err(refusal) => return Ok(refused(hosted, &refusal)),
                };
                match pull.state {
                    PullState::Merged => continue,
                    PullState::Closed => return Ok(closed(hosted, &pull)),
                    PullState::Open => {}
                }
                if pull.head != target.commit {
                    return Ok(refused(
                        hosted,
                        &format!(
                            "the branch {} moved under the factory: the pull request holds {}, the factory verified {}",
                            hosted.branch, pull.head, target.commit
                        ),
                    ));
                }
                if pull.conflicts == Some(true) {
                    report.push_str(&format!(
                        "# {}: the pull request {} conflicts with its base branch {}\n\nThe fresh base is `origin/{}` in the clone of {}: the factory fetched it, and you cannot fetch. Merge it into the branch of the work and resolve the conflict. Only a merge passes; a rebase or an amended commit is refused.\n\n",
                        hosted.name, pull.url, hosted.base, hosted.base, hosted.name
                    ));
                    continue;
                }
                match self.retried(|hosting| hosting.checks(hosted, &target.commit)) {
                    Ok(Checks::Green) => {}
                    Ok(Checks::Pending) => pending.push(hosted.name.clone()),
                    Ok(Checks::Red { log }) => report.push_str(&format!(
                        "# {}: the checks of {} at {} are red\n\n{log}\n\n",
                        hosted.name, pull.url, target.commit
                    )),
                    Err(refusal) => return Ok(refused(hosted, &refusal)),
                }
            }
            if !report.is_empty() {
                return Ok(not_passed(
                    &format!("checks/visit-{}.md", request.visit),
                    report,
                ));
            }
            if pending.is_empty() {
                return Ok(passed());
            }
            let waited = self.clock.elapsed().saturating_sub(started);
            if waited >= self.waiting.limit {
                return Ok(ask(
                    format!(
                        "The checks of {} gave no result within the limit of {} s. Wait longer, send the work back, or pass?",
                        pending.join(", "),
                        self.waiting.limit.as_secs()
                    ),
                    "wait longer",
                ));
            }
            self.clock.sleep(self.waiting.interval);
        }
    }
}

fn description(request: &StepRequest) -> Option<(String, String)> {
    let file = request
        .folder
        .iter()
        .find(|file| file.path == DESCRIPTION_FILE)?;
    let text = String::from_utf8_lossy(&file.content);
    let text = text.trim_start();
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    let title = first.trim_start_matches('#').trim();
    (!title.is_empty()).then(|| (title.to_string(), rest.trim().to_string()))
}

fn passed() -> StepEnd {
    StepEnd::Handed(StepOutcome {
        verdict: Verdict::Passed,
        files: Vec::new(),
        commits: Vec::new(),
    })
}

fn not_passed(report: &str, text: String) -> StepEnd {
    StepEnd::Handed(StepOutcome {
        verdict: Verdict::NotPassed {
            report: Some(report.into()),
        },
        files: vec![FileEntry {
            path: report.into(),
            content: text.into_bytes(),
        }],
        commits: Vec::new(),
    })
}

fn ask(question: String, recommendation: &str) -> StepEnd {
    StepEnd::Handed(StepOutcome {
        verdict: Verdict::Question {
            question,
            recommendation: Some(recommendation.into()),
        },
        files: Vec::new(),
        commits: Vec::new(),
    })
}

fn refused(hosted: &HostedRepository, refusal: &str) -> StepEnd {
    ask(
        format!(
            "The hosting refused an operation on {} ({}): {refusal}. Remove the cause and answer to run the same step again.",
            hosted.name, hosted.slug
        ),
        "run the step again once the cause is removed",
    )
}

fn closed(hosted: &HostedRepository, pull: &PullRequest) -> StepEnd {
    ask(
        format!(
            "The pull request {} of {} was closed without a merge. End the work, or reopen it in the hosting and answer to run the same step again?",
            pull.url, hosted.name
        ),
        "end the work",
    )
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;

    use domain::StepKind;

    use super::*;
    use crate::Start;

    const COMMIT: &str = "1111111111111111111111111111111111111111";

    #[derive(Default)]
    struct FakeHosting {
        existing: RefCell<Option<PullRequest>>,
        polls: RefCell<VecDeque<Result<(PullRequest, Checks), HostingError>>>,
        opened: RefCell<Vec<(String, String)>>,
        open_refusal: Option<String>,
        deleted: RefCell<Vec<String>>,
        requests: RefCell<u32>,
    }

    impl FakeHosting {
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
            _: &HostedRepository,
        ) -> Result<Option<PullRequest>, HostingError> {
            *self.requests.borrow_mut() += 1;
            Ok(self.existing.borrow().clone())
        }

        fn pull_request(&self, _: &HostedRepository, _: u64) -> Result<PullRequest, HostingError> {
            *self.requests.borrow_mut() += 1;
            self.poll().map(|(pull, _)| pull)
        }

        fn open_pull_request(
            &self,
            _: &HostedRepository,
            title: &str,
            body: &str,
        ) -> Result<PullRequest, HostingError> {
            if let Some(refusal) = &self.open_refusal {
                return Err(HostingError::Refused(refusal.clone()));
            }
            self.opened.borrow_mut().push((title.into(), body.into()));
            let pull = open(COMMIT);
            *self.existing.borrow_mut() = Some(pull.clone());
            Ok(pull)
        }

        fn checks(&self, _: &HostedRepository, _: &str) -> Result<Checks, HostingError> {
            *self.requests.borrow_mut() += 1;
            self.poll().map(|(_, checks)| checks)
        }

        fn delete_branch(&self, repository: &HostedRepository) -> Result<(), HostingError> {
            self.deleted.borrow_mut().push(repository.branch.clone());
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
    }

    impl Clock for FakeClock {
        fn elapsed(&self) -> Duration {
            self.now
        }

        fn sleep(&mut self, duration: Duration) {
            self.now += duration;
            self.sleeps += 1;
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
            step: operation.id().into(),
            kind: StepKind::Operation(operation),
            visit: 2,
            start: Start::First,
            reason: None,
            answered: Vec::new(),
            repositories: vec![
                StepRepository {
                    name: "api".into(),
                    writable: true,
                    commit: Some(COMMIT.into()),
                },
                StepRepository {
                    name: "web".into(),
                    writable: false,
                    commit: None,
                },
            ],
            folder: description
                .map(|text| FileEntry {
                    path: DESCRIPTION_FILE.into(),
                    content: text.as_bytes().to_vec(),
                })
                .into_iter()
                .collect(),
            standing_answers: String::new(),
            instructions: Vec::new(),
            earlier: Vec::new(),
        }
    }

    fn settings() -> Vec<HostingSetting> {
        vec![HostingSetting {
            repository: "api".into(),
            slug: "owner/api".into(),
            base: "main".into(),
            branches: "factory/".into(),
        }]
    }

    fn run(
        hosting: &FakeHosting,
        publisher: &mut FakePublisher,
        clock: &mut FakeClock,
        request: &StepRequest,
    ) -> StepEnd {
        let settings = settings();
        let StepKind::Operation(operation) = request.kind else {
            unreachable!()
        };
        Operations {
            hosting,
            publisher,
            clock,
            waiting: Waiting {
                interval: Duration::from_secs(10),
                limit: Duration::from_secs(60),
            },
            settings: &settings,
        }
        .run(operation, request)
        .unwrap()
    }

    fn verdict(end: &StepEnd) -> &Verdict {
        match end {
            StepEnd::Handed(outcome) => &outcome.verdict,
            StepEnd::Unfinished { .. } => panic!("an operation always hands over"),
        }
    }

    fn file(end: &StepEnd, path: &str) -> String {
        let StepEnd::Handed(outcome) = end else {
            panic!()
        };
        let file = outcome.files.iter().find(|file| file.path == path).unwrap();
        String::from_utf8_lossy(&file.content).into_owned()
    }

    fn question(end: &StepEnd) -> String {
        match verdict(end) {
            Verdict::Question { question, .. } => question.clone(),
            other => panic!("expected a question, found {other:?}"),
        }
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
        assert_eq!(verdict(&end), &Verdict::Passed);
        assert_eq!(publisher.pushed, [("factory/w1".into(), COMMIT.into())]);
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
            assert_eq!(verdict(&end), &Verdict::Passed);
        }
        assert_eq!(hosting.opened.borrow().len(), 1);
        assert_eq!(publisher.pushed.len(), 2);
    }

    #[test]
    fn open_pull_request_on_a_merged_pull_request_passes_without_a_push() {
        let hosting = FakeHosting {
            existing: RefCell::new(Some(with(PullState::Merged))),
            ..FakeHosting::default()
        };
        let mut publisher = FakePublisher::default();
        let end = run(
            &hosting,
            &mut publisher,
            &mut FakeClock::default(),
            &request(Operation::OpenPullRequest, Some("Title\n")),
        );
        assert_eq!(verdict(&end), &Verdict::Passed);
        assert!(publisher.pushed.is_empty());
    }

    #[test]
    fn open_pull_request_without_a_description_does_not_pass() {
        let end = run(
            &FakeHosting::default(),
            &mut FakePublisher::default(),
            &mut FakeClock::default(),
            &request(Operation::OpenPullRequest, None),
        );
        assert!(matches!(verdict(&end), Verdict::NotPassed { .. }));
    }

    #[test]
    fn a_transient_push_failure_is_retried_and_a_refusal_asks_the_owner() {
        let hosting = FakeHosting::default();
        let mut publisher = FakePublisher {
            answers: VecDeque::from([
                Err(HostingError::Transient("network".into())),
                Err(HostingError::Transient("502".into())),
                Err(HostingError::Refused("protected branch".into())),
            ]),
            ..FakePublisher::default()
        };
        let mut clock = FakeClock::default();
        let end = run(
            &hosting,
            &mut publisher,
            &mut clock,
            &request(Operation::OpenPullRequest, Some("Title\n")),
        );
        assert_eq!(clock.sleeps, 2);
        assert!(question(&end).contains("protected branch"), "{end:?}");
        assert!(hosting.opened.borrow().is_empty());
    }

    #[test]
    fn a_refused_pull_request_asks_the_owner() {
        let hosting = FakeHosting {
            open_refusal: Some("422 base invalid".into()),
            ..FakeHosting::default()
        };
        let end = run(
            &hosting,
            &mut FakePublisher::default(),
            &mut FakeClock::default(),
            &request(Operation::OpenPullRequest, Some("Title\n")),
        );
        assert!(question(&end).contains("422 base invalid"));
    }

    fn waiting(polls: Vec<Result<(PullRequest, Checks), HostingError>>) -> (StepEnd, FakeClock) {
        let hosting = FakeHosting {
            existing: RefCell::new(Some(open(COMMIT))),
            polls: RefCell::new(polls.into()),
            ..FakeHosting::default()
        };
        let mut clock = FakeClock::default();
        let end = run(
            &hosting,
            &mut FakePublisher::default(),
            &mut clock,
            &request(Operation::WaitForChecks, None),
        );
        (end, clock)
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
        assert_eq!(verdict(&end), &Verdict::Passed);
        assert_eq!(clock.sleeps, 2);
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
                report: Some("checks/visit-2.md".into())
            }
        );
        assert!(file(&end, "checks/visit-2.md").contains("FAIL exists"));
    }

    #[test]
    fn a_conflict_does_not_pass_with_a_report() {
        let conflicting = PullRequest {
            conflicts: Some(true),
            ..open(COMMIT)
        };
        let (end, _) = waiting(vec![Ok((conflicting, Checks::Pending))]);
        assert!(file(&end, "checks/visit-2.md").contains("conflicts with its base branch main"));
    }

    #[test]
    fn a_pull_request_closed_by_hand_asks_the_owner() {
        let (end, _) = waiting(vec![Ok((with(PullState::Closed), Checks::Pending))]);
        assert!(question(&end).contains("closed without a merge"));
    }

    #[test]
    fn a_pull_request_merged_by_hand_passes_the_wait() {
        let (end, _) = waiting(vec![Ok((with(PullState::Merged), Checks::Pending))]);
        assert_eq!(verdict(&end), &Verdict::Passed);
    }

    #[test]
    fn checks_past_the_time_limit_ask_the_owner_without_using_a_round() {
        let (end, clock) = waiting(vec![Ok((open(COMMIT), Checks::Pending))]);
        assert!(question(&end).contains("no result within the limit of 60 s"));
        assert_eq!(clock.now, Duration::from_secs(60));
    }

    #[test]
    fn a_branch_moved_under_the_factory_asks_the_owner() {
        let (end, _) = waiting(vec![Ok((open("2222"), Checks::Pending))]);
        assert!(question(&end).contains("moved under the factory"));
    }

    #[test]
    fn transient_failures_of_the_hosting_are_retried_without_limit() {
        let mut polls = vec![Err(HostingError::Transient("502".into())); 20];
        polls.push(Ok((open(COMMIT), Checks::Green)));
        polls.push(Ok((open(COMMIT), Checks::Green)));
        let (end, clock) = waiting(polls);
        assert_eq!(verdict(&end), &Verdict::Passed);
        assert_eq!(clock.sleeps, 20);
    }

    #[test]
    fn a_repository_without_hosting_leaves_the_work_waiting() {
        let mut request = request(Operation::OpenPullRequest, Some("Title\n"));
        request.repositories[0].name = "mobile".into();
        let settings = settings();
        let outcome = Operations {
            hosting: &FakeHosting::default(),
            publisher: &mut FakePublisher::default(),
            clock: &mut FakeClock::default(),
            waiting: Waiting {
                interval: Duration::from_secs(1),
                limit: Duration::from_secs(1),
            },
            settings: &settings,
        }
        .run(Operation::OpenPullRequest, &request);
        assert_eq!(
            outcome.unwrap_err(),
            "the repository mobile has no hosting configured"
        );
    }

    #[test]
    fn cleanup_deletes_the_remote_branch_only_where_the_pull_request_was_merged() {
        let settings = settings();
        let request = request(Operation::WaitForChecks, None);
        for (state, deleted) in [(PullState::Merged, 1), (PullState::Open, 0)] {
            let hosting = FakeHosting {
                existing: RefCell::new(Some(with(state))),
                ..FakeHosting::default()
            };
            let problems = Operations {
                hosting: &hosting,
                publisher: &mut FakePublisher::default(),
                clock: &mut FakeClock::default(),
                waiting: Waiting {
                    interval: Duration::from_secs(1),
                    limit: Duration::from_secs(1),
                },
                settings: &settings,
            }
            .clean_up(&request.work, &request.repositories);
            assert!(problems.is_empty());
            assert_eq!(hosting.deleted.borrow().len(), deleted);
        }
    }
}
