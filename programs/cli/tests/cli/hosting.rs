use std::fs;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::support::{Factory, Run, host_git, read};

const BUILD_FLOW: &str = "flow build
rounds 3
session Plan class=fast
session Build class=fast
session Review class=fast back=Build
operation open-pull-request
operation wait-for-checks back=Build
";

const PASSED: &str = r#"printf '{"verdict":"passed"}' > "$result""#;
const PLAN: &str = r#"printf -- '- [ ] add a greeting\n' > "$folder/steps/plan.md"
printf '{"verdict":"passed"}' > "$result""#;
const DESCRIPTION: &str = r#"mkdir -p "$folder/steps/pull-request"
printf '# Add a greeting\n\nAdds greeting-t25.md for the hosting proof.\n' > "$folder/steps/pull-request/tiny.md""#;

static SCENARIOS: AtomicU32 = AtomicU32::new(0);

struct Sandbox {
    slug: String,
    run: String,
    // short, since the socket of the mediator lies under the instance's state directory
    instance: String,
}

impl Sandbox {
    fn from_env(scenario: &str) -> Option<Sandbox> {
        let Some(slug) = std::env::var("FACTORY_HOSTING_SANDBOX")
            .ok()
            .filter(|slug| !slug.is_empty())
        else {
            eprintln!(
                "skipped: FACTORY_HOSTING_SANDBOX must name a scratch repository owner/name on GitHub that the gh login of this machine may push to"
            );
            return None;
        };
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        Some(Sandbox {
            slug,
            run: format!("t25-{seconds}-{scenario}"),
            // scenarios run side by side start in the same second
            instance: format!("t{seconds}{}", SCENARIOS.fetch_add(1, Ordering::Relaxed)),
        })
    }

    fn base(&self) -> String {
        format!("{}-base", self.run)
    }

    // every run is an instance of its own, so its branch meets no pull request of an earlier run
    fn branch(&self) -> String {
        self.branch_of("w1")
    }

    fn branch_of(&self, work: &str) -> String {
        format!("factory/{}/{work}", self.instance)
    }

    fn gh(&self, arguments: &[&str]) -> String {
        asked("gh", arguments).unwrap_or_else(|said| panic!("gh {arguments:?}: {said}"))
    }

    fn pull_requests(&self) -> Vec<String> {
        self.listed()
            .unwrap_or_else(|said| panic!("gh pr list: {said}"))
    }

    // the open pull requests of the run, or what gh said: the teardown must not panic
    fn listed(&self) -> Result<Vec<String>, String> {
        let listed = asked(
            "gh",
            &[
                "pr",
                "list",
                "--repo",
                &self.slug,
                "--state",
                "open",
                "--head",
                &self.branch(),
                "--json",
                "number",
                "--jq",
                ".[].number",
            ],
        )?;
        Ok(listed.lines().map(str::to_string).collect())
    }

    // the branches of the run on the hosting, or what git said: a failed listing is no empty one
    fn remote_branches(&self) -> Result<Vec<String>, String> {
        let listed = asked(
            "git",
            &[
                "-c",
                "credential.helper=",
                "-c",
                GH_HELPER,
                "ls-remote",
                "--heads",
                &format!("https://github.com/{}.git", self.slug),
            ],
        )?;
        Ok(listed
            .lines()
            .filter_map(|line| line.split_once("refs/heads/"))
            .map(|(_, branch)| branch.to_string())
            .filter(|branch| branch.contains(&self.run) || branch.starts_with(&self.branch_of("")))
            .collect())
    }
}

// what the program printed, or what it said when it failed
fn asked(program: &str, arguments: &[&str]) -> Result<String, String> {
    let output = Command::new(program)
        .args(arguments)
        .output()
        .map_err(|error| error.to_string())?;
    match output.status.success() {
        true => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        false => Err(String::from_utf8_lossy(&output.stderr).into_owned()),
    }
}

