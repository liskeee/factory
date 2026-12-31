use std::collections::BTreeSet;

use crate::event::Verdict;
use crate::state::{Command, Entry, Session, StartReason, State, Status, Work};

// the usual cost of a flow counts this many of its last works, and says nothing below the least
pub const COST_WORKS: usize = 20;
pub const COST_LEAST_WORKS: usize = 3;

// The tokens and the time of a work; tokens only of the sessions whose usage is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkUsage {
    pub tokens: u64,
    pub unknown_sessions: usize,
    // the part of `tokens` spent on sessions that were not a first run
    pub repeated_tokens: u64,
    pub session_seconds: u64,
    pub work_seconds: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub rounds_back: u64,
    pub consents_not_passed: u64,
    pub red_checks: u64,
    pub merged_without_fix: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spread {
    pub median: u64,
    pub min: u64,
    pub max: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cost {
    // `None` where no work behind the figures has a known usage
    pub tokens: Option<Spread>,
    pub unknown_works: usize,
    pub session_seconds: Spread,
    pub work_seconds: Spread,
    pub rounds_back: Spread,
    pub consents_not_passed: Spread,
    pub red_checks: Spread,
    pub merged_without_fix: Spread,
    pub context_at_start: Option<Spread>,
    pub unknown_sessions: usize,
}

impl Work {
    pub fn sessions(&self) -> impl Iterator<Item = &Session> {
        self.history.iter().filter_map(|entry| match entry {
            Entry::Step(run) => run.session.as_ref(),
            Entry::Unfinished { session, .. } => session.as_ref(),
            _ => None,
        })
    }

    // `now` counts the work time of a work that has not ended
    pub fn usage(&self, now: u64) -> WorkUsage {
        let mut usage = WorkUsage {
            tokens: 0,
            unknown_sessions: 0,
            repeated_tokens: 0,
            session_seconds: 0,
            work_seconds: if self.status.is_ended() {
                self.last_at
            } else {
                now
            }
            .saturating_sub(self.filed_at),
        };
        for session in self.sessions() {
            usage.session_seconds += session.seconds;
            match session.usage.tokens {
                None => usage.unknown_sessions += 1,
                Some(tokens) => {
                    usage.tokens = usage.tokens.saturating_add(tokens);
                    if session.reason != StartReason::FirstRun {
                        usage.repeated_tokens = usage.repeated_tokens.saturating_add(tokens);
                    }
                }
            }
        }
        usage
    }

    pub fn outcome(&self) -> Outcome {
        let consents_not_passed = self
            .history
            .iter()
            .filter(|entry| matches!(entry, Entry::Consent { passed: false, .. }))
            .count();
        Outcome {
            rounds_back: self.rounds_used.into(),
            consents_not_passed: consents_not_passed as u64,
            red_checks: self.red_checks.into(),
            merged_without_fix: self.merged_without_fix(),
        }
    }

    // The pull requests the factory saw merged, where nothing went back after the first one opened:
    // no step not passed, no consent not passed and no `back`.
    fn merged_without_fix(&self) -> u64 {
        let passed = |entry: &Entry, steps: &[&str]| matches!(entry, Entry::Step(run) if matches!(run.verdict, Verdict::Passed { .. }) && steps.contains(&run.step.as_str()));
        let merged = self
            .history
            .iter()
            .any(|entry| passed(entry, &["merge", "wait-for-merge"]));
        let Some(opened) = self
            .history
            .iter()
            .position(|entry| passed(entry, &["open-pull-request"]))
        else {
            return 0;
        };
        let fixed = self.history[opened..].iter().any(|entry| match entry {
            Entry::Step(run) => matches!(run.verdict, Verdict::NotPassed { .. }),
            Entry::Consent { passed, .. } => !passed,
            Entry::Command { command, .. } => *command == Command::Back,
            _ => false,
        });
        // a repository in which the work took in a moved base and committed nothing has none
        match merged && !fixed {
            true => self.pull_requests.len() as u64,
            false => 0,
        }
    }
}

impl State {
    // the known tokens of a parent and of its child works, and `None` for a work that has none
    pub fn tokens_with_children(&self, work: &Work) -> Option<u64> {
        // the times of a usage do not count here
        let tokens = |work: &Work| work.usage(0).tokens;
        let children = self.children(&work.id).map(tokens);
        let children = children.reduce(u64::saturating_add)?;
        Some(children.saturating_add(tokens(work)))
    }

    // The works behind the usual cost of a flow for one project and one harness, and the cost from three of them. Each
    // harness counts tokens its own way, so a work counts only where its sessions ran on the harnesses that those of a
    // work filed now would run on.
    pub fn usual_cost(&self, project: &str, harness: &str, flow: &str) -> (usize, Option<Cost>) {
        let checks = self
            .flow(project, flow)
            .is_some_and(|defined| defined.flow.steps.iter().any(|step| step.is_checking()));
        let checking = self
            .projects
            .get(project)
            .and_then(|project| project.data.checking_harness.as_deref())
            .filter(|_| checks)
            .unwrap_or(harness);
        let runs_on = BTreeSet::from([harness, checking]);
        let mut walked: Vec<&Work> = self
            .works
            .iter()
            .filter(|work| {
                let ran_on = work.sessions().map(|session| session.harness.as_str());
                work.status == Status::Ended { by_owner: false }
                    && work.project == project
                    && work.harness == harness
                    && work.flow.name == flow
                    // its own harness may have run no session, as in a flow of operations alone
                    && ran_on.chain([harness]).collect::<BTreeSet<_>>() == runs_on
            })
            .collect();
        walked.sort_by_key(|work| work.last_at);
        let works = &walked[walked.len().saturating_sub(COST_WORKS)..];
        if works.len() < COST_LEAST_WORKS {
            return (works.len(), None);
        }
        let usages: Vec<WorkUsage> = works.iter().map(|work| work.usage(0)).collect();
        let outcomes: Vec<Outcome> = works.iter().map(|work| work.outcome()).collect();
        let of = |figure: &dyn Fn(&Outcome) -> u64| {
            spread(outcomes.iter().map(figure).collect()).unwrap_or(ZERO)
        };
        // a figure of single sessions, unlike the total of a work, so those on the checking harness stay out
        let contexts: Vec<Option<u64>> = works
            .iter()
            .flat_map(|work| work.sessions())
            .filter(|session| session.harness == harness)
            .map(|session| session.usage.context_at_start)
            .collect();
        let cost = Cost {
            tokens: spread(
                usages
                    .iter()
                    .filter(|usage| usage.unknown_sessions == 0)
                    .map(|usage| usage.tokens)
                    .collect(),
            ),
            unknown_works: usages
                .iter()
                .filter(|usage| usage.unknown_sessions > 0)
                .count(),
            session_seconds: spread(usages.iter().map(|usage| usage.session_seconds).collect())
                .unwrap_or(ZERO),
            work_seconds: spread(usages.iter().map(|usage| usage.work_seconds).collect())
                .unwrap_or(ZERO),
            rounds_back: of(&|outcome| outcome.rounds_back),
            consents_not_passed: of(&|outcome| outcome.consents_not_passed),
            red_checks: of(&|outcome| outcome.red_checks),
            merged_without_fix: of(&|outcome| outcome.merged_without_fix),
            context_at_start: spread(contexts.iter().flatten().copied().collect()),
            unknown_sessions: contexts.iter().filter(|context| context.is_none()).count(),
        };
        (works.len(), Some(cost))
    }
}

const ZERO: Spread = Spread {
    median: 0,
    min: 0,
    max: 0,
};

// the median of an even count is the mean of the two middle values, rounded down
fn spread(mut values: Vec<u64>) -> Option<Spread> {
    values.sort_unstable();
    let (min, max) = (*values.first()?, *values.last()?);
    let middle = values.len() / 2;
    let median = if values.len().is_multiple_of(2) {
        let (low, high) = (values[middle - 1], values[middle]);
        (low & high) + ((low ^ high) >> 1)
    } else {
        values[middle]
    };
    Some(Spread { median, min, max })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Event, ProjectData, RecordedPullRequest, Usage};

    const FLOW: &str = "flow build\nrounds 2\nsession Build class=standard\nsession Review class=strong back=Build\n";

    // a work filed at `at` whose Build starts fresh once and Review runs once, each session 10 s long
    fn work(id: &str, at: u64, tokens: [Option<u64>; 3]) -> Vec<(u64, Event)> {
        let w = || id.to_string();
        let usage = |tokens: Option<u64>| {
            Some(Usage {
                model: Some("model".into()),
                harness_version: None,
                tokens,
                context_at_start: tokens.map(|tokens| tokens / 10),
                limits: Vec::new(),
            })
        };
        let start = |step, reason| Event::SessionStarted {
            work: w(),
            step,
            reason,
            starts: Vec::new(),
            merged: Vec::new(),
            heads: Vec::new(),
        };
        let end = |step, verdict, tokens| Event::StepEnded {
            work: w(),
            step,
            verdict,
            files: Vec::new(),
            removed: Vec::new(),
            commits: Vec::new(),
            conflicts: Vec::new(),
            reviews: Vec::new(),
            pull_requests: Vec::new(),
            usage: usage(tokens),
        };
        vec![
            (
                at,
                Event::WorkFiled {
                    work: w(),
                    project: "shop".into(),
                    flow: FLOW.into(),
                    harness: "claude-code".into(),
                    checking_harness: None,
                    earlier: None,
                    repositories: Vec::new(),
                    toolchains: Vec::new(),
                    child_flows: Vec::new(),
                    parent: None,
                },
            ),
            (at + 5, start(0, StartReason::FirstRun)),
            (
                at + 15,
                Event::StepUnfinished {
                    work: w(),
                    step: 0,
                    reason: "no result file".into(),
                    known: true,
                    usage: usage(tokens[0]),
                    stop: None,
                    cause: None,
                    lost: false,
                },
            ),
            (at + 20, start(0, StartReason::FreshStart)),
            (at + 30, end(0, Verdict::Passed { report: None }, tokens[1])),
            (at + 40, start(1, StartReason::FirstRun)),
            (at + 50, end(1, Verdict::Passed { report: None }, tokens[2])),
        ]
    }

    fn fold(records: &[(u64, Event)]) -> State {
        let project = Event::ProjectSet(ProjectData {
            project: "shop".into(),
            ..ProjectData::default()
        });
        let records = records.iter().enumerate();
        let records = records.map(|(i, (at, event))| (i as u64, *at, event));
        State::fold([(0, 0, &project)].into_iter().chain(records))
    }

    #[test]
    fn a_work_counts_its_tokens_its_repeated_sessions_and_both_times() {
        let mut records = work("w1", 100, [Some(30), Some(50), Some(70)]);
        records.truncate(5);
        let state = fold(&records);
        let usage = state.works[0].usage(200);
        assert_eq!(usage.tokens, 80);
        assert_eq!(usage.repeated_tokens, 50);
        assert_eq!(usage.session_seconds, 20);
        assert_eq!(
            usage.work_seconds, 100,
            "a work that has not ended runs until now"
        );

        let state = fold(&work("w1", 100, [Some(30), None, Some(70)]));
        let ended = &state.works[0];
        assert!(ended.status.is_ended());
        let usage = ended.usage(10_000);
        assert_eq!((usage.tokens, usage.unknown_sessions), (100, 1));
        assert_eq!(usage.session_seconds, 30);
        assert_eq!(usage.work_seconds, 50, "an ended work stops counting");
        let session = ended.sessions().next().unwrap();
        assert_eq!(session.class, "standard");
        assert_eq!(session.harness, "claude-code");
        assert_eq!(session.usage.context_at_start, Some(3));
    }

    // w1 lists two child works of the flow `build` in one session of 1000 tokens, and w2 and w3 walk them
    fn family(tokens: [[Option<u64>; 3]; 2]) -> Vec<(u64, Event)> {
        let entry = crate::event::ListedWork {
            request: "Build it.".into(),
            repositories: Vec::new(),
        };
        let lists = Verdict::ChildWorks {
            children: vec![entry; 2],
        };
        let mut records = work("w1", 0, [None, Some(1000), None]);
        // its filing, the one start and the end of its session
        records.drain(5..);
        records.drain(2..4);
        if let Event::WorkFiled { flow, .. } = &mut records[0].1 {
            *flow = "flow audit\nrounds 1\nsession Audit class=strong children=build\n".into();
        }
        if let Event::StepEnded { verdict, .. } = &mut records[2].1 {
            *verdict = lists;
        }
        for (id, tokens) in ["w2", "w3"].into_iter().zip(tokens) {
            let mut child = work(id, 100, tokens);
            if let Event::WorkFiled { parent, .. } = &mut child[0].1 {
                *parent = Some("w1".into());
            }
            records.extend(child);
        }
        records.push((200, Event::ChildrenEnded { work: "w1".into() }));
        records
    }

    #[test]
    fn a_parent_shows_the_known_tokens_of_its_child_works_with_its_own_in_a_number_apart() {
        let known = [Some(30), Some(50), Some(70)];
        let state = fold(&family([known, [None, Some(5), Some(7)]]));
        assert_eq!(state.fault, None);
        let with_children = |id: &str| state.tokens_with_children(state.work(id).unwrap());
        assert_eq!(with_children("w1"), Some(1000 + 150 + 12));
        assert_eq!(state.works[0].usage(0).tokens, 1000);
        assert_eq!([with_children("w2"), with_children("w3")], [None, None]);

        let most = [Some(u64::MAX), None, None];
        let state = fold(&family([most, known]));
        assert_eq!(state.tokens_with_children(&state.works[0]), Some(u64::MAX));
    }

    #[test]
    fn a_parent_counts_in_the_usual_cost_with_its_own_sessions_and_a_child_work_for_its_own_flow() {
        let known = [Some(30), Some(50), Some(70)];
        let mut records = family([known, known]);
        records.extend(work("w4", 300, known));
        let state = fold(&records);
        assert_eq!(state.fault, None);
        assert_eq!(state.usual_cost("shop", "claude-code", "audit"), (1, None));
        let (works, cost) = state.usual_cost("shop", "claude-code", "build");
        let tokens = Spread {
            median: 150,
            min: 150,
            max: 150,
        };
        assert_eq!((works, cost.unwrap().tokens), (3, Some(tokens)));
    }

    #[test]
    fn a_session_started_after_a_limit_counts_among_the_repeated_ones() {
        let mut records = work("w1", 100, [Some(30), Some(50), Some(70)]);
        if let Event::SessionStarted { reason, .. } = &mut records[3].1 {
            *reason = StartReason::AfterLimit;
        }
        assert_eq!(fold(&records).works[0].usage(0).repeated_tokens, 50);
    }

    #[test]
    fn the_tokens_of_a_work_stop_at_the_top_of_the_range_a_session_reports_in() {
        // the sum an adapter makes of one session stops there too
        let mut records = work("w1", 100, [Some(u64::MAX), Some(u64::MAX), Some(1)]);
        // Build starts fresh a second time
        let again = records[2..4].to_vec();
        records.splice(4..4, again);
        let usage = fold(&records).works[0].usage(0);
        assert_eq!((usage.tokens, usage.repeated_tokens), (u64::MAX, u64::MAX));
    }

    #[test]
    fn a_merged_pull_request_counts_without_a_fix_only_with_no_way_back_after_it_opened() {
        const HOSTED: &str = "flow hosted\nrounds 3\nsession Build class=standard\noperation open-pull-request back=Build\noperation wait-for-checks back=Build\nconsent Approve back=Build\noperation wait-for-merge\n";
        let recorded = |repository: &str, commit: &str| crate::event::RecordedCommit {
            repository: repository.into(),
            commit: commit.into(),
        };
        let end = |step, passed: bool| Event::StepEnded {
            work: "w1".into(),
            step,
            verdict: match passed {
                true => Verdict::Passed { report: None },
                false => Verdict::NotPassed {
                    report: "steps/report.md".into(),
                },
            },
            files: Vec::new(),
            removed: Vec::new(),
            // Build commits in api alone: docs keeps its start commit and web takes in the moved base, so neither gets a
            // pull request
            commits: match step {
                0 => vec![
                    recorded("api", "built"),
                    recorded("docs", "base"),
                    recorded("web", "moved"),
                ],
                _ => Vec::new(),
            },
            conflicts: Vec::new(),
            reviews: Vec::new(),
            pull_requests: match (step, passed) {
                (1, true) => vec![RecordedPullRequest {
                    repository: "api".into(),
                    number: 7,
                    url: "https://hosting/api/pull/7".into(),
                    merged: false,
                    green: None,
                }],
                _ => Vec::new(),
            },
            usage: None,
        };
        let consent = |passed| Event::ConsentGiven {
            work: "w1".into(),
            step: 3,
            passed,
            remark: None,
            struck: Vec::new(),
        };
        let merged = |events: Vec<Event>| {
            let mut records = vec![
                (
                    0,
                    Event::WorkFiled {
                        work: "w1".into(),
                        project: "shop".into(),
                        flow: HOSTED.into(),
                        harness: "claude-code".into(),
                        checking_harness: None,
                        earlier: None,
                        repositories: Vec::new(),
                        toolchains: Vec::new(),
                        child_flows: Vec::new(),
                        parent: None,
                    },
                ),
                (
                    0,
                    Event::SessionStarted {
                        work: "w1".into(),
                        step: 0,
                        reason: StartReason::FirstRun,
                        starts: ["api", "docs", "web"]
                            .map(|name| recorded(name, "base"))
                            .into(),
                        merged: Vec::new(),
                        heads: Vec::new(),
                    },
                ),
            ];
            records.extend(events.into_iter().map(|event| (0, event)));
            fold(&records).works[0].outcome().merged_without_fix
        };
        let opened = || vec![end(0, true), end(1, true), end(2, true)];
        let merging = || vec![consent(true), end(4, true)];

        assert_eq!(merged([opened(), merging()].concat()), 1);
        let unmerged = [opened(), vec![consent(true)]].concat();
        assert_eq!(merged(unmerged), 0, "the pull request is not merged yet");
        let back_before = [vec![end(0, true), end(1, false)], opened(), merging()].concat();
        assert_eq!(merged(back_before), 1, "Build fixed no pull request yet");
        let red = [opened(), vec![end(2, false)], opened(), merging()].concat();
        assert_eq!(merged(red), 0, "red checks were fixed");
        let refused = [opened(), vec![consent(false)], opened(), merging()].concat();
        assert_eq!(merged(refused), 0, "the owner's remark was fixed");
    }

    #[test]
    fn the_usual_cost_needs_three_walked_works_and_keeps_unknown_tokens_out_of_the_median() {
        let mut records = work("w1", 0, [Some(10), Some(10), Some(10)]);
        records.extend(work("w2", 100, [Some(100), Some(100), Some(100)]));
        let state = fold(&records);
        assert_eq!(state.usual_cost("shop", "claude-code", "build"), (2, None));
        assert_eq!(state.usual_cost("shop", "codex", "build"), (0, None));

        records.extend(work("w3", 200, [Some(1000), None, Some(1000)]));
        records.extend(work("w4", 300, [Some(40), Some(40), Some(40)]));
        let (works, cost) = fold(&records).usual_cost("shop", "claude-code", "build");
        let cost = cost.unwrap();
        assert_eq!(works, 4);
        assert_eq!(
            cost.tokens,
            Some(Spread {
                median: 120,
                min: 30,
                max: 300
            })
        );
        assert_eq!(cost.unknown_works, 1);
        assert_eq!(cost.work_seconds.median, 50);
        assert_eq!(cost.rounds_back.max, 0);
        assert_eq!(cost.unknown_sessions, 1);
        assert_eq!(cost.context_at_start.unwrap().max, 100);
    }

    #[test]
    fn the_usual_cost_counts_the_last_twenty_works_that_walked_the_flow() {
        let mut records = Vec::new();
        for n in 0..25 {
            records.extend(work(&format!("w{n}"), n * 100, [Some(n); 3]));
        }
        let (works, cost) = fold(&records).usual_cost("shop", "claude-code", "build");
        assert_eq!(works, 20);
        assert_eq!(cost.unwrap().tokens.unwrap().min, 15);
    }

    // three works from `w<first>` on, each filed with this flow and this checking harness
    fn three(
        first: u64,
        text: &str,
        checking: Option<&str>,
        tokens: [Option<u64>; 3],
    ) -> Vec<(u64, Event)> {
        let mut records = Vec::new();
        for n in first..first + 3 {
            let mut filed = work(&format!("w{n}"), n * 100, tokens);
            if let Event::WorkFiled {
                flow,
                checking_harness,
                ..
            } = &mut filed[0].1
            {
                *flow = text.into();
                *checking_harness = checking.map(str::to_string);
            }
            records.extend(filed);
        }
        records
    }

    // the usual cost of `build` on claude-code once the owner's flow stands as this text and the project names codex as
    // its active harness and this checking one
    fn cost_of(
        mut records: Vec<(u64, Event)>,
        stands: &str,
        checking: Option<&str>,
    ) -> (usize, Option<Cost>) {
        let flow = Event::FlowAdded {
            project: None,
            text: stands.into(),
        };
        let project = Event::ProjectSet(ProjectData {
            project: "shop".into(),
            harness: Some("codex".into()),
            checking_harness: checking.map(str::to_string),
            ..ProjectData::default()
        });
        records.extend([(1000, flow), (1000, project)]);
        fold(&records).usual_cost("shop", "claude-code", "build")
    }

    #[test]
    fn the_usual_cost_never_mixes_works_that_different_harnesses_checked() {
        // three works filed on the first flow with no checking harness, and then three on the second one with codex
        let costs = |filed: [&str; 2], stands: &str, checking: Option<&str>| {
            let first = three(0, filed[0], None, [Some(10); 3]);
            let second = three(3, filed[1], Some("codex"), [Some(100); 3]);
            let (works, cost) = cost_of([first, second].concat(), stands, checking);
            let tokens = cost.and_then(|cost| cost.tokens);
            (works, tokens.map(|tokens| (tokens.min, tokens.max)))
        };
        let (checked, plain) = (FLOW, &FLOW.replace(" back=Build", "")[..]);
        assert_eq!(costs([checked; 2], checked, None), (3, Some((30, 30))));
        assert_eq!(
            costs([checked; 2], checked, Some("codex")),
            (3, Some((300, 300))),
            "each work counts with its sessions on both harnesses"
        );
        assert_eq!(costs([checked; 2], checked, Some("opencode")), (0, None));
        assert_eq!(
            costs([checked; 2], checked, Some("claude-code")),
            (3, Some((30, 30))),
            "a work checked on its own harness ran on one harness, whether the project named it or none"
        );
        for named in [None, Some("codex"), Some("opencode")] {
            assert_eq!(
                costs([plain; 2], plain, named),
                (6, Some((30, 300))),
                "a flow with no checking step runs on one harness, whatever the project names"
            );
        }

        assert_eq!(
            costs([plain, checked], checked, Some("codex")),
            (3, Some((300, 300))),
            "the flow got its checking step after the first three works"
        );
        assert_eq!(
            costs([plain, checked], plain, Some("codex")),
            (3, Some((30, 30))),
            "the flow lost its checking step after the last three works"
        );
        assert_eq!(
            costs([plain; 2], checked, None),
            (6, Some((30, 300))),
            "a change to the flow alone clears no history"
        );
        let operations = "flow build\nrounds 2\noperation merge\noperation wait-for-merge\n";
        assert_eq!(
            costs([operations; 2], operations, Some("codex")),
            (6, Some((0, 0))),
            "a work with no session ran on no other harness"
        );

        let mut on_codex = three(0, checked, Some("codex"), [Some(10); 3]);
        for (_, event) in &mut on_codex {
            if let Event::WorkFiled { harness, .. } = event {
                *harness = "codex".into();
            }
        }
        assert_eq!(
            cost_of(on_codex, checked, Some("codex")),
            (0, None),
            "a work filed on the checking harness itself never ran on the one asked for"
        );
    }

    #[test]
    fn the_usual_cost_goes_by_the_projects_own_flow_and_not_by_the_owners_it_replaces() {
        let plain = &FLOW.replace(" back=Build", "")[..];
        for (owners, own) in [(plain, FLOW), (FLOW, plain)] {
            let mut records = three(0, own, Some("codex"), [Some(10); 3]);
            let added = Event::FlowAdded {
                project: Some("shop".into()),
                text: own.into(),
            };
            records.push((1000, added));
            assert_eq!(cost_of(records, owners, Some("codex")).0, 3, "{own}");
        }
    }

    #[test]
    fn a_work_the_owner_moved_counts_by_the_harnesses_its_sessions_ran_on() {
        let plain = FLOW.replace(" back=Build", "");
        // the Review of w3 asks on codex, and the owner moves the work to the flow whose Review checks nothing
        let mut moved = three(3, FLOW, Some("codex"), [Some(100); 3]);
        moved.truncate(7);
        let review = moved[5..].to_vec();
        if let Event::StepEnded { verdict, .. } = &mut moved[6].1 {
            *verdict = Verdict::Question {
                questions: Vec::new(),
            };
        }
        let change = Event::FlowChanged {
            work: "w3".into(),
            flow: plain.clone(),
            at: 1,
            child_flows: Vec::new(),
        };
        moved.push((350, change));
        moved.extend(review);
        for (stands, works, why) in [
            (&plain[..], 3, "the others ran on claude-code alone"),
            (FLOW, 4, "the others ran on codex too"),
        ] {
            let others = three(0, stands, Some("codex"), [Some(10); 3]);
            let records = [others, moved.clone()].concat();
            assert_eq!(cost_of(records, stands, Some("codex")).0, works, "{why}");
        }
    }

    #[test]
    fn a_work_whose_harness_the_owner_changed_after_a_session_counts_in_neither_usual_cost() {
        // the works behind the usual cost on each harness, once the owner moved w0 to codex ahead of its record `at`
        let works = |at: usize| {
            let mut records = three(0, FLOW, None, [Some(10); 3]);
            let change = Event::HarnessChanged {
                work: "w0".into(),
                harness: "codex".into(),
            };
            records.insert(at, (records[at].0, change));
            let state = fold(&records);
            ["claude-code", "codex"].map(|harness| state.usual_cost("shop", harness, "build").0)
        };
        assert_eq!(works(1), [2, 1], "every session of w0 ran on codex");
        assert_eq!(works(3), [2, 0], "its first session ran on claude-code");
    }

    #[test]
    fn the_usual_cost_shows_the_context_at_start_of_the_sessions_on_its_own_harness_alone() {
        for checked in [Some(10), None] {
            let works = three(0, FLOW, Some("codex"), [Some(300), Some(500), checked]);
            let cost = cost_of(works, FLOW, Some("codex")).1.unwrap();
            let context = cost.context_at_start.map(|c| (c.median, c.min, c.max));
            assert_eq!((context, cost.unknown_sessions), (Some((40, 30, 50)), 0));
        }
    }

    #[test]
    fn a_session_the_owner_ended_with_its_work_counts_for_the_work_and_in_no_usual_cost() {
        let mut records = three(0, FLOW, None, [Some(10); 3]);
        let usual = |records: &[_]| fold(records).usual_cost("shop", "claude-code", "build");
        let walked = usual(&records);
        assert_eq!(walked.0, 3);
        // the owner ends w3 at its first session, which takes 3 s more to end
        let mut stopped = work("w3", 300, [Some(900); 3]);
        stopped.truncate(3);
        stopped.insert(2, (312, Event::WorkEnded { work: "w3".into() }));
        records.extend(stopped);
        let usage = fold(&records).works[3].usage(10_000);
        assert_eq!((usage.tokens, usage.repeated_tokens), (900, 0));
        assert_eq!((usage.session_seconds, usage.work_seconds), (10, 12));
        assert_eq!(usual(&records), walked);
    }

    #[test]
    fn a_median_of_an_even_count_is_the_mean_of_the_middle_two() {
        assert_eq!(spread(vec![4, 1, 3, 2]).unwrap().median, 2);
        assert_eq!(spread(vec![u64::MAX, u64::MAX]).unwrap().median, u64::MAX);
        assert_eq!(spread(Vec::new()), None);
    }
}
