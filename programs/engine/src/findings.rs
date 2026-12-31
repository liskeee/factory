// What is newer than a restored backup: what the executor holds and what the hosting shows of works, compared with the
// restored store. The owner is told of it and decides; nothing of it is touched, and the store does not hear of it.

use std::collections::BTreeSet;

use contracts::{escaped, utc};
use domain::{State, Work, work_number};
use workflow::{HeldWork, Machine, Published};

use crate::core::failure;

// Those who may hold something newer and have not answered yet: the executor, which has no address, or the repository at
// each address.
pub struct Look {
    // the last record in the backup, and its restore
    since: String,
    until: String,
    unanswered: Vec<Option<String>>,
}

// The look at the executor and the one at the hosting, apart since each waits in a way of its own; none where the store
// was not restored, or has a backup of its own since.
pub fn looks(state: &State) -> Option<[Look; 2]> {
    let (since, until) = state.gap?;
    let of_projects = state.projects.values();
    let of_projects = of_projects.flat_map(|project| &project.data.repositories);
    let of_works = state.works.iter().flat_map(|work| &work.repositories);
    let addresses = of_projects
        .map(|repository| &repository.address)
        .chain(of_works.map(|repository| &repository.address));
    let addresses: BTreeSet<_> = addresses.collect();
    let hosting = addresses.into_iter().cloned().map(Some).collect();
    Some([vec![None], hosting].map(|unanswered| Look {
        since: utc(since),
        until: utc(until),
        unanswered,
    }))
}

impl Look {
    // what is told before anyone was asked
    pub fn not_asked(&self) -> impl Iterator<Item = (Option<String>, Vec<String>)> {
        let asked = self.unanswered.iter();
        asked.map(|asked| {
            let nothing = Err("it was not asked yet".into());
            (asked.clone(), told(asked, nothing))
        })
    }

    // Asks everyone who has not answered, tells the findings about each at once, and gives whether all have answered now.
    // The state is read behind each answer, so that it knows whatever this engine began before it.
    pub fn ask(
        &mut self,
        machine: &impl Machine,
        state: impl Fn() -> Result<State, workflow::Refusal>,
        tell: impl Fn(Option<String>, Vec<String>),
    ) -> bool {
        let (since, until) = (&self.since, &self.until);
        let state = || state().map_err(|refusal| failure(refusal).description);
        self.unanswered.retain(|asked| {
            let answer = match asked {
                None => machine
                    .held_works()
                    .and_then(|works| Ok(held(&state()?, works))),
                Some(address) => machine
                    .published(address, since)
                    .map_err(|error| error.to_string())
                    .and_then(|found| Ok(published(&state()?, address, until, found))),
            };
            let failed = answer.is_err();
            tell(asked.clone(), told(asked, answer));
            failed
        });
        self.unanswered.is_empty()
    }
}

// The findings about one that was asked; no answer is one too.
fn told(asked: &Option<String>, answer: Result<Vec<String>, String>) -> Vec<String> {
    let findings = answer.unwrap_or_else(|reason| {
        let asked = asked.as_deref().map_or("the executor", name);
        vec![format!("what {asked} holds is not known: {reason}")]
    });
    // names on the hosting and what a program says reach the owner's terminal
    findings.iter().map(|finding| escaped(finding)).collect()
}

// a repository as the hosting names it
fn name(address: &str) -> &str {
    address.split_once(':').map_or(address, |(_, name)| name)
}

fn held(state: &State, mut works: Vec<HeldWork>) -> Vec<String> {
    works.sort_by_key(|held| work_number(&held.work));
    let found = |held: HeldWork| {
        let id = &held.work;
        work_number(id)?;
        let Some(work) = state.work(id) else {
            return Some(format!(
                "the executor holds files of {id}, a work the restored store does not know"
            ));
        };
        if held.filed_at.is_some_and(|time| time != work.filed_at) {
            return Some(format!(
                "the executor holds files of another {id} than that of the restored store"
            ));
        }
        let started = held.started.filter(|time| !work.sessions.contains(time))?;
        let started = utc(started);
        Some(format!(
            "the executor holds files of a session of {id} that began at {started}, which the restored store does not know"
        ))
    };
    works.into_iter().filter_map(found).collect()
}