struct Run25 {
    factory: Factory,
    sandbox: Sandbox,
}

// A panic here during the unwind of a failed scenario would abort the test process and take the
// teardown of every other scenario with it.
impl Drop for Run25 {
    fn drop(&mut self) {
        for number in self.sandbox.listed().unwrap_or_default() {
            let _ = Command::new("gh")
                .args(["pr", "close", &number, "--repo", &self.sandbox.slug])
                .output();
        }
        for branch in self.sandbox.remote_branches().unwrap_or_default() {
            let _ = Command::new("gh")
                .args([
                    "api",
                    "--method",
                    "DELETE",
                    &format!("repos/{}/git/refs/heads/{branch}", self.sandbox.slug),
                ])
                .output();
        }
        let left = self.sandbox.remote_branches();
        let open = self.sandbox.listed();
        self.factory.attach(
            "teardown",
            &format!(
                "open pull requests of the run: {open:?}\nremote branches of the run: {left:?}"
            ),
        );
    }
}

const GH_HELPER: &str = "credential.helper=!gh auth git-credential";

// the directory where `gh` keeps the login of this machine, which the programs under test use
fn machine_login() -> String {
    let variable = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    variable("GH_CONFIG_DIR")
        .or_else(|| variable("XDG_CONFIG_HOME").map(|config| format!("{config}/gh")))
        .unwrap_or_else(|| format!("{}/.config/gh", variable("HOME").unwrap()))
}

fn start(scenario: &str, limit: &str, base: Option<&str>) -> Option<Run25> {
    let sandbox = Sandbox::from_env(scenario)?;
    let factory = Factory::start_instance(
        // short for the same reason as the name of the instance, also where the root stands in /var/tmp
        &format!("gh-{scenario}"),
        Some(&sandbox.instance),
        &[("GH_CONFIG_DIR", machine_login())],
        &[
            ("FACTORY_POLL_SECONDS", "10".into()),
            ("FACTORY_CHECKS_SECONDS", limit.into()),
            ("GH_CONFIG_DIR", machine_login()),
        ],
    )?;
    let run = Run25 { factory, sandbox };
    let factory = &run.factory;
    let slug = &run.sandbox.slug;
    let base_branch = base.map_or_else(|| run.sandbox.base(), str::to_string);
    factory.note(&format!(
        "Run {} against {slug}: the test makes the base branch {} from master and a working copy of its own to move it; the executor makes the mirror.",
        run.sandbox.run,
        run.sandbox.base()
    ));
    let clone = host_git(&factory.root)
        .args([
            "clone",
            "--quiet",
            "--config",
            "credential.helper=",
            "--config",
            GH_HELPER,
            "--branch",
            "master",
            &format!("https://github.com/{slug}.git"),
            "hand/tiny",
        ])
        .status()
        .unwrap();
    assert!(clone.success());
    factory.git(
        "hand/tiny",
        &[
            "push",
            "--quiet",
            "origin",
            &format!("master:refs/heads/{}", run.sandbox.base()),
        ],
    );
    factory.write("build.flow", BUILD_FLOW);
    factory.ok(&[
        "project",
        "add",
        "sandbox",
        "--repository",
        &format!("tiny=github:{slug}"),
        "--base",
        &base_branch,
    ]);
    factory.ok(&["flow", "add", "build.flow"]);
    Some(run)
}

fn scene(factory: &Factory, session: u32, script: &str) {
    factory.write(&format!("scenes/{session}.sh"), script);
}

fn file(factory: &Factory) -> Run {
    factory.run(&[
        "work",
        "file",
        "sandbox",
        "--flow",
        "build",
        "--harness",
        "stand-in",
        "--repository",
        "tiny",
        "--wait",
        "Add a greeting file.",
    ])
}

fn engine_lines(factory: &Factory, needle: &str) -> Vec<String> {
    read(&factory.path("factory-engine.log"))
        .lines()
        .filter(|line| line.contains(needle))
        .map(str::to_string)
        .collect()
}

fn logs(factory: &Factory) {
    factory.attach(
        "factory-engine log",
        &read(&factory.path("factory-engine.log")),
    );
    factory.attach(
        "factory-executor log",
        &read(&factory.path("factory-executor.log")),
    );
}

fn build(fail: bool) -> String {
    format!(
        r#"cd "$(repository tiny)"
printf 'Hello from the hosting proof.\n' > greeting-t25.md
{}
git add --all
git commit --quiet --message 'add a greeting'
{DESCRIPTION}
{PASSED}"#,
        if fail { "touch FAIL" } else { "" }
    )
}

#[test]
fn a_helper_that_the_git_of_a_scenario_asks_finds_the_login_of_this_machine() {
    let factory = Factory::without_programs("gh-login");
    // where `gh` looks for it, in the words of a helper of Git
    let place = r#"alias.place=!echo "${GH_CONFIG_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/gh}""#;
    let found = factory.git(".", &["-c", place, "place"]);
    assert_eq!(found.trim_end(), machine_login());
}

#[test]
fn red_checks_send_the_work_back_with_the_log_and_green_checks_end_it() {
    let Some(run) = start("red-green", "900", None) else {
        return;
    };
    let factory = &run.factory;
    scene(factory, 1, PLAN);
    scene(factory, 2, &build(true));
    scene(factory, 3, PASSED);
    scene(
        factory,
        4,
        &format!(
            r#"cp "$folder/factory/checks/tiny.md" "$scenes/4.checks"
cd "$(repository tiny)"
git rm --quiet FAIL
git commit --quiet --message 'remove FAIL'
{PASSED}"#
        ),
    );
    scene(factory, 5, PASSED);
    factory.note(
        "The owner files a build work; Build adds FAIL in round 1 and removes it in round 2.",
    );
    let started = Instant::now();
    let filed = file(factory);
    let seconds = started.elapsed().as_secs();
    let show = factory.ok(&["work", "show", "w1"]);
    factory.note(&format!("The filing returned after {seconds} s."));
    logs(factory);
    assert_eq!(filed.status, 0, "{}{}", filed.stdout, filed.stderr);
    assert!(show.contains("ended"), "{show}");
    let published = format!(
        "\nbranch: {}\npull request: tiny https://github.com/",
        run.sandbox.branch()
    );
    assert!(
        show.contains(&published) && show.contains(", checks green\n"),
        "{show}"
    );
    let checks = read(&factory.path("scenes/4.checks"));
    factory.attach("the report Build read in round 2", &checks);
    assert!(checks.contains("are red"), "{checks}");
    // the cleanup of a walked work runs after the waiting command returned
    let clones = factory.path(&format!("state/{}/works/w1", factory.directory()));
    let removed = (0..60).any(|_| {
        thread::sleep(Duration::from_secs(1));
        !clones.exists()
    });
    assert!(removed, "cleanup left the clones of the ended work");
    let pulls = factory.ok(&["work", "read", "w1", "factory/pull-requests.md"]);
    assert!(pulls.contains(&run.sandbox.branch()), "{pulls}");
    assert_eq!(run.sandbox.pull_requests().len(), 1);
}