fn published(state: &State, address: &str, until: &str, found: Published) -> Vec<String> {
    let repository = name(address);
    // the work of a branch `factory/<instance>/<work>`
    let id = |branch: &str| {
        let id = branch.splitn(3, '/').nth(2)?;
        work_number(id).map(|_| id.to_string())
    };
    let branch = |(branch, tip): (String, String)| {
        let id = id(&branch)?;
        let Some(work) = state.work(&id) else {
            return Some(format!(
                "{repository} has the branch {branch} of {id}, a work the restored store does not know"
            ));
        };
        // a collected child work may have ended with the commit that the work is still to take
        let mut children = state.children(&id);
        let known = knows(work, &tip) || children.any(|child| knows(child, &tip));
        (!known).then(|| {
            format!("{repository} has the branch {branch} at {tip}, a commit the restored store does not know")
        })
    };
    let branches = found.branches.into_iter().filter_map(branch);
    // shortcut: a pull request that a step opened just before the backup, and whose record is not in it, is older than the
    // backup and not told; look further back once an owner misses one
    let pulls = found.pull_requests.into_iter().filter(|pull| {
        let Some(id) = id(&pull.branch) else {
            return false;
        };
        let work = state.work(&id);
        let recorded = work.is_some_and(|work| records(work, address, pull.number));
        // this engine may have opened a later one, and records it in a moment
        !recorded && pull.opened.as_str() < until
    });
    let pulls = pulls.map(|pull| {
        format!(
            "{repository} has the pull request {} from {}, which the restored store does not know",
            pull.url, pull.branch
        )
    });
    branches.chain(pulls).collect()
}

fn records(work: &Work, address: &str, number: u64) -> bool {
    let repositories = work.repositories.iter();
    repositories
        .filter(|repository| repository.address == address)
        .filter_map(|repository| work.pull_requests.get(&repository.name))
        .any(|pull| pull.number == number)
}