#[test]
fn a_conflict_with_the_base_branch_uses_no_round_and_stops_the_work_when_it_returns() {
    let Some(run) = start("conflict", "900", None) else {
        return;
    };
    let factory = &run.factory;
    let base = run.sandbox.base();
    factory.git(
        "hand/tiny",
        &["checkout", "--quiet", "-b", "moved", "master"],
    );
    factory.write(
        "hand/tiny/README.md",
        "# software-factory-sandbox\nThe base branch moved under the work.\n",
    );
    factory.git(
        "hand/tiny",
        &["commit", "--quiet", "--all", "--message", "move the base"],
    );
    factory.note(
        "The base branch on the hosting moves while Plan runs, after the start commit was read.",
    );
    let hand = factory.path("hand/tiny");
    let scenes = factory.path("scenes");
    let moved = format!("moved:refs/heads/{base}");
    let returned = Arc::new(AtomicBool::new(false));
    let filing_returned = Arc::clone(&returned);
    // whether the base was moved under a running Plan
    let mover = thread::spawn(move || {
        while !scenes.join("plan-running").exists() {
            // the work stopped before Plan ran: the test fails with what the filing said
            if filing_returned.load(Ordering::SeqCst) {
                return false;
            }
            thread::sleep(Duration::from_millis(200));
        }
        let pushed = host_git(&hand)
            .args(["push", "--quiet", "origin", &moved])
            .status()
            .unwrap();
        fs::write(scenes.join("base-moved"), "").unwrap();
        pushed.success()
    });
    let conflicting = format!(
        r#"cd "$(repository tiny)"
printf '# software-factory-sandbox\nThe work changed this line too, in session %s.\n' "$(cat "$scenes/sessions")" > README.md
git commit --quiet --all --message 'change the readme'
{DESCRIPTION}
{PASSED}"#
    );
    scene(
        factory,
        1,
        &format!(
            r#"touch "$scenes/plan-running"
while [ ! -e "$scenes/base-moved" ]; do sleep 1; done
{PLAN}"#
        ),
    );
    scene(factory, 2, &conflicting);
    scene(factory, 3, PASSED);
    factory.note("Build comes back for the conflict and commits again without merging the base.");
    scene(
        factory,
        4,
        &format!(
            r#"cp "$folder/factory/conflicts/tiny.md" "$scenes/4.conflict"
{conflicting}"#
        ),
    );
    scene(factory, 5, PASSED);
    let filed = file(factory);
    returned.store(true, Ordering::SeqCst);
    let base_moved = mover.join().unwrap();
    let show = factory.ok(&["work", "show", "w1"]);
    logs(factory);
    assert_eq!(filed.status, 11, "{}{}", filed.stdout, filed.stderr);
    assert!(
        base_moved,
        "the base was not moved under Plan: {}{}",
        filed.stdout, filed.stderr
    );
    assert!(
        show.contains(&format!("the conflict with {base} in tiny returned")),
        "{show}"
    );
    assert!(show.contains("takes: retry, back, end"), "{show}");
    assert!(show.contains("rounds used: 0 of 3"), "{show}");
    let report = read(&factory.path("scenes/4.conflict"));
    factory.attach("the report Build read in its second visit", &report);
    assert!(
        report.contains(&format!("conflicts with its base branch {base}")),
        "{report}"
    );
}

#[test]
fn a_pull_request_closed_by_hand_stops_the_work_and_a_retry_opens_it_again() {
    let Some(run) = start("closed", "900", None) else {
        return;
    };
    let factory = &run.factory;
    scene(factory, 1, PLAN);
    scene(factory, 2, &build(false));
    scene(factory, 3, PASSED);
    let mut filing = factory.command(&[
        "work",
        "file",
        "sandbox",
        "--flow",
        "build",
        "--harness",
        "stand-in",
        "--repository",
        "tiny",
        "--wait",
        "Add a greeting file.",
    ]);
    let waiting = thread::spawn(move || filing.output().unwrap());
    let closed = (0..120).find_map(|_| {
        thread::sleep(Duration::from_secs(1));
        let open = run.sandbox.pull_requests();
        let number = open.first()?.clone();
        run.sandbox
            .gh(&["pr", "close", &number, "--repo", &run.sandbox.slug]);
        Some(number)
    });
    factory.note(&format!(
        "The test closed pull request {closed:?} by hand while the work waited for checks."
    ));
    let output = waiting.join().unwrap();
    let show = factory.ok(&["work", "show", "w1"]);
    let pending = factory.ok(&["pending"]);
    logs(factory);
    assert!(closed.is_some());
    assert_eq!(output.status.code(), Some(11));
    assert!(
        show.contains("the pull request of tiny was closed without a merge"),
        "{show}"
    );
    assert!(show.contains("takes: retry, back, end"), "{show}");
    assert!(pending.contains("factory work retry w1"), "{pending}");

    factory.note(
        "The owner retries: the factory opens the pull request again and waits for its checks.",
    );
    let retried = factory.run(&["work", "retry", "w1", "--wait"]);
    logs(factory);
    assert_eq!(retried.status, 0, "{}{}", retried.stdout, retried.stderr);
    assert!(
        retried.stdout.contains("status: ended"),
        "{}",
        retried.stdout
    );
    assert_eq!(run.sandbox.pull_requests(), [closed.unwrap()]);
}

#[test]
fn checks_past_the_time_limit_stop_the_work() {
    let Some(run) = start("limit", "15", None) else {
        return;
    };
    let factory = &run.factory;
    scene(factory, 1, PLAN);
    scene(factory, 2, &build(false));
    scene(factory, 3, PASSED);
    let filed = file(factory);
    let show = factory.ok(&["work", "show", "w1"]);
    logs(factory);
    assert_eq!(filed.status, 11, "{}{}", filed.stdout, filed.stderr);
    assert!(
        show.contains(
            "the checks gave no result: the checks of tiny did not end within the limit of 15 s"
        ),
        "{show}"
    );
    assert!(show.contains("takes: retry, back, pass, end"), "{show}");
    assert!(show.contains("rounds used: 0 of 3"), "{show}");
    assert!(!engine_lines(factory, "wait-for-checks visit 1").is_empty());
}

#[test]
fn a_refusal_by_the_hosting_stops_the_work_and_a_retry_runs_the_step_again() {
    let Some(run) = start("refusal", "900", Some("no-such-base-of-t25")) else {
        return;
    };
    let factory = &run.factory;
    scene(factory, 1, PLAN);
    scene(factory, 2, &build(false));
    scene(factory, 3, PASSED);
    let filed = file(factory);
    assert_eq!(filed.status, 11, "{}{}", filed.stdout, filed.stderr);
    factory.note("The owner retries; the mirror is refreshed again before Plan and the base is refused again.");
    let again = factory.run(&["work", "retry", "w1", "--wait"]);
    let show = factory.ok(&["work", "show", "w1"]);
    let mediator = factory.path(&format!(
        "state/{}/works/w1/session/run/mediator.log",
        factory.directory()
    ));
    factory.attach("mediator log of the last refresh", &read(&mediator));
    logs(factory);
    assert!(
        filed.stdout.contains("the hosting refused"),
        "{}",
        filed.stdout
    );
    assert!(
        filed
            .stdout
            .contains("the repository tiny has no branch no-such-base-of-t25"),
        "{}",
        filed.stdout
    );
    assert!(
        filed.stdout.contains("takes: retry, end"),
        "{}",
        filed.stdout
    );
    assert_eq!(again.status, 11, "{}{}", again.stdout, again.stderr);
    assert!(show.contains("the hosting refused"), "{show}");
    assert!(read(&mediator).contains("allowed CONNECT github.com:443"));
    assert!(engine_lines(factory, "open-pull-request").is_empty());
    assert!(run.sandbox.pull_requests().is_empty());
}

#[test]
fn the_check_tells_a_login_the_hosting_takes_from_one_it_refuses() {
    if Sandbox::from_env("check").is_none() {
        return;
    }
    // a token that GitHub never gave
    let made_up = "gho_000000000000000000000000000000000000";
    for (name, login, line) in [
        (
            "hosting-login",
            ("GH_CONFIG_DIR", machine_login()),
            "ok       gh: logged in on this machine\n",
        ),
        (
            "hosting-refused-login",
            ("GH_TOKEN", made_up.into()),
            "failed   gh: the hosting refuses the login on this machine\n",
        ),
    ] {
        let Some(factory) = Factory::start_processes_with(name, &[login], &[]) else {
            return;
        };
        let check = factory.ok(&["check"]);
        assert!(check.contains(line), "{check}");
    }
}