// whether the store has the commit as one of the work, in whichever repository, since that may have a new address
fn knows(work: &Work, commit: &str) -> bool {
    let mut recorded = work.recorded_commits();
    work.starts.values().any(|known| known == commit)
        || recorded.any(|known| known.commit == commit)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::Mutex;

    use domain::{
        Event, ProjectData, ProjectRepository, RecordedCommit, RecordedPullRequest, StartReason,
        Verdict, WorkRepository,
    };
    use workflow::{HostingError, Learned, PublishedPullRequest, StepEnd, StepRequest, Stopper};

    use super::*;

    const API: &str = "github:owner/api";

    // A store that was restored at 20. In it w1 has the commits a and b, a session of 3 and the pull request #1, and w2
    // nothing but its filing. No project names the repository of the works any more.
    fn records() -> Vec<(u64, Event)> {
        let filed = |work: &str| {
            Event::WorkFiled {
            work: work.into(),
            project: "bookshop".into(),
            flow: "flow quick\nrounds 1\nsession Build class=standard\noperation open-pull-request\nconsent Approve back=Build\n".into(),
            harness: "stand-in".into(),
            checking_harness: None,
            earlier: None,
            repositories: vec![WorkRepository {
                name: "api".into(),
                writable: true,
                address: API.into(),
                base: "main".into(),
            }],
            toolchains: Vec::new(),
            child_flows: Vec::new(),
            parent: None,
        }
        };
        let commits = |commit: &str| {
            let (repository, commit) = ("api".into(), commit.into());
            vec![RecordedCommit { repository, commit }]
        };
        let ended = |step, commit: &str, pull_requests| Event::StepEnded {
            work: "w1".into(),
            step,
            verdict: Verdict::Passed { report: None },
            files: Vec::new(),
            removed: Vec::new(),
            commits: commits(commit),
            conflicts: Vec::new(),
            reviews: Vec::new(),
            pull_requests,
            usage: None,
        };
        let project = Event::ProjectSet(ProjectData {
            project: "bookshop".into(),
            repositories: vec![ProjectRepository {
                name: "web".into(),
                address: "github:owner/web".into(),
                base: "main".into(),
            }],
            ..Default::default()
        });
        let started = Event::SessionStarted {
            work: "w1".into(),
            step: 0,
            reason: StartReason::FirstRun,
            starts: commits("a"),
            merged: Vec::new(),
            heads: Vec::new(),
        };
        let opened = RecordedPullRequest {
            repository: "api".into(),
            number: 1,
            url: "https://hosting/1".into(),
            merged: false,
            green: None,
        };
        let restored = Event::Restored {
            at: 20,
            file: "/copy.tar".into(),
            last_work: 9,
        };
        vec![
            (1, project),
            (2, filed("w1")),
            (3, started),
            (4, ended(0, "b", Vec::new())),
            (5, ended(1, "c", vec![opened])),
            (6, filed("w2")),
            (25, restored),
        ]
    }

    fn folded(records: &[(u64, Event)]) -> State {
        let records = records.iter().zip(1..);
        State::fold(records.map(|((at, event), record)| (record, *at, event)))
    }

    // a machine on which each answer is played, and which keeps who was asked
    #[derive(Default)]
    struct Played {
        held: Mutex<Vec<Result<Vec<HeldWork>, String>>>,
        published: Mutex<Vec<Result<Published, HostingError>>>,
        asked: Mutex<Vec<String>>,
        // the store, and what it gets on record while the next one that is asked works on its answer
        records: Mutex<Vec<(u64, Event)>>,
        meanwhile: Mutex<Vec<(u64, Event)>>,
    }

    impl Played {
        fn state(&self) -> State {
            folded(&self.records.lock().unwrap())
        }

        fn answer<T>(&self, asked: String, answers: &Mutex<Vec<T>>) -> T {
            self.asked.lock().unwrap().push(asked);
            let mut records = self.records.lock().unwrap();
            records.append(&mut self.meanwhile.lock().unwrap());
            answers.lock().unwrap().remove(0)
        }
    }

    impl Machine for Played {
        fn run_step(
            &self,
            _: StepRequest,
            _: &mut dyn FnMut(&Learned) -> Result<StepRequest, String>,
        ) -> Result<StepEnd, String> {
            Err("this machine runs nothing".into())
        }

        fn stopper(&self) -> Stopper {
            std::sync::Arc::new(|_| {})
        }

        fn held_works(&self) -> Result<Vec<HeldWork>, String> {
            self.answer("the executor".into(), &self.held)
        }

        fn published(&self, address: &str, since: &str) -> Result<Published, HostingError> {
            self.answer(format!("{address} since {since}"), &self.published)
        }
    }

    #[test]
    fn a_look_asks_those_alone_again_that_did_not_answer_and_knows_what_was_recorded_meanwhile() {
        let machine = Played {
            records: records().into(),
            ..Played::default()
        };
        let [mut executor, mut hosting] = looks(&machine.state()).unwrap();
        let not_known =
            |asked: &str, reason: &str| vec![format!("what {asked} holds is not known: {reason}")];
        let not_yet = "it was not asked yet";
        let [api, web] = [API, "github:owner/web"].map(|address| Some(address.to_string()));
        let unasked = executor.not_asked().chain(hosting.not_asked());
        assert_eq!(
            unasked.collect::<Vec<_>>(),
            [
                (None, not_known("the executor", not_yet)),
                (api.clone(), not_known("owner/api", not_yet)),
                (web.clone(), not_known("owner/web", not_yet)),
            ]
        );

        let told = RefCell::new(Vec::new());
        let ask = |look: &mut Look| {
            let state = || Ok(machine.state());
            let all = look.ask(&machine, state, |asked, findings| {
                told.borrow_mut().push((asked, findings))
            });
            (all, told.take())
        };
        // w3 is filed and w2 begins at s while they are asked
        let mut filed = records()[5].clone();
        if let Event::WorkFiled { work, .. } = &mut filed.1 {
            *work = "w3".into();
        }
        let mut started = records()[2].clone();
        if let Event::SessionStarted { work, starts, .. } = &mut started.1 {
            (*work, starts[0].commit) = ("w2".into(), "s".into());
        }
        let held = HeldWork {
            work: "w3".into(),
            filed_at: None,
            started: None,
        };
        *machine.held.lock().unwrap() = vec![Err("no\u{1b}[2J".into()), Ok(vec![held])];
        let failed = not_known("the executor", "no\\u{1b}[2J");
        assert_eq!(ask(&mut executor), (false, vec![(None, failed)]));
        machine.meanwhile.lock().unwrap().push(filed);
        assert_eq!(ask(&mut executor), (true, vec![(None, Vec::new())]));

        let begun = Published {
            branches: vec![("factory/main/w2".into(), "s".into())],
            pull_requests: Vec::new(),
        };
        let spent = Err(HostingError::Spent { resets_at: 99 });
        *machine.published.lock().unwrap() = vec![spent, Ok(Published::default()), Ok(begun)];
        let spent = not_known("owner/api", "the request budget of the hosting is spent");
        let first = vec![(api.clone(), spent), (web, Vec::new())];
        assert_eq!(ask(&mut hosting), (false, first));
        machine.meanwhile.lock().unwrap().push(started);
        assert_eq!(ask(&mut hosting), (true, vec![(api, Vec::new())]));
        let [api, web] =
            ["api", "web"].map(|name| format!("github:owner/{name} since 1970-01-01T00:00:06Z"));
        assert_eq!(
            *machine.asked.lock().unwrap(),
            ["the executor", "the executor", &api, &web, &api]
        );

        let backup = (30, Event::BackupMade { at: utc(29) });
        machine.records.lock().unwrap().push(backup);
        assert!(looks(&machine.state()).is_none());
    }

    #[test]
    fn what_the_restored_store_knows_is_no_finding() {
        let state = folded(&records());
        let work = |work: &str, filed_at, started| HeldWork {
            work: work.into(),
            filed_at,
            started,
        };
        let found = held(
            &state,
            vec![
                work("w10", None, None),
                work("w1", Some(2), Some(3)),
                work("w2", None, None),
                work("w9", Some(12), Some(13)),
                work("notes", None, None),
            ],
        );
        let unknown = |id| {
            format!("the executor holds files of {id}, a work the restored store does not know")
        };
        assert_eq!(found, ["w9", "w10"].map(unknown));
        assert_eq!(
            held(
                &state,
                vec![
                    work("w1", Some(2), Some(13)),
                    work("w2", Some(12), Some(13))
                ]
            ),
            [
                "the executor holds files of a session of w1 that began at 1970-01-01T00:00:13Z, which the restored store does not know",
                "the executor holds files of another w2 than that of the restored store"
            ]
        );

        let branches = |work: &str, tips: &[&str]| {
            let named = tips
                .iter()
                .map(|tip| (format!("factory/main/{work}"), tip.to_string()));
            named.collect::<Vec<_>>()
        };
        let pull = |number: u64, branch: &str, opened: u64| PublishedPullRequest {
            branch: format!("factory/main/{branch}"),
            number,
            url: format!("https://hosting/{number}"),
            opened: utc(opened),
        };
        let at = |address, branches, pull_requests| {
            let found = Published {
                branches,
                pull_requests,
            };
            published(&state, address, &utc(20), found)
        };
        let found = |branches, pull_requests| at(API, branches, pull_requests);
        // the start and the commit of each step, also where the repository has moved to another address since
        let known = branches("w1", &["a", "b", "c"]);
        assert_eq!(at("github:new/api", known.clone(), Vec::new()), [""; 0]);
        let of_no_work = branches("notes", &["f"]);
        let later = [pull(1, "w1", 7), pull(4, "w1", 20), pull(5, "notes", 7)];
        assert_eq!(found([known, of_no_work].concat(), later.into()), [""; 0]);
        assert_eq!(
            found(
                [branches("w1", &["d"]), branches("w2", &["a"])].concat(),
                vec![pull(2, "w1", 7), pull(1, "w2", 7)]
            ),
            [
                "owner/api has the branch factory/main/w1 at d, a commit the restored store does not know",
                "owner/api has the branch factory/main/w2 at a, a commit the restored store does not know",
                "owner/api has the pull request https://hosting/2 from factory/main/w1, which the restored store does not know",
                "owner/api has the pull request https://hosting/1 from factory/main/w2, which the restored store does not know",
            ]
        );
    }

    #[test]
    fn a_commit_that_a_work_collected_from_a_child_work_is_no_finding() {
        let filed = |work: &str, flow: &str, more: &str| {
            format!(
                r#"{{"event":"work-filed","work":"{work}","project":"bookshop","flow":"{flow}","harness":"stand-in","checking_harness":null,"earlier":null,"repositories":[{{"name":"api","writable":true,"address":"{API}","base":"main"}}],"toolchains":[]{more}}}"#
            )
        };
        let commits = |commit: &str| format!(r#"[{{"repository":"api","commit":"{commit}"}}]"#);
        let ended = |work: &str, verdict: &str, commit: &str| {
            format!(
                r#"{{"event":"step-ended","work":"{work}","step":0,"verdict":{verdict},"files":[],"commits":{}}}"#,
                commits(commit)
            )
        };
        let took = |child: &str, commit: &str| {
            format!(
                r#"{{"event":"child-collected","work":"w1","child":"{child}","commits":{}}}"#,
                commits(commit)
            )
        };
        let cut = "flow cut\\nrounds 1\\nsession Cut class=fast\\n";
        let child = |work: &str| filed(work, cut, r#","parent":"w1""#);
        let lists =
            r#"{"verdict":"child-works","children":[{"request":"One."},{"request":"Two."}]}"#;
        let passed = r#"{"verdict":"passed","report":null}"#;
        let events = [
            r#"{"event":"project-set","project":"bookshop","repositories":[],"forbidden":[],"toolchains":[],"host_tools":[],"harness":null,"checking_harness":null,"default_flow":null}"#.into(),
            filed(
                "w1",
                "flow audit\\nrounds 1\\nsession Audit class=fast collected=cut\\n",
                &format!(r#","child_flows":["{cut}"]"#),
            ),
            ended("w1", lists, "a"),
            child("w2"),
            ended("w2", passed, "b"),
            took("w2", "b"),
            child("w3"),
            ended("w3", passed, "c"),
            took("w3", "c"),
        ];
        let events = events.map(|event| serde_json::from_str::<Event>(&event).unwrap());
        let events = events.map(|event| (1, event));
        let state = folded(&events);
        assert_eq!(state.fault, None);
        let branches = |work: &str, tips: &[&str]| {
            let named = tips.iter();
            let named = named.map(|tip| (format!("factory/main/{work}"), tip.to_string()));
            named.collect::<Vec<_>>()
        };
        let found = Published {
            branches: [
                branches("w1", &["a", "b", "c", "d"]),
                // where a collected child work started
                branches("w3", &["b"]),
            ]
            .concat(),
            pull_requests: Vec::new(),
        };
        assert_eq!(
            published(&state, API, &utc(20), found),
            [
                "owner/api has the branch factory/main/w1 at d, a commit the restored store does not know"
            ]
        );
        // a backup that holds the end of a child work and not yet its collection has the commit with the child work
        let state = folded(&events[..5]);
        let found = Published {
            branches: branches("w1", &["b", "c"]),
            pull_requests: Vec::new(),
        };
        assert_eq!(
            published(&state, API, &utc(20), found),
            [
                "owner/api has the branch factory/main/w1 at c, a commit the restored store does not know"
            ]
        );
    }
}