#[test]
fn two_works_filed_together_where_no_mirror_is_yet_both_reach_their_first_session() {
    let Some(run) = start("two-works", "900", None) else {
        return;
    };
    let factory = &run.factory;
    factory.write(
        "noting.flow",
        "flow noting\nrounds 1\nsession Note class=fast\nconsent Approve back=Note\n",
    );
    factory.ok(&["flow", "add", "noting.flow"]);
    scene(factory, 1, PASSED);
    scene(factory, 2, PASSED);
    let mirrors = factory.path(&format!("state/{}/mirrors", factory.directory()));
    assert!(!mirrors.exists());

    factory.note("The owner files two works of one repository at once; the first order makes its mirror and the other waits for it.");
    let filing = |request: &str| {
        factory.begin(&[
            "work",
            "file",
            "sandbox",
            "--flow",
            "noting",
            "--harness",
            "stand-in",
            "--repository",
            "tiny",
            "--wait",
            request,
        ])
    };
    let filings = [filing("Greet the readers."), filing("Greet the writers.")];
    let filed = filings.map(|filing| filing.finish(factory));
    logs(factory);
    for filed in filed {
        // 11 would be a mirror the hosting refused, and 12 a wait for an executor
        assert_eq!(filed.status, 10, "{}{}", filed.stdout, filed.stderr);
        assert!(
            filed.stdout.contains("Note visit 1: passed"),
            "{}",
            filed.stdout
        );
    }
    assert!(
        mirrors
            .join(format!("github/{}.git/HEAD", run.sandbox.slug))
            .exists()
    );
}

#[test]
fn a_work_the_owner_ends_leaves_its_pull_request_closed_with_a_comment_and_its_branch_deleted() {
    let Some(run) = start("ended", "900", None) else {
        return;
    };
    let factory = &run.factory;
    factory.write(
        "publishing.flow",
        "flow publishing\nrounds 1\nsession Build class=fast\noperation open-pull-request\nconsent Approve back=Build\n",
    );
    factory.ok(&["flow", "add", "publishing.flow"]);
    scene(factory, 1, &build(false));
    let filed = factory.run(&[
        "work",
        "file",
        "sandbox",
        "--flow",
        "publishing",
        "--harness",
        "stand-in",
        "--repository",
        "tiny",
        "--wait",
        "Add a greeting file.",
    ]);
    logs(factory);
    assert_eq!(filed.status, 10, "{}{}", filed.stdout, filed.stderr);
    let open = run.sandbox.pull_requests();
    assert_eq!(open.len(), 1);

    factory.note("The owner ends the work while its pull request is open.");
    let ended = factory.exits(0, &["work", "end", "--wait", "w1"]);
    assert!(
        ended.contains("status: ended by the owner\n") && !ended.contains("cleanup left"),
        "{ended}"
    );
    let pull = run.sandbox.gh(&[
        "pr",
        "view",
        &open[0],
        "--repo",
        &run.sandbox.slug,
        "--json",
        "state,comments",
        "--jq",
        ".state, .comments[].body",
    ]);
    factory.attach("the pull request on the hosting", &pull);
    assert_eq!(pull, "CLOSED\nThe work w1 was ended in the factory.\n");
    let branches = run.sandbox.remote_branches().unwrap();
    assert!(!branches.contains(&run.sandbox.branch()), "{branches:?}");
}

#[test]
fn foreign_commits_on_the_branch_stop_a_first_push_and_stay_until_the_owner_deletes_them() {
    let Some(run) = start("foreign", "900", None) else {
        return;
    };
    let factory = &run.factory;
    let slug = &run.sandbox.slug;
    factory.write(
        "publishing.flow",
        "flow publishing\nrounds 1\nsession Build class=fast\noperation open-pull-request\nconsent Approve back=Build\n",
    );
    factory.ok(&["flow", "add", "publishing.flow"]);
    factory.note("Somebody pushed by hand to the branches that w1 and w2 will have, and opened a pull request of the first.");
    let theirs = run.sandbox.branch();
    let others = run.sandbox.branch_of("w2");
    factory.git("hand/tiny", &["checkout", "--quiet", "-b", "theirs"]);
    factory.write("hand/tiny/theirs.md", "Not of the factory.\n");
    factory.git("hand/tiny", &["add", "--all"]);
    factory.git(
        "hand/tiny",
        &["commit", "--quiet", "--message", "work by hand"],
    );
    for branch in [&theirs, &others] {
        let to = format!("theirs:refs/heads/{branch}");
        factory.git("hand/tiny", &["push", "--quiet", "origin", &to]);
    }
    let base = run.sandbox.base();
    let mut create = vec!["pr", "create", "--repo", slug, "--head", &theirs];
    create.extend(["--base", &base, "--title", "By hand", "--body", ""]);
    let opened = run.sandbox.gh(&create);
    let opened = opened.trim();
    let tip = |branch: &str| {
        let path = format!("repos/{slug}/git/ref/heads/{branch}");
        let tip = run.sandbox.gh(&["api", &path, "--jq", ".object.sha"]);
        tip.trim().to_string()
    };
    let by_hand = tip(&theirs);

    let stops = |work: &str| {
        let branch = run.sandbox.branch_of(work);
        format!(
            "status: stopped at open-pull-request: the branch {branch} in tiny holds commits that are not of this work\ntakes: retry, end\n"
        )
    };
    let filing = || {
        let mut words = vec!["work", "file", "sandbox", "--flow", "publishing"];
        words.extend(["--harness", "stand-in", "--repository", "tiny", "--wait"]);
        words.push("Add a greeting file.");
        factory.exits(11, &words)
    };
    scene(factory, 1, &build(false));
    let filed = filing();
    assert!(filed.contains(&stops("w1")), "{filed}");
    let retried = factory.exits(11, &["work", "retry", "w1", "--wait"]);
    assert!(retried.contains(&stops("w1")), "{retried}");
    let ended = factory.exits(0, &["work", "end", "--wait", "w1"]);
    let left = format!(
        "status: ended by the owner\ncleanup left: the pull request {opened} of tiny stayed open: it holds commits that are not of this work\ncleanup left: the branch {theirs} of tiny stayed: it holds commits that are not of this work\n"
    );
    assert!(ended.contains(&left), "{ended}");
    assert_eq!(tip(&theirs), by_hand);
    assert_eq!(run.sandbox.pull_requests().len(), 1);

    factory.note(
        "The owner files the work again, deletes the branch that stands in its way and retries.",
    );
    scene(factory, 2, &build(false));
    let filed = filing();
    assert!(filed.contains(&stops("w2")), "{filed}");
    let path = format!("repos/{slug}/git/refs/heads/{others}");
    run.sandbox.gh(&["api", "--method", "DELETE", &path]);
    let retried = factory.exits(10, &["work", "retry", "w2", "--wait"]);
    logs(factory);
    assert!(retried.contains("pull request: tiny "), "{retried}");
    assert_ne!(tip(&others), by_hand);
    let ended = factory.exits(0, &["work", "end", "--wait", "w2"]);
    assert!(!ended.contains("cleanup left"), "{ended}");
    assert_eq!(run.sandbox.remote_branches().unwrap().len(), 2);
}

#[test]
fn a_pull_request_merged_by_hand_ends_wait_for_merge_and_the_cleanup_deletes_its_branch() {
    let Some(run) = start("merged", "900", None) else {
        return;
    };
    let factory = &run.factory;
    factory.write(
        "merging.flow",
        &(BUILD_FLOW.replace("flow build", "flow merging") + "operation wait-for-merge\n"),
    );
    factory.ok(&["flow", "add", "merging.flow"]);
    scene(factory, 1, PLAN);
    scene(factory, 2, &build(false));
    scene(factory, 3, PASSED);
    let mut filing = factory.command(&[
        "work",
        "file",
        "sandbox",
        "--flow",
        "merging",
        "--harness",
        "stand-in",
        "--repository",
        "tiny",
        "--wait",
        "Add a greeting file.",
    ]);
    let waiting = thread::spawn(move || filing.output().unwrap());
    let merged = (0..900).find_map(|_| {
        thread::sleep(Duration::from_secs(1));
        let show = factory.ok(&["work", "show", "w1"]);
        if !show.contains("running wait-for-merge") {
            return None;
        }
        let number = run.sandbox.pull_requests().first()?.clone();
        run.sandbox.gh(&[
            "pr",
            "merge",
            &number,
            "--merge",
            "--repo",
            &run.sandbox.slug,
        ]);
        Some(number)
    });
    factory.note(&format!(
        "The test merged pull request {merged:?} by hand while the work waited for the merge."
    ));
    let output = waiting.join().unwrap();
    let show = factory.ok(&["work", "show", "w1"]);
    logs(factory);
    assert!(merged.is_some());
    assert_eq!(output.status.code(), Some(0), "{show}");
    assert!(show.contains("status: ended\n"), "{show}");
    assert!(
        show.contains("1 pull requests merged without a fix"),
        "{show}"
    );
    // the cleanup of a walked work runs after the waiting command returned
    let deleted = (0..60).any(|_| {
        thread::sleep(Duration::from_secs(1));
        let listed = run.sandbox.remote_branches();
        listed.is_ok_and(|branches| !branches.contains(&run.sandbox.branch()))
    });
    assert!(
        deleted,
        "the cleanup deletes the branch of a merged pull request"
    );
    assert!(!engine_lines(factory, "wait-for-merge visit 1").is_empty());
}

#[test]
fn merge_merges_the_verified_commit_with_a_merge_commit_and_the_cleanup_deletes_its_branch() {
    let Some(run) = start("merge", "900", None) else {
        return;
    };
    let factory = &run.factory;
    factory.write(
        "on-green.flow",
        &(BUILD_FLOW.replace("flow build", "flow on-green") + "operation merge back=Build\n"),
    );
    factory.ok(&["flow", "add", "on-green.flow"]);
    scene(factory, 1, PLAN);
    scene(
        factory,
        2,
        &format!(
            "{}\ngit rev-parse HEAD > \"$scenes/verified\"",
            build(false)
        ),
    );
    scene(factory, 3, PASSED);
    let filed = factory.run(&[
        "work",
        "file",
        "sandbox",
        "--flow",
        "on-green",
        "--harness",
        "stand-in",
        "--repository",
        "tiny",
        "--wait",
        "Add a greeting file.",
    ]);
    let show = factory.ok(&["work", "show", "w1"]);
    logs(factory);
    assert_eq!(filed.status, 0, "{}{}", filed.stdout, filed.stderr);
    assert!(show.contains("status: ended\n"), "{show}");
    assert!(
        show.contains("1 pull requests merged without a fix"),
        "{show}"
    );
    let parents = run.sandbox.gh(&[
        "api",
        &format!("repos/{}/commits/{}", run.sandbox.slug, run.sandbox.base()),
        "--jq",
        ".parents[].sha",
    ]);
    let verified = read(&factory.path("scenes/verified"));
    assert_eq!(
        parents.lines().nth(1),
        Some(verified.trim()),
        "the tip of the base is a merge commit of the verified commit: {parents}"
    );
    // the cleanup of a walked work runs after the waiting command returned
    let deleted = (0..60).any(|_| {
        thread::sleep(Duration::from_secs(1));
        let listed = run.sandbox.remote_branches();
        listed.is_ok_and(|branches| !branches.contains(&run.sandbox.branch()))
    });
    assert!(
        deleted,
        "the cleanup deletes the branch of a merged pull request"
    );
}
