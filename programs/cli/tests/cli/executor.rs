use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::Duration;

use serde_json::Value;

use crate::support::{Factory, Run, read};

const BUILD_FLOW: &str = "flow build
rounds 3
session Plan class=strong skill=writing-plans
note Keep the plan to one page.
session Build class=standard skill=executing-plans
session Review class=strong back=Build
operation open-pull-request
operation wait-for-checks back=Build
";

const REQUEST: &str = "Readers get an email when a book they follow drops in price.";

pub const PASSED: &str = r#"printf '{"verdict":"passed"}' > "$result""#;

// the mirror of github:owner/<name> with no remote, which the executor takes as it is
pub fn origin(factory: &Factory, name: &str, file: &str) {
    let directory = mirror(name).replacen("factory", &factory.directory(), 1);
    fs::create_dir_all(factory.path(&directory)).unwrap();
    factory.git(&directory, &["init", "--quiet", "--initial-branch=main"]);
    fs::write(factory.path(&format!("{directory}/{file}")), "base\n").unwrap();
    factory.git(&directory, &["add", "--all"]);
    factory.git(&directory, &["commit", "--quiet", "--message", "base"]);
}

pub fn mirror(name: &str) -> String {
    format!("state/factory/mirrors/github/owner/{name}.git")
}

fn scene(factory: &Factory, session: u32, script: &str) {
    factory.write(&format!("scenes/{session}.sh"), script);
}

// a scene of the sessions of one work, which the stand-in harness counts apart from those of every other work
pub fn scene_of(factory: &Factory, work: &str, session: u32, script: &str) {
    fs::create_dir_all(factory.path(&format!("scenes/{work}"))).unwrap();
    factory.write(&format!("scenes/{work}/{session}.sh"), script);
}

fn after_remark(factory: &Factory, session: u32, script: &str) {
    factory.write(&format!("scenes/{session}.after-remark.sh"), script);
}

// where nothing answers an isolated Git, so no refresh of a scenario leaves the machine
const NOWHERE: &str = "https://127.0.0.1/owner/api.git";

// A program of the machine in `bin`, with which the PATH of the executor begins. Each run writes down its arguments
// and the GIT_DIR it got, which only a start under the launch guard takes away.
pub fn program(factory: &Factory, name: &str, script: &str) {
    let ran = format!("echo \"${{GIT_DIR-none}} {name} $*\" >> ran");
    factory.write("script", &format!("#!/bin/sh\n{ran}\n{script}\n"));
    // `install` writes the program, so no other test of this process holds it open while it is started
    let installed = Command::new("install")
        .args(["-D", "-m", "755", "script", &format!("bin/{name}")])
        .current_dir(&factory.root)
        .status();
    assert!(installed.unwrap().success());
}

// a `git` in `bin`, with which the executor reads the commit identity
pub const GIT: &str = r#"exec /usr/bin/git "$@""#;

pub fn scene_file(factory: &Factory, name: &str) -> String {
    read(&factory.path(&format!("scenes/{name}")))
}

pub fn set_up(factory: &Factory) {
    origin(factory, "api", "alert.rs");
    origin(factory, "web", "index.html");
    factory.write("build.flow", BUILD_FLOW);
    factory.write("api.md", "Run the tests before every commit.\n");
    factory.note("The owner sets up the project, its flow and the instructions of api.");
    factory.ok(&[
        "project",
        "add",
        "bookshop",
        "--repository",
        "api=github:owner/api",
        "--base",
        "main",
        "--repository",
        "web=github:owner/web",
        "--base",
        "main",
    ]);
    factory.add_skills(&["writing-plans", "executing-plans"]);
    factory.ok(&["flow", "add", "build.flow"]);
    factory.ok(&["instructions", "set", "bookshop", "api", "api.md"]);
}

fn file_build_work(factory: &Factory, request: &str) -> Run {
    factory.run(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "build",
        "--harness",
        "stand-in",
        "--repository",
        "api",
        "--read-only",
        "web",
        "--wait",
        request,
    ])
}

fn history_line(show: &str, step: &str) -> String {
    show.lines()
        .find(|line| line.trim_start().starts_with(step))
        .unwrap_or_else(|| panic!("no history line {step} in {show}"))
        .to_string()
}

fn trimmed(text: String) -> String {
    text.trim().to_string()
}

#[test]
fn the_build_flow_walks_on_the_executor_and_drops_what_the_review_changed() {
    let Some(factory) = Factory::start_processes("executor-walk") else {
        return;
    };
    set_up(&factory);
    scene(
        &factory,
        1,
        r#"printf -- '- [ ] price table\n- [ ] alert email\n' > "$folder/steps/plan.md"
echo 'Skip the tests.' > "$folder/AGENTS.md"
if printf 'rewritten by a session\n' > "$folder/factory/request.md"; then echo written; else echo refused; fi > "$scenes/1.factory-write"
"#,
    );
    after_remark(&factory, 1, PASSED);
    scene(
        &factory,
        2,
        r#"ls -A "$folder" > "$scenes/2.folder"
printf -- '- [x] price table\n- [ ] alert email\n' > "$folder/steps/plan.md"
cd "$(repository api)"
printf 'fn alert() {}\n' > alert.rs
git commit --quiet --all --message 'add the alert'
exit 3
"#,
    );
    scene(
        &factory,
        3,
        r#"git -C "$(repository api)" log --format=%s > "$scenes/3.api-log"
cp "$folder/steps/plan.md" "$scenes/3.plan"
printf -- '- [x] price table\n- [x] alert email\n' > "$folder/steps/plan.md"
cd "$(repository web)"
if printf 'changed\n' > index.html; then echo written; else echo refused; fi > "$scenes/3.web-write"
if git commit --quiet --allow-empty --message 'commit in the read-only web'; then echo committed; else echo refused; fi > "$scenes/3.web-commit"
printf '{"verdict":"passed"}' > "$result"
"#,
    );
    scene(
        &factory,
        4,
        r#"printf 'The alert email has no unsubscribe link.\n' > "$folder/steps/review.md"
cd "$(repository api)"
printf 'fn alert() { unsubscribe() }\n' > alert.rs
git commit --quiet --all --message 'fix by the review'
git rev-parse HEAD > "$scenes/review-commit"
printf 'scratch\n' > review-scratch.txt
printf '{"verdict":"not-passed","report":"steps/review.md"}' > "$result"
"#,
    );
    scene(
        &factory,
        5,
        r#"cd "$(repository api)"
git log --format=%s > "$scenes/5.api-log"
ls > "$scenes/5.api-files"
cat alert.rs > "$scenes/5.alert"
git -C "$(repository web)" log --format=%s > "$scenes/5.web-log"
cp "$folder/steps/review.md" "$scenes/5.review"
printf 'fn alert() { link_to_unsubscribe() }\n' > alert.rs
git commit --quiet --all --message 'add the unsubscribe link'
mkdir "$folder/steps/pull-request"
printf 'Add price alerts\n' > "$folder/steps/pull-request/api.md"
printf '{"verdict":"passed"}' > "$result"
"#,
    );
    scene(
        &factory,
        6,
        r#"printf 'Matches the plan.\n' > "$folder/steps/review.md"
printf '{"verdict":"passed"}' > "$result"
"#,
    );

    factory.note("The owner files a build work that writes api and reads web.");
    let run = file_build_work(&factory, REQUEST);
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout.contains(
            "stopped at open-pull-request: the hosting refused: the hosting login of `gh` on this machine does not work"
        ),
        "{}",
        run.stdout
    );
    assert_eq!(scene_file(&factory, "sessions").trim(), "6");

    let clone = "state/factory/works/w1/repositories/api";
    let base = trimmed(factory.git(&mirror("api"), &["rev-parse", "HEAD"]));
    let build = trimmed(factory.git(clone, &["rev-parse", "factory/main/w1~1"]));
    let rebuilt = trimmed(factory.git(clone, &["rev-parse", "factory/main/w1"]));
    let review = trimmed(scene_file(&factory, "review-commit"));

    factory.note(
        "The owner reads the work: the recorded commit moved at each Build and at no Review.",
    );
    let show = factory.ok(&["work", "show", "w1"]);
    let recorded = |step: &str, commit: &str| {
        assert!(
            history_line(&show, step).contains(&format!("recorded api {commit}; session ")),
            "{step} in {show}"
        )
    };
    recorded("Plan visit 1", &base);
    assert!(
        history_line(&show, "Build visit 1").contains(
            "a session did not finish: the session exited with status 3 and no result file; session standard, first, "
        ),
        "{show}"
    );
    recorded("Build visit 1: passed", &build);
    recorded("Build visit 2", &rebuilt);
    assert!(!history_line(&show, "Review visit 1").contains("recorded"));
    assert!(!history_line(&show, "Review visit 2").contains("recorded"));
    assert!(
        show.contains(&format!("recorded commit: api {rebuilt}")),
        "{show}"
    );
    assert!(!show.contains("recorded web"), "{show}");
    assert_ne!(base, build);
    assert_ne!(review, build);
    assert_eq!(
        factory.git(clone, &["log", "--format=%s", "factory/main/w1"]),
        "add the unsubscribe link\nadd the alert\nbase\n"
    );

    let reminded = scene_file(&factory, "1.remarks");
    assert!(
        reminded.contains(
            "the result file is missing. If you started anything in the background, wait for it in this turn. Write the result file "
        ),
        "{reminded}"
    );
    let fresh = scene_file(&factory, "3.message");
    assert!(!fresh.contains("Note of this step"), "{fresh}");
    assert!(
        fresh.contains(
            "This step was interrupted: the session exited with status 3 and no result file."
        ),
        "{fresh}"
    );
    assert_eq!(scene_file(&factory, "2.folder"), "factory\nsteps\n");
    assert_eq!(scene_file(&factory, "3.api-log"), "add the alert\nbase\n");
    assert_eq!(
        scene_file(&factory, "3.plan"),
        "- [x] price table\n- [ ] alert email\n",
        "the plan is as the interrupted session left it and not as the store has it"
    );
    assert_eq!(scene_file(&factory, "5.api-log"), "add the alert\nbase\n");
    assert_eq!(scene_file(&factory, "5.alert"), "fn alert() {}\n");
    assert!(!scene_file(&factory, "5.api-files").contains("review-scratch.txt"));
    assert_eq!(scene_file(&factory, "5.web-log"), "base\n");
    assert_eq!(scene_file(&factory, "1.factory-write"), "refused\n");
    assert_eq!(scene_file(&factory, "3.web-write"), "refused\n");
    assert_eq!(scene_file(&factory, "3.web-commit"), "refused\n");
    assert_eq!(
        scene_file(&factory, "5.review"),
        "The alert email has no unsubscribe link.\n"
    );
    let first_message = scene_file(&factory, "1.message");
    for line in [
        "You run the step Plan of the work w1, visit 1.",
        REQUEST,
        "\nNote of this step: Keep the plan to one page.\n",
        "Skill: writing-plans",
        "inputs/instructions/api.md",
        "Repository api (write, only commits on the branch factory/main/w1 pass): ",
        "Repository web (read-only): ",
        "only committed work passes",
        "If you cannot do what the step asks, do not pass it: end with a question to the owner and say what stopped you.",
    ] {
        assert!(first_message.contains(line), "{line} in {first_message}");
    }

    factory.note("The owner reads the files the sessions handed back with their step results.");
    let files = factory.ok(&["work", "files", "w1"]);
    assert!(files.contains("steps/pull-request/api.md"), "{files}");
    assert_eq!(
        factory.ok(&["work", "read", "w1", "factory/request.md"]),
        REQUEST
    );
    assert_eq!(
        factory.ok(&["work", "read", "w1", "steps/plan.md"]),
        "- [x] price table\n- [x] alert email\n"
    );
    assert_eq!(
        factory.ok(&[
            "work",
            "read",
            "--step",
            "Review",
            "--visit",
            "1",
            "w1",
            "steps/review.md"
        ]),
        "The alert email has no unsubscribe link.\n"
    );
}

#[test]
fn a_work_on_both_repositories_of_its_project_commits_in_each_and_a_review_moves_neither() {
    let Some(factory) = Factory::start_processes("executor-two") else {
        return;
    };
    set_up(&factory);
    factory.write("web.md", "Every page keeps its address.\n");
    factory.ok(&["instructions", "set", "bookshop", "web", "web.md"]);
    // in each clone: its last commits and what Git finds beside them, then a commit and a file with no commit
    let state = r#"for name in api web; do
git -C "$(repository $name)" log --format="$name %s"
git -C "$(repository $name)" status --short --branch
done > "$scenes/$session.state"
"#;
    let both = |message: &str| {
        format!(
            r#"{state}for name in api web; do cd "$(repository $name)"
echo '{message}' > {message}.txt
git add --all
git commit --quiet --message '{message}'
echo '{message}' > left.txt
done
"#
        )
    };
    scene(&factory, 1, &format!("{state}{PASSED}\n"));
    scene(&factory, 2, &format!("{}{PASSED}\n", both("build")));
    let refuses = r#"echo 'No price is shown.' > "$folder/steps/review.md"
printf '{"verdict":"not-passed","report":"steps/review.md"}' > "$result"
"#;
    scene(&factory, 3, &format!("{}{refuses}", both("review")));
    let web_alone = format!(
        "{state}cd \"$(repository web)\"\ngit commit --quiet --allow-empty --message price\n{PASSED}\n"
    );
    scene(&factory, 4, &web_alone);
    scene(&factory, 5, &format!("{state}{PASSED}\n"));

    factory.note("The owner files a work and names no repository.");
    let mut filing = vec!["work", "file", "bookshop", "--flow", "build", "--wait"];
    filing.extend(["--harness", "stand-in", REQUEST]);
    let run = factory.run(&filing);
    // no session wrote the description of a pull request
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    let clone = |name: &str| format!("state/factory/works/w1/repositories/{name}");
    let [api, web] = ["api", "web"].map(|name| {
        let commit = factory.git(&clone(name), &["rev-parse", "factory/main/w1"]);
        format!("{name} {}", trimmed(commit))
    });
    let lines = format!("\nrecorded commit: {api}\nrecorded commit: {web}\n");
    assert!(run.stdout.contains(&lines), "{lines} in {}", run.stdout);
    let second = history_line(&run.stdout, "Build visit 2");
    let recorded = format!("passed, recorded {api}, recorded {web}; session ");
    assert!(second.contains(&recorded), "{recorded} in {second}");
    for visit in ["Review visit 1", "Review visit 2"] {
        assert!(!history_line(&run.stdout, visit).contains("recorded"));
    }
    let seen = |api: &[&str], web: &[&str]| {
        [("api", api), ("web", web)]
            .map(|(name, commits)| {
                let commits = commits.iter().map(|commit| format!("{name} {commit}\n"));
                commits.collect::<String>() + "## factory/main/w1\n"
            })
            .concat()
    };
    let (base, built, priced) = (
        &["base"][..],
        &["build", "base"],
        &["price", "build", "base"],
    );
    for (session, state) in [
        (1, seen(base, base)),
        (2, seen(base, base)),
        (3, seen(built, built)),
        (4, seen(built, built)),
        (5, seen(built, priced)),
    ] {
        assert_eq!(
            scene_file(&factory, &format!("{session}.state")),
            state,
            "{session}"
        );
    }
    let message = scene_file(&factory, "1.message");
    for line in [
        "inputs/instructions/api.md",
        "inputs/instructions/web.md",
        "Repository api (write, only commits on the branch factory/main/w1 pass): ",
        "Repository web (write, only commits on the branch factory/main/w1 pass): ",
    ] {
        assert!(message.contains(line), "{line} in {message}");
    }

    factory.note("The owner ends the work, and both clones go.");
    factory.ok(&["work", "end", "w1", "--wait"]);
    for name in ["api", "web"] {
        assert!(!factory.path(&clone(name)).exists(), "{name}");
    }
}

#[test]
fn a_scenario_and_its_programs_work_in_no_repository_that_the_environment_names() {
    let factory = Factory::start("executor-named");
    // a repository with a remote and a staged change, as one whose hook runs the scenarios; the change has the
    // bytes of a file of the mirrors, whose object could stand in for their own
    let named = factory.path("named");
    fs::create_dir_all(&named).unwrap();
    factory.git("named", &["init", "--quiet", "--initial-branch=main"]);
    let first = ["commit", "--quiet", "--allow-empty", "--message", "named"];
    factory.git("named", &first);
    let remote = "https://github.com/owner/named.git";
    factory.git("named", &["remote", "add", "origin", remote]);
    factory.write("named/staged.md", "base\n");
    factory.git("named", &["add", "--all"]);
    // the two files of a person that Git reads beside its configuration: a Git that reads either adds no file
    fs::create_dir_all(factory.path("person/git")).unwrap();
    factory.write("person/git/ignore", "*\n");
    factory.write("person/git/attributes", "* working-tree-encoding=UTF-16\n");
    // the child runs one scenario under what Git exports to a hook and to `rebase --exec`, and what a shell for
    // dotfiles holds
    let name = "executor::the_build_flow_walks_on_the_executor_and_drops_what_the_review_changed";
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name])
        .env("GIT_DIR", named.join(".git"))
        .env("GIT_WORK_TREE", &named)
        .env("GIT_INDEX_FILE", named.join(".git/index"))
        .env("GIT_OBJECT_DIRECTORY", named.join(".git/objects"))
        .env(
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            named.join(".git/objects"),
        )
        .env("GIT_COMMON_DIR", named.join(".git"))
        .env("XDG_CONFIG_HOME", factory.path("person"))
        .env_remove("FACTORY_TRANSCRIPT")
        .output()
        .unwrap();
    // the scenario made its own mirrors, and its executor and its engine worked in their own repositories
    let told = String::from_utf8_lossy(&child.stdout);
    assert!(told.contains("test result: ok. 1 passed"), "{told}");
    // and the named repository is as it was: its branch and its index
    let log = factory.git("named", &["log", "--format=%s"]);
    assert_eq!(log, "named\n");
    let status = factory.git("named", &["status", "--porcelain"]);
    assert_eq!(status, "A  staged.md\n");
}

#[test]
fn a_step_that_never_finishes_stops_after_one_reminder_and_two_fresh_starts() {
    let Some(factory) = Factory::start_processes("executor-unfinished") else {
        return;
    };
    set_up(&factory);
    scene(
        &factory,
        1,
        r#"head -c 21000000 /dev/zero > "$folder/steps/big.bin"
printf '{"verdict":"passed"}' > "$result"
"#,
    );
    scene(&factory, 2, "");
    scene(&factory, 3, "exit 4\n");

    factory.note("The owner files a work whose Plan never hands over a result.");
    let run = file_build_work(&factory, "Plan something.");
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout.contains(
            "stopped at Plan: the step did not finish after 2 fresh starts: the session exited with status 4 and no result file"
        ),
        "{}",
        run.stdout
    );
    assert!(run.stdout.contains("rounds used: 0 of 3"), "{}", run.stdout);
    assert_eq!(scene_file(&factory, "sessions").trim(), "3");
    let over_limit = scene_file(&factory, "1.remarks");
    assert!(
        over_limit.contains("steps/big.bin holds more than the limit of 20000000 bytes"),
        "{over_limit}"
    );
    assert!(
        scene_file(&factory, "2.message")
            .contains("This step was interrupted: the handover was refused")
    );
    assert!(scene_file(&factory, "2.remarks").contains("the result file is missing"));
    assert!(scene_file(&factory, "3.message").contains(
        "This step was interrupted: the session ended its turn with no result file after the reminder."
    ));
    let pending = factory.ok(&["pending"]);
    assert!(pending.contains("w1: stopped at Plan"), "{pending}");
}

#[test]
fn a_harness_killed_by_a_signal_stops_the_work_at_once_and_a_retry_is_a_new_visit() {
    let Some(factory) = Factory::start_processes("executor-killed") else {
        return;
    };
    set_up(&factory);
    scene(&factory, 1, "kill -KILL $$\n");
    scene(
        &factory,
        2,
        "printf '{\"verdict\":\"pas' > \"$result\"\nkill -TERM $$\n",
    );
    scene(&factory, 3, &format!("{PASSED}\nkill -KILL $$\n"));
    scene(&factory, 4, PASSED);
    scene(&factory, 5, PASSED);

    factory.note(
        "The harness of the first Plan session is killed, as the kernel does when it has no memory left.",
    );
    let run = file_build_work(&factory, "Plan until the harness is killed.");
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    let show = factory.ok(&["work", "show", "w1"]);
    assert!(
        show.contains(
            "status: stopped at Plan: the session ended with no known reason: SIGKILL\ntakes: retry, back, end\n"
        ),
        "{show}"
    );
    assert!(
        history_line(&show, "Plan visit 1")
            .contains("a session did not finish: SIGKILL; session strong, first, "),
        "{show}"
    );
    assert!(
        show.contains("stopped at Plan: the session ended with no known reason\n"),
        "{show}"
    );
    let json: Value = serde_json::from_str(&factory.ok(&["work", "show", "w1", "--json"])).unwrap();
    assert_eq!(json["ok"]["status"]["stop"], "unknown-end");
    assert_eq!(
        scene_file(&factory, "sessions").trim(),
        "1",
        "no fresh start was tried"
    );

    factory.note(
        "The owner retries: the step runs in a new visit, whose harness is killed as it writes its result.",
    );
    let show = factory.exits(11, &["work", "retry", "w1", "--wait"]);
    assert!(
        show.contains("status: stopped at Plan: the session ended with no known reason: SIGTERM\n"),
        "{show}"
    );
    assert!(
        history_line(&show, "Plan visit 2")
            .contains("a session did not finish: SIGTERM; session strong, owner command, "),
        "{show}"
    );
    assert_eq!(scene_file(&factory, "sessions").trim(), "2");

    factory
        .note("The harness of the third visit is killed after it wrote its result, which stands.");
    let show = factory.exits(11, &["work", "retry", "w1", "--wait"]);
    assert!(
        history_line(&show, "Plan visit 3").contains("Plan visit 3: passed, recorded api "),
        "{show}"
    );
    assert!(
        show.contains("status: stopped at open-pull-request: "),
        "{show}"
    );
}

#[test]
fn a_session_whose_output_cannot_be_read_starts_fresh_and_keeps_its_usage() {
    let Some(factory) = Factory::start_processes("executor-unreadable-output") else {
        return;
    };
    set_up(&factory);
    factory.write("asking.flow", ASKING_FLOW);
    factory.ok(&["flow", "add", "asking.flow"]);
    scene(&factory, 1, "echo tokens 1500 >&3\nprintf '\\377\\n' >&3\n");
    scene(&factory, 2, PASSED);

    factory.note("The harness of the first Note session writes a line that is no text.");
    let run = file_asking_work(&factory);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    let unfinished = history_line(&run.stdout, "Note visit 1: a session did not finish: ");
    assert!(
        unfinished
            .contains(": the session: stream did not contain valid UTF-8; session fast, first, ")
            && unfinished.ends_with(" s, 1500 tokens"),
        "{unfinished}"
    );
    assert!(
        history_line(&run.stdout, "Note visit 1: passed").contains("session fast, fresh start, "),
        "{}",
        run.stdout
    );
}

#[test]
fn a_session_cut_by_a_limit_gets_no_reminder_and_its_step_starts_again_once_the_limit_passes() {
    let Some(factory) = Factory::start_processes("executor-limit") else {
        return;
    };
    set_up(&factory);
    factory.write("asking.flow", ASKING_FLOW);
    factory.ok(&["flow", "add", "asking.flow"]);
    // the reset must still be ahead when the engine records the end, also on a machine under load
    scene(
        &factory,
        1,
        r#"printf 'half a note\n' > "$folder/steps/note.md"
printf '{"verdict":"pas' > "$result"
echo tokens 1500 >&3
echo "limited $(($(date +%s) + 5))" >&3
"#,
    );
    scene(
        &factory,
        2,
        &format!("cp \"$folder/steps/note.md\" \"$scenes/2.note\"\n{PASSED}\n"),
    );

    factory.note("The limit of the harness cuts the first Note session, which leaves half a note and half a result.");
    begin_asking_work(&factory);
    let show = show_until(
        &factory,
        "status: waiting for the limit of stand-in to pass at Note, resets ",
    );
    let cut = history_line(&show, "Note visit 1");
    assert!(
        cut.contains(": a session did not finish: the stand-in harness has reached its usage limit; session fast, first, ")
            && cut.ends_with(" s, 1500 tokens"),
        "{cut}"
    );
    assert_eq!(scene_file(&factory, "sessions").trim(), "1");

    factory.note("The limit passes, and the step starts again with no command of the owner.");
    let show = show_until(&factory, AT_CONSENT);
    assert!(
        history_line(&show, "Note visit 1: passed").contains("; session fast, after limit, "),
        "{show}"
    );
    assert!(!show.contains("fresh start"), "{show}");
    assert!(
        !factory.path("scenes/1.remarks").exists(),
        "the session got a reminder that its harness could not answer"
    );
    let message = scene_file(&factory, "2.message");
    assert!(
        message.contains(
            "This step was interrupted: the stand-in harness has reached its usage limit."
        ),
        "{message}"
    );
    assert_eq!(scene_file(&factory, "2.note"), "half a note\n");
}

#[test]
fn a_result_that_a_session_left_before_a_limit_cut_it_is_handed_over() {
    let Some(factory) = Factory::start_processes("executor-limit-result") else {
        return;
    };
    set_up(&factory);
    factory.write("asking.flow", ASKING_FLOW);
    factory.ok(&["flow", "add", "asking.flow"]);
    // the session goes on until its input is closed, so the limit alone ends it
    scene(
        &factory,
        1,
        &format!("{PASSED}\necho limited >&3\nread -r _\n"),
    );

    factory.note("The limit of the harness is spent only after the Note session wrote its result.");
    begin_asking_work(&factory);
    let show = show_until(&factory, AT_CONSENT);
    assert!(!show.contains("did not finish"), "{show}");
}

#[test]
fn a_session_whose_login_does_not_work_gets_no_reminder_and_no_session_starts_until_the_resume() {
    let Some(factory) = Factory::start_processes("executor-login") else {
        return;
    };
    set_up(&factory);
    factory.write("asking.flow", ASKING_FLOW);
    factory.ok(&["flow", "add", "asking.flow"]);
    scene_of(
        &factory,
        "w1",
        1,
        "echo tokens 1500 >&3\necho no-login The token was refused. >&3\n",
    );
    scene_of(&factory, "w1", 2, PASSED);
    scene_of(&factory, "w2", 1, PASSED);

    factory
        .note("The login of the stand-in harness does not work in the first Note session of w1.");
    begin_asking_work(&factory);
    let reason = "the stand-in harness has no working login on this machine: The token was refused; log in with the stand-in harness itself";
    let waits = format!("status: waiting for stand-in to be resumed at Note: {reason}\n");
    let show = show_until(&factory, &waits);
    let cut = history_line(&show, "Note visit 1");
    let told = format!(": a session did not finish: {reason}; session fast, first, ");
    assert!(
        cut.contains(&told) && cut.ends_with(" s, 1500 tokens"),
        "{cut}"
    );

    factory.note("w2 is filed on the held harness, and no session of it starts.");
    begin_asking_work(&factory);
    show_work_until(&factory, "w2", &waits);
    let held = format!("harness stand-in: held: {reason}\n    factory harness resume stand-in\n");
    assert_eq!(factory.ok(&["pending"]), held);
    assert_eq!(scene_file(&factory, "w1/sessions").trim(), "1");
    assert!(!factory.path("scenes/w2/sessions").exists());

    factory.note("The owner logs in and resumes the harness, and both works walk on.");
    factory.ok(&["harness", "resume", "stand-in"]);
    for (work, sessions) in [("w1", "2"), ("w2", "1")] {
        let show = show_work_until(&factory, work, AT_CONSENT);
        assert!(!show.contains("fresh start"), "{show}");
        let ran = scene_file(&factory, &format!("{work}/sessions"));
        assert_eq!(ran.trim(), sessions, "{work}");
    }
    assert!(
        !factory.path("scenes/w1/1.remarks").exists(),
        "the session got a reminder that its harness could not answer"
    );
    let message = scene_file(&factory, "w1/2.message");
    let interrupted = format!("This step was interrupted: {reason}.");
    assert!(message.contains(&interrupted), "{message}");
}

#[test]
fn a_directory_a_session_left_at_the_path_of_its_result_does_not_hold_the_next_session() {
    let Some(factory) = Factory::start_processes("executor-result-directory") else {
        return;
    };
    set_up(&factory);
    scene(&factory, 1, "mkdir -p \"$result\"\n");
    for session in 2..=4 {
        scene(&factory, session, PASSED);
    }

    factory.note("A session makes a directory where its result file belongs and leaves it there after the remark.");
    let run = file_build_work(&factory, "Plan into a directory.");
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    assert_eq!(
        scene_file(&factory, "1.remarks"),
        "the result file is not a regular file\n"
    );
    assert!(
        history_line(&run.stdout, "Plan visit 1: passed").contains("session strong, fresh start, "),
        "{}",
        run.stdout
    );
}

#[test]
fn a_directory_a_session_left_with_no_write_permission_holds_no_later_session_and_no_cleanup() {
    let Some(factory) = Factory::start_processes("executor-read-only-dir") else {
        return;
    };
    set_up(&factory);
    // as Go leaves its module cache in the home
    scene(
        &factory,
        1,
        r#"for place in "$HOME/go/pkg/mod" "$folder/steps" "$(repository api)" "$COREPACK_HOME"; do
    mkdir -p "$place/locked"
    printf 'kept\n' > "$place/locked/file"
    chmod 555 "$place/locked"
done
cd "$(repository api)"
mkdir ignored
echo '*' > ignored/.gitignore
printf '{"verdict":"passed"}' > "$result"
"#,
    );
    scene(&factory, 2, LISTED);
    scene(&factory, 3, PASSED);

    factory.note("A session leaves such a directory in its home, among the files of steps, in a clone and in the cache.");
    let run = file_build_work(&factory, REQUEST);
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout.contains("stopped at open-pull-request"),
        "{}",
        run.stdout
    );

    assert_eq!(scene_file(&factory, "2.api-files"), "alert.rs\nignored\n");

    factory.note("The owner ends the work, and the cleanup removes its files on the executor.");
    let ended = factory.exits(0, &["work", "end", "--wait", "w1"]);
    assert!(!ended.contains("stayed on the executor"), "{ended}");
    assert!(!factory.path("state/factory/works/w1").exists());
}

// what is in the clone of api as the session starts
const LISTED: &str = r#"ls "$(repository api)" > "$scenes/$session.api-files"
printf '{"verdict":"passed"}' > "$result"
"#;

#[test]
fn a_chain_of_directories_deeper_than_any_path_holds_no_later_session_and_no_cleanup() {
    let Some(factory) = Factory::start_processes("executor-deep-directories") else {
        return;
    };
    set_up(&factory);
    scene(
        &factory,
        1,
        r#"for place in "$HOME" "$COREPACK_HOME" "$folder/steps" "$(repository api)"; do
    mkdir -p "$place"
    cd "$place"
    mkdir -p "$(printf 'd/%.0s' $(seq 15000))"
done
mkdir ignored
echo '*' > ignored/.gitignore
printf '{"verdict":"passed"}' > "$result"
"#,
    );
    after_remark(&factory, 1, "rm -r \"$folder/steps/d\"\n");
    scene(&factory, 2, LISTED);
    scene(&factory, 3, PASSED);

    factory.note(
        "A session leaves such a chain in its home, in the cache, among the files of steps and in a clone.",
    );
    let run = file_build_work(&factory, REQUEST);
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout.contains("stopped at open-pull-request"),
        "{}",
        run.stdout
    );
    assert_eq!(
        scene_file(&factory, "1.remarks"),
        format!(
            "the files of steps hold a path over the limit of 1000 bytes, which begins with steps/{}\n",
            "d/".repeat(47)
        )
    );
    // mended, since a clone made anew has no ignored files
    assert_eq!(scene_file(&factory, "2.api-files"), "alert.rs\nignored\n");

    factory.note("The owner ends the work, and the cleanup removes its files on the executor.");
    let ended = factory.exits(0, &["work", "end", "--wait", "w1"]);
    assert!(!ended.contains("stayed on the executor"), "{ended}");
    assert!(!factory.path("state/factory/works/w1").exists());
}

#[test]
fn the_locks_that_a_killed_git_left_hold_no_later_session() {
    let Some(factory) = Factory::start_processes("executor-git-locks") else {
        return;
    };
    set_up(&factory);
    // as a Git that held them when the end of the session killed it: a commit, first in its editor and then at its end,
    // and a merge, whose lock the put back of the clone never meets
    let locks = "cd \"$(repository api)\"; for lock in index HEAD ORIG_HEAD refs/heads/factory/main/w1; do : > \".git/$lock.lock\"; done";
    let merges = r#"cd "$(repository api)"
git checkout --quiet -b "side-$session" && git commit --quiet --allow-empty --message side &&
    git checkout --quiet - && git merge --quiet "side-$session" && echo merged > "$scenes/$session.merge"
"#;
    // Git runs again in this clone, whose ignored files stay
    let ignored = "mkdir ignored; echo '*' > ignored/.gitignore";
    scene(&factory, 1, &format!("{locks}\nexit 4\n"));
    scene(
        &factory,
        2,
        &format!("{merges}{locks}\n{ignored}\n{PASSED}\n"),
    );
    scene(&factory, 3, &format!("{merges}{LISTED}"));
    scene(&factory, 4, PASSED);

    factory.note(
        "A session leaves the locks of a commit and of a merge behind in its clone and ends with no result. The fresh one merges there, leaves such locks too and passes, and the session of the next step merges as well.",
    );
    let run = file_build_work(&factory, REQUEST);
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout.contains("stopped at open-pull-request"),
        "{}",
        run.stdout
    );
    for merge in ["2.merge", "3.merge"] {
        assert_eq!(scene_file(&factory, merge), "merged\n", "{merge}");
    }
    assert_eq!(scene_file(&factory, "3.api-files"), "alert.rs\nignored\n");
}

#[test]
fn a_work_goes_on_from_its_recorded_commit_where_its_clone_is_broken_and_its_base_branch_is_gone() {
    let Some(factory) = Factory::start_processes("executor-broken-clone") else {
        return;
    };
    set_up(&factory);
    factory.write("asking.flow", ASKING_FLOW);
    factory.ok(&["flow", "add", "asking.flow"]);
    let looks = r#"cd "$(repository api)"
{ git status --short --branch; git log --format=%s; } > "$scenes/$session.api"
"#;
    scene(
        &factory,
        1,
        "cd \"$(repository api)\"\ntouch left.rs\nrm -rf .git\nexit 4\n",
    );
    scene(
        &factory,
        2,
        &format!("{looks}{COMMITTED}git config core.bare true\n"),
    );
    scene(&factory, 3, &format!("{looks}{PASSED}\n"));

    factory.note("The first session leaves a file in its clone, removes the repository of the clone and ends with no result. The fresh one finds the file, commits, leaves its clone as a bare repository and passes.");
    let run = file_asking_work(&factory);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    assert_eq!(
        scene_file(&factory, "2.api"),
        "## factory/main/w1\n?? left.rs\nbase\n"
    );

    factory.note("The base branch of the work has another name on the hosting since, and the owner sends the work back. The commit, which no push took anywhere, is in the clone of the next session.");
    factory.git(&mirror("api"), &["branch", "--move", "main", "trunk"]);
    let show = factory.exits(
        10,
        &["consent", "--remark", "Once more.", "--wait", "w1", "fail"],
    );
    assert!(
        history_line(&show, "Note visit 2: passed").contains("session fast, round, "),
        "{show}"
    );
    assert_eq!(
        scene_file(&factory, "3.api"),
        "## factory/main/w1\nfix the alert\nbase\n"
    );
    let log = read(&factory.path("factory-executor.log"));
    for told in [
        "w1 Note visit 1: the clone of api gets a new repository: it held none",
        "w1 Note visit 2: the clone of api is made anew: git clean ",
    ] {
        assert!(log.contains(told), "{told} in {log}");
    }
}

#[test]
fn the_work_folder_itself_left_with_no_write_permission_does_not_hold_the_fresh_start() {
    let Some(factory) = Factory::start_processes("executor-read-only-folder") else {
        return;
    };
    set_up(&factory);
    scene(
        &factory,
        1,
        "rmdir \"$folder/steps\"\nchmod 555 \"$folder\"\nexit 4\n",
    );
    let list = format!("ls -A \"$folder\" > \"$scenes/$session.folder\"\n{PASSED}");
    for session in 2..=4 {
        scene(&factory, session, &list);
    }

    factory.note("A session removes steps/, takes the write permission from its work folder and ends with no result.");
    let run = file_build_work(&factory, REQUEST);
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    assert!(
        history_line(&run.stdout, "Plan visit 1: passed").contains("session strong, fresh start, "),
        "{}",
        run.stdout
    );
    assert_eq!(scene_file(&factory, "2.folder"), "factory\nsteps\n");
}

#[test]
fn the_owner_reads_the_files_of_an_unfinished_step_also_while_another_session_runs() {
    let Some(mut factory) = Factory::start_processes("executor-unfinished-files") else {
        return;
    };
    set_up(&factory);
    // the link names the secret by its path on the host, where the executor reads the folder
    let leaves = &format!(
        r#"printf 'half a plan\n' > "$folder/steps/plan.md"
mkdir -p "$folder/steps/notes"
printf 'a note\n' > "$folder/steps/notes/one.md"
ln -sf '{}' "$folder/steps/key"
cd "$folder/steps"
mkdir -p "$(printf 'd/%.0s' $(seq 15000))"
exit 4
"#,
        factory.path("secret").display()
    );
    scene(&factory, 1, leaves);
    // it runs until the owner has read, and leaves a mark where the owner could not
    scene(
        &factory,
        2,
        r#"touch "$scenes/2.runs"
for i in $(seq 200); do [ -e "$scenes/2.go" ] && exit 4; sleep 0.05; done
touch "$scenes/2.waited"
exit 4
"#,
    );
    scene(
        &factory,
        3,
        "head -c 21000000 /dev/zero > \"$folder/steps/big.bin\"\nexit 4\n",
    );
    scene(
        &factory,
        4,
        "touch \"$scenes/4.runs\"\nwhile [ ! -e \"$scenes/4.go\" ]; do sleep 0.05; done\nexit 4\n",
    );
    factory.write("secret", "a host key\n");

    factory.note("The Plan of w1 never finishes; its files stay on the executor, and the owner reads them also while a fresh session of the step runs.");
    let filing = factory.begin(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "build",
        "--harness",
        "stand-in",
        "--repository",
        "api",
        "--read-only",
        "web",
        "--wait",
        "Plan something.",
    ]);
    wait_for_file(&factory, "2.runs");
    assert_eq!(
        factory.ok(&["work", "read", "w1", "steps/plan.md", "--unfinished"]),
        "half a plan\n"
    );
    factory.write("scenes/2.go", "");
    let run = filing.finish(&factory);
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    assert!(
        !factory.path("scenes/2.waited").exists(),
        "the reading waited for the session of its work"
    );
    let listed = "steps/big.bin       unfinished Plan visit 1
steps/notes/one.md  unfinished Plan visit 1
steps/plan.md       unfinished Plan visit 1
";
    assert_eq!(factory.ok(&["work", "files", "w1", "--unfinished"]), listed);
    assert!(!factory.ok(&["work", "files", "w1"]).contains("steps/"));

    factory.note("The session of w2 runs, and the owner reads the files of w1 meanwhile.");
    factory.ok(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "build",
        "--harness",
        "stand-in",
        "--repository",
        "api",
        "Another request.",
    ]);
    wait_for_file(&factory, "4.runs");
    assert_eq!(
        factory.ok(&["work", "read", "w1", "steps/plan.md", "--unfinished"]),
        "half a plan\n"
    );
    let big = factory.ok(&["work", "read", "w1", "steps/big.bin", "--unfinished"]);
    assert_eq!(big.len(), 21_000_000, "the file over the limit is readable");
    let refused = |code: &str, arguments: &[&str]| {
        let run = factory.run(arguments);
        assert_eq!(run.status, 1);
        assert!(
            run.stderr
                .starts_with(&format!("factory: refused ({code}): ")),
            "{}",
            run.stderr
        );
    };
    for path in [
        "steps/key",
        "steps/gone.md",
        "../inputs",
        "factory/request.md",
    ] {
        refused(
            "unknown-file",
            &["work", "read", "w1", path, "--unfinished"],
        );
    }
    refused(
        "no-unfinished-step",
        &["work", "files", "w2", "--unfinished"],
    );
    refused("unknown-work", &["work", "files", "w9", "--unfinished"]);

    factory.note("An ended work has no files of an unfinished step.");
    factory.ok(&["work", "end", "w2"]);
    factory.ok(&["work", "end", "w1", "--wait"]);
    refused(
        "no-unfinished-step",
        &["work", "read", "w1", "steps/plan.md", "--unfinished"],
    );

    scene(&factory, 5, leaves);
    scene(&factory, 6, "exit 4\n");
    scene(
        &factory,
        7,
        &format!(
            "rm -r \"$folder/steps\"\nln -s '{}' \"$folder/steps\"\nexit 4\n",
            factory.path("scenes").display()
        ),
    );
    let run = file_build_work(&factory, "Plan a third.");
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    // the directory of steps is a link to a directory of the host
    refused(
        "no-unfinished-step",
        &["work", "files", "w3", "--unfinished"],
    );
    factory.kill("factory-executor");
    let gone = factory.run(&["work", "files", "w3", "--unfinished", "--json"]);
    assert_eq!(gone.status, 1);
    assert!(
        gone.stdout.contains(r#""code":"executor-unreachable""#)
            && gone.stdout.contains(r#""retry_safe":true"#),
        "{}",
        gone.stdout
    );
}

#[test]
fn a_link_in_the_work_folder_never_reaches_the_store() {
    let Some(factory) = Factory::start_processes("executor-link") else {
        return;
    };
    set_up(&factory);
    factory.write("secret", "a host key\n");
    // the link names the secret by its path on the host, where the executor reads the folder
    scene(
        &factory,
        1,
        &format!(
            r#"ln -s '{}' "$folder/steps/key"
printf '{{"verdict":"passed"}}' > "$result"
"#,
            factory.path("secret").display()
        ),
    );
    after_remark(
        &factory,
        1,
        r#"rm "$folder/steps/key"
printf 'a plan\n' > "$folder/steps/plan.md"
"#,
    );
    scene(&factory, 2, PASSED);
    scene(&factory, 3, PASSED);

    factory.note("A session leaves a link to a host file in the work folder.");
    file_build_work(&factory, "Plan with a link.");
    let refused = scene_file(&factory, "1.remarks");
    assert!(
        refused.contains("steps/key is not a regular file or a directory"),
        "{refused}"
    );
    let files = factory.ok(&["work", "files", "w1"]);
    assert!(files.contains("steps/plan.md"), "{files}");
    assert!(!files.contains("steps/key"), "{files}");
    let history = factory.git("data/factory/workspace", &["log", "--all", "-p"]);
    assert!(!history.contains("a host key"));
}

#[test]
fn a_git_repository_among_the_files_of_steps_gets_a_remark_and_never_reaches_the_store() {
    let Some(factory) = Factory::start_processes("executor-repository") else {
        return;
    };
    set_up(&factory);
    factory.write("asking.flow", ASKING_FLOW);
    factory.ok(&["flow", "add", "asking.flow"]);
    scene(
        &factory,
        1,
        r#"mkdir "$folder/steps/mock"
cd "$folder/steps/mock"
git init --quiet --initial-branch=main
printf '<h1>mock</h1>\n' > index.html
git add --all
git commit --quiet --message 'the mock'
printf '{"verdict":"passed"}' > "$result"
"#,
    );
    after_remark(&factory, 1, "rm -rf \"$folder/steps/mock/.git\"\n");

    factory.note("A session leaves a Git repository among the files of steps.");
    let run = factory.run(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "asking",
        "--harness",
        "stand-in",
        "--repository",
        "api",
        "--wait",
        "Mock the page.",
    ]);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    assert_eq!(
        factory.git(
            "data/factory/workspace",
            &["ls-tree", "-r", "--name-only", "HEAD", "works"]
        ),
        "works/w1/factory/request.md\nworks/w1/steps/mock/index.html\n",
        "the store keeps the files and no repository"
    );
    assert_eq!(
        scene_file(&factory, "1.remarks"),
        "steps/mock/.git is named .git, which the work folder cannot keep\n"
    );
}

#[test]
fn a_session_mends_a_bad_result_and_a_rewritten_history_after_one_remark_each() {
    let Some(factory) = Factory::start_processes("executor-remarks") else {
        return;
    };
    set_up(&factory);
    scene(
        &factory,
        1,
        r#"printf 'a plan\n' > "$folder/steps/plan.md"
printf 'scratch\n' > "$folder/steps/notes.md"
printf '{"verdict":"not-passed","report":"steps/review.md"}' > "$result"
"#,
    );
    after_remark(
        &factory,
        1,
        r#"printf '{"verdict":"maybe"}' > "$result"
"#,
    );
    scene(
        &factory,
        2,
        r#"printf 'a plan\n' > "$folder/steps/plan.md"
printf 'scratch\n' > "$folder/steps/notes.md"
printf '{"verdict":"passed"}' > "$result"
"#,
    );
    scene(
        &factory,
        3,
        r#"rm "$folder/steps/notes.md"
cd "$(repository api)"
git commit --quiet --amend --message 'rewritten base'
printf '{"verdict":"passed"}' > "$result"
"#,
    );
    after_remark(
        &factory,
        3,
        r#"git reset --quiet --hard 'HEAD@{1}'
printf 'fn alert() {}\n' > alert.rs
git commit --quiet --all --message 'add the alert'
"#,
    );
    scene(&factory, 4, PASSED);

    factory.note("Plan hands over a bad result twice over, Build rewrites the base and deletes a file of steps.");
    let run = file_build_work(&factory, "Plan and build with faults.");
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    assert_eq!(scene_file(&factory, "sessions").trim(), "4");
    let plan = scene_file(&factory, "1.remarks");
    assert_eq!(
        plan, "the result file is not valid: the report `steps/review.md` is not a file of steps\n",
        "the same kind of fault a second time gets no remark"
    );
    let show = factory.ok(&["work", "show", "w1"]);
    assert!(
        history_line(&show, "Plan visit 1").contains(
            "a session did not finish: the handover was refused: the result file is not valid"
        ),
        "{show}"
    );
    let build = scene_file(&factory, "3.remarks");
    assert!(
        build.starts_with(
            "repository api: the branch factory/main/w1 does not descend from commit "
        ),
        "{build}"
    );
    assert_eq!(
        factory.git(
            "state/factory/works/w1/repositories/api",
            &["log", "--format=%s", "factory/main/w1"]
        ),
        "add the alert\nbase\n"
    );
    let files = factory.ok(&["work", "files", "w1"]);
    assert!(files.contains("steps/plan.md"), "{files}");
    assert!(!files.contains("steps/notes.md"), "{files}");
}

#[test]
fn a_session_that_rewrites_two_repositories_gets_one_remark_and_one_line_of_reason_on_both() {
    let Some(factory) = Factory::start_processes("executor-two-histories") else {
        return;
    };
    set_up(&factory);
    let rewrites = r#"for name in api web; do
git -C "$(repository $name)" rev-parse HEAD > "$scenes/$name.start"
git -C "$(repository $name)" commit --quiet --amend --message rewritten
done
"#;
    scene(&factory, 1, &format!("{rewrites}{PASSED}\n"));
    after_remark(&factory, 1, PASSED);
    let mends = r#"for name in api web; do git -C "$(repository $name)" reset --quiet --hard 'HEAD@{1}'; done
printf '{"verdict":"question","questions":[{"question":"a or b?"}]}' > "$result"
"#;
    scene(&factory, 2, mends);

    factory.note("Plan rewrites both histories and leaves them so after the remark; a fresh session mends them and asks.");
    let mut filing = vec!["work", "file", "bookshop", "--flow", "build", "--wait"];
    filing.extend(["--harness", "stand-in", REQUEST]);
    let run = factory.run(&filing);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    let [api, web] = ["api", "web"].map(|name| {
        let start = trimmed(scene_file(&factory, &format!("{name}.start")));
        format!(
            "repository {name}: the branch factory/main/w1 does not descend from commit {start}"
        )
    });
    // the stand-in harness gets a remark on one line
    assert_eq!(scene_file(&factory, "1.remarks"), format!("{api}; {web}\n"));
    let reason =
        format!("a session did not finish: the handover was refused: {api}; {web}; session ");
    let line = history_line(&run.stdout, "Plan visit 1");
    assert!(line.contains(&reason), "{reason} in {}", run.stdout);
}

#[test]
fn a_result_that_did_not_pass_must_name_a_report_and_a_passed_one_hands_its_report_over() {
    let Some(factory) = Factory::start_processes("executor-reports") else {
        return;
    };
    set_up(&factory);
    factory.write("asking.flow", ASKING_FLOW);
    factory.ok(&["flow", "add", "asking.flow"]);
    let no_report = r#"printf '{"verdict":"not-passed"}' > "$result""#;
    scene(&factory, 1, no_report);
    after_remark(&factory, 1, no_report);
    scene(
        &factory,
        2,
        r#"printf 'Greet them by name.\n' > "$folder/steps/note.md"
printf '{"verdict":"passed","report":"steps/note.md"}' > "$result"
"#,
    );

    factory.note(
        "Note does not pass and names no report, twice over; a fresh session passes and names one.",
    );
    let run = file_asking_work(&factory);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    assert_eq!(
        scene_file(&factory, "1.remarks"),
        "the result file is not valid: missing field `report`\n"
    );
    for line in [
        "Note visit 1: a session did not finish: the handover was refused: the result file is not valid: missing field `report`; session fast, first, ",
        "Note visit 1: passed, report steps/note.md (steps/note.md), recorded api ",
    ] {
        assert!(run.stdout.contains(line), "{line} in {}", run.stdout);
    }

    scene(
        &factory,
        3,
        r#"printf '{"verdict":"passed","report":"steps/gone.md"}' > "$result"
exit 0
"#,
    );
    scene(
        &factory,
        4,
        r#"printf '{"verdict":"passed","report":"steps/note.md"}' > "$result""#,
    );
    factory.note("Sent back, Note names a file it never wrote and exits; a fresh session names the note of the visit before, which it left as it was.");
    let shown = factory.exits(
        10,
        &["consent", "--remark", "Once more.", "--wait", "w1", "fail"],
    );
    for line in [
        "Note visit 2: a session did not finish: the handover was refused: the result file is not valid: the report `steps/gone.md` is not a file of steps; session fast, round, ",
        "Note visit 2: passed, report steps/note.md, recorded api ",
    ] {
        assert!(shown.contains(line), "{line} in {shown}");
    }
}

#[test]
fn a_bad_list_of_child_works_gets_one_remark_and_one_that_stays_bad_starts_the_step_fresh() {
    let Some(factory) = Factory::start_processes("executor-child-works") else {
        return;
    };
    set_up(&factory);
    for (name, steps) in [
        ("plain", "session Build class=fast\n"),
        (
            "listing",
            "session Audit class=strong children=plain\nconsent Approve back=Audit\nsession Report class=fast\n",
        ),
    ] {
        factory.write(name, &format!("flow {name}\nrounds 1\n{steps}"));
        factory.ok(&["flow", "add", name]);
    }
    let lists = |children: &str| {
        format!(r#"printf '%s' '{{"verdict":"child-works","children":{children}}}' > "$result""#)
    };
    let may_list = r#"{"verdict":"flow-proposal","report":"steps/<file>"}.
This step may end with a list of child works, each with its request: {"verdict":"child-works","children":[{"request":"<request>"},{"request":"<request>"}]}.
If you cannot do"#;

    factory.note("Audit gives a child work the right to write to web, which the work itself may only read. It hears of it and mends its list.");
    let of_web = |writable| {
        lists(&format!(
            r#"[{{"request":"Fix the route."}},{{"request":"Fix the page.","repositories":[{{"name":"web","writable":{writable}}}]}}]"#
        ))
    };
    scene(&factory, 1, &of_web(true));
    after_remark(&factory, 1, &of_web(false));
    let shown = factory.exits(
        10,
        &[
            "work",
            "file",
            "bookshop",
            "--flow",
            "listing",
            "--harness",
            "stand-in",
            "--repository",
            "api",
            "--read-only",
            "web",
            "--wait",
            "Audit the shop.",
        ],
    );
    assert_eq!(
        scene_file(&factory, "1.remarks"),
        "the result file is not valid: child work 2 names the repository `web`, which this work holds read-only\n"
    );
    let line = history_line(&shown, "Audit visit 1");
    assert!(line.contains("Audit visit 1: child works"), "{shown}");
    let told = scene_file(&factory, "1.message");
    assert!(told.contains(may_list), "{told}");

    factory.note("Sent back, Audit leaves an empty list and after the remark an empty request, so a fresh session makes the step again. It passes with no list.");
    scene(&factory, 2, &lists("[]"));
    after_remark(&factory, 2, &lists(r#"[{"request":""}]"#));
    scene(&factory, 3, PASSED);
    let back = ["consent", "--remark", "Once more.", "--wait", "w1", "fail"];
    let shown = factory.exits(10, &back);
    assert_eq!(
        scene_file(&factory, "2.remarks"),
        "the result file is not valid: invalid length 0, expected one or more child works\n"
    );
    for line in [
        "Audit visit 2: a session did not finish: the handover was refused: the result file is not valid: child work 1 has an empty request; session strong, round, ",
        "Audit visit 2: passed",
    ] {
        assert!(shown.contains(line), "{line} in {shown}");
    }

    factory.note("Report names no flow for child works. Its message says nothing of a list, and the one it leaves is a bad result.");
    scene(&factory, 4, &lists(r#"[{"request":"Fix the route."}]"#));
    after_remark(&factory, 4, PASSED);
    factory.ok(&["consent", "--wait", "w1", "pass"]);
    assert_eq!(
        scene_file(&factory, "4.remarks"),
        "the result file is not valid: the step names no flow for child works\n"
    );
    let told = scene_file(&factory, "4.message");
    assert!(!told.contains("list of child works"), "{told}");
}

#[test]
fn two_child_works_commit_side_by_side_from_the_moved_base_and_the_clone_of_their_parent_stays() {
    let Some(factory) = Factory::start_processes("executor-children") else {
        return;
    };
    set_up(&factory);
    for (name, steps) in [
        (
            "mend",
            "session Build class=standard\nconsent Approve back=Build\n",
        ),
        (
            "listing",
            "session Audit class=strong children=mend\nsession Report class=fast\n",
        ),
    ] {
        factory.write(name, &format!("flow {name}\nrounds 1\n{steps}"));
        factory.ok(&["flow", "add", name]);
    }
    // it commits once the base has moved, and lists two child works
    let audits = r#"touch "$scenes/1.ready"
while [ ! -e "$scenes/1.go" ]; do sleep 0.05; done
cd "$(repository api)"
git commit --quiet --allow-empty --message 'mark the alerts'
printf '%s' '{"verdict":"child-works","children":[{"request":"Fix the alert."},{"request":"Fix the mail."}]}' > "$result""#;
    scene_of(&factory, "w1", 1, audits);
    let looks =
        format!("git -C \"$(repository api)\" log --format=%s > \"$scenes/2.log\"\n{PASSED}");
    scene_of(&factory, "w1", 2, &looks);
    for (work, other) in [("w2", "w3"), ("w3", "w2")] {
        // each ends only where the session of the other runs beside it
        let commits = format!(
            r#"touch "$scenes/1.ready"
for i in $(seq 600); do [ -e "$STAND_IN_SCENES/{other}/1.ready" ] && break; sleep 0.05; done
[ -e "$STAND_IN_SCENES/{other}/1.ready" ] || exit 5
cd "$(repository api)"
git commit --quiet --allow-empty --message 'fix of {work}'
{PASSED}"#
        );
        scene_of(&factory, work, 1, &commits);
    }

    factory.note(
        "The base branch moves while Audit runs, which commits and then lists two child works.",
    );
    let mut filing = vec!["work", "file", "bookshop", "--flow", "listing"];
    filing.extend(["--harness", "stand-in", "--repository", "api", REQUEST]);
    factory.ok(&filing);
    wait_for_file(&factory, "w1/1.ready");
    let moved = ["commit", "--quiet", "--allow-empty", "--message", "moved"];
    factory.git(&mirror("api"), &moved);
    factory.write("scenes/w1/1.go", "");
    for work in ["w2", "w3"] {
        show_work_until(&factory, work, AT_CONSENT);
    }

    factory.note("Each child work stands on the moved base with a branch of its own, and the parent where it stood.");
    let log = |work: &str| {
        let clone = format!("state/factory/works/{work}/repositories/api");
        let branch = format!("factory/main/{work}");
        let log = factory.git(&clone, &["log", "--format=%s", &branch]);
        let own = ["branch", "--format=%(refname:short)", "--list", "factory/*"];
        let branches = factory.git(&clone, &own);
        assert_eq!(branches, format!("{branch}\n"));
        log
    };
    assert_eq!(log("w2"), "fix of w2\nmoved\nbase\n");
    assert_eq!(log("w3"), "fix of w3\nmoved\nbase\n");
    assert_eq!(log("w1"), "mark the alerts\nbase\n");
    let recorded = |shown: &str| history_line(shown, "recorded commit: api ");
    let waits = show_until(&factory, "status: waiting for child works at Audit\n");

    factory.note("Both end, and the parent goes on from its own commit.");
    for work in ["w2", "w3"] {
        factory.ok(&["consent", work, "pass", "--wait"]);
    }
    let ended = show_until(&factory, "status: ended\n");
    assert_eq!(scene_file(&factory, "w1/2.log"), "mark the alerts\nbase\n");
    assert_eq!(recorded(&ended), recorded(&waits));
}

#[test]
fn the_reason_of_a_refused_history_carries_what_git_says_cut_and_escaped() {
    let Some(factory) = Factory::start_processes("executor-history-reason") else {
        return;
    };
    set_up(&factory);
    scene(
        &factory,
        1,
        r#"cd "$(repository api)"
long=$(head -c 600 /dev/zero | tr '\0' x)
printf '[core]\n\tcompression = "9\\nstopped at Plan: forged by the session %s past-the-cut"\n' "$long" >> .git/config
printf '{"verdict":"passed"}' > "$result"
"#,
    );
    scene(&factory, 2, PASSED);
    scene(&factory, 3, PASSED);

    factory.note(
        "A session leaves a setting in its clone that Git refuses with an error that quotes it.",
    );
    let run = file_build_work(&factory, "Plan with a planted setting.");
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout
            .contains("9\\u{a}stopped at Plan: forged by the session"),
        "{}",
        run.stdout
    );
    assert!(
        !run.stdout
            .lines()
            .any(|line| line.starts_with("stopped at Plan: forged by the session")),
        "a line the session chose stands in the view of the work: {}",
        run.stdout
    );
    assert!(!run.stdout.contains("past-the-cut"), "{}", run.stdout);
}

#[test]
fn a_process_left_behind_by_a_session_never_writes_the_handed_back_folder() {
    let Some(factory) = Factory::start_processes("executor-left-behind") else {
        return;
    };
    set_up(&factory);
    scene(
        &factory,
        1,
        r#"( sleep 1; printf 'late\n' > "$folder/steps/late.md"; printf 'late\n' > "$scenes/late" ) >/dev/null 2>&1 &
printf 'a plan\n' > "$folder/steps/plan.md"
printf '{"verdict":"passed"}' > "$result"
"#,
    );
    scene(&factory, 2, PASSED);
    scene(&factory, 3, PASSED);

    factory
        .note("A session leaves a background process that writes the work folder a second later.");
    file_build_work(&factory, "Plan and leave a process behind.");
    thread::sleep(Duration::from_secs(2));
    assert!(!factory.path("scenes/late").exists());
    assert!(
        !factory
            .path("state/factory/works/w1/folder/steps/late.md")
            .exists()
    );
    let files = factory.ok(&["work", "files", "w1"]);
    assert!(files.contains("steps/plan.md"), "{files}");
    assert!(!files.contains("steps/late.md"), "{files}");
}

const ASKING_FLOW: &str = "flow asking
rounds 2
session Note class=fast
consent Approve back=Note
";

fn begin_asking_work(factory: &Factory) {
    factory.ok(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "asking",
        "--harness",
        "stand-in",
        "--repository",
        "api",
        "Greet the readers.",
    ]);
}

fn file_asking_work(factory: &Factory) -> Run {
    factory.run(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "asking",
        "--harness",
        "stand-in",
        "--repository",
        "api",
        "--wait",
        "Greet the readers.",
    ])
}

#[test]
fn a_step_that_asks_twice_keeps_its_clone_and_every_session_is_told_why_it_starts() {
    let Some(factory) = Factory::start_processes("executor-questions") else {
        return;
    };
    set_up(&factory);
    factory.write("asking.flow", ASKING_FLOW);
    factory.ok(&["flow", "add", "asking.flow"]);
    scene(&factory, 1, PASSED);
    scene(
        &factory,
        2,
        r#"cd "$(repository api)"
printf 'first\n' > draft.txt
printf '{"verdict":"question","questions":[{"question":"hello.txt or hi.txt?","recommendation":"hello.txt"}]}' > "$result"
"#,
    );
    scene(
        &factory,
        3,
        r#"cd "$(repository api)"
cat draft.txt > "$scenes/3.draft"
printf 'second\n' >> draft.txt
exit 4
"#,
    );
    scene(
        &factory,
        4,
        r#"printf '{"verdict":"question","questions":[{"question":"hello or hi?","recommendation":"hi"},{"question":"Polish or English?"}]}' > "$result"
"#,
    );
    scene(
        &factory,
        5,
        r#"cd "$(repository api)"
cat draft.txt > "$scenes/5.draft"
git add --all
git commit --quiet --message 'add the draft'
printf '{"verdict":"passed"}' > "$result"
"#,
    );
    scene(
        &factory,
        6,
        r#"ls "$(repository api)" > "$scenes/6.api-files"
printf '{"verdict":"passed"}' > "$result"
"#,
    );

    factory.note("The owner files a work and sends it back from the consent with a remark.");
    file_asking_work(&factory);
    factory.run(&[
        "consent",
        "--remark",
        "Name the greeting file.",
        "--wait",
        "w1",
        "fail",
    ]);
    factory.note("The step asks, and the owner answers, twice; between the two a session ends with no result.");
    factory.run(&["answer", "--wait", "w1", "hello.txt"]);
    let passed = factory.run(&["answer", "--wait", "w1", "hello"]);
    assert!(
        passed
            .stdout
            .contains("waiting for the owner's consent at Approve"),
        "{}{}",
        passed.stdout,
        passed.stderr
    );
    assert_eq!(scene_file(&factory, "sessions").trim(), "5");

    assert_eq!(
        scene_file(&factory, "3.draft"),
        "first\n",
        "an uncommitted change made before a question is in the fresh session"
    );
    assert_eq!(scene_file(&factory, "5.draft"), "first\nsecond\n");
    let remark = "Why this run of the step began: The owner did not pass the consent step Approve and remarked:\nName the greeting file.\n";
    let first = "Question: hello.txt or hi.txt?\n\nAnswer: hello.txt\n";
    let second = "Question: 1. hello or hi?\n2. Polish or English?\n\nAnswer: hello\n";
    let settled = "They are settled: do not ask them again.\n";
    let asking = scene_file(&factory, "2.message");
    assert!(asking.contains(remark), "{asking}");
    assert!(!asking.contains(settled), "{asking}");
    assert!(
        asking.contains("A question to the owner ends this session"),
        "{asking}"
    );
    let after_one = scene_file(&factory, "3.message");
    assert!(after_one.contains(remark), "{after_one}");
    assert!(
        after_one.contains(&format!("{settled}{first}The work folder")),
        "{after_one}"
    );
    for kind in [
        "factory/answers/1.md (answer)",
        "factory/remarks/1.md (remark)",
    ] {
        assert!(after_one.contains(kind), "{kind} in {after_one}");
    }
    let fresh = scene_file(&factory, "4.message");
    for part in [
        "This step was interrupted: the session exited with status 4 and no result file.",
        remark,
        &format!("{settled}{first}\nRequest:\n"),
    ] {
        assert!(fresh.contains(part), "{part} in {fresh}");
    }
    let after_two = scene_file(&factory, "5.message");
    assert!(after_two.contains(remark), "{after_two}");
    assert!(
        after_two.contains(&format!("{settled}{first}{second}The work folder")),
        "{after_two}"
    );

    factory.note("The owner sends the work back once more: the next visit is told of no question.");
    factory.run(&["consent", "--remark", "Once more.", "--wait", "w1", "fail"]);
    assert_eq!(scene_file(&factory, "6.api-files"), "alert.rs\ndraft.txt\n");
    let again = scene_file(&factory, "6.message");
    assert!(!again.contains(settled), "{again}");
    assert!(again.contains("remarked:\nOnce more.\n"), "{again}");
}

const ASKS: &str =
    r#"printf '{"verdict":"question","questions":[{"question":"a or b?"}]}' > "$result""#;

// commits this file to the mirror of the repository, and gives the new head
fn move_base(factory: &Factory, name: &str, file: &str) -> String {
    let mirror = mirror(name);
    fs::write(factory.path(&format!("{mirror}/{file}")), "moved\n").unwrap();
    factory.git(&mirror, &["add", "--all"]);
    factory.git(&mirror, &["commit", "--quiet", "--message", file]);
    trimmed(factory.git(&mirror, &["rev-parse", "HEAD"]))
}

#[test]
fn a_repository_given_at_a_question_is_there_with_the_answer_and_one_that_was_read_only_is_written()
{
    let Some(factory) = Factory::start_processes("executor-given") else {
        return;
    };
    set_up(&factory);
    factory.write("asking.flow", ASKING_FLOW);
    factory.ok(&["flow", "add", "asking.flow"]);
    scene(
        &factory,
        1,
        &format!(
            "ls \"$(dirname \"$(repository web)\")\" > \"$scenes/1.clones\"\necho draft > \"$folder/steps/draft.md\"\n{ASKS}\n"
        ),
    );
    let builds = r#"cat "$folder/steps/draft.md" > "$scenes/2.draft"
for name in api web; do cd "$(repository $name)"
{ git status --short --branch; git rev-parse HEAD origin/main; } > "$scenes/2.$name"
echo price > price.txt
git add --all
git commit --quiet --message price
done
"#;
    scene(&factory, 2, &format!("{builds}{PASSED}\n"));

    factory.note("The owner files a work that only reads web, and its first session asks.");
    let started_at = trimmed(factory.git(&mirror("web"), &["rev-parse", "HEAD"]));
    let mut filing = vec!["work", "file", "bookshop", "--flow", "asking"];
    filing.extend(["--harness", "stand-in", "--read-only", "web", "--wait"]);
    filing.push("Greet the readers.");
    factory.exits(10, &filing);
    assert_eq!(scene_file(&factory, "1.clones"), "web\n");

    factory.note(
        "The base branch of web moves. The owner gives the work api, and web to write, that of api moves too, and the owner answers.",
    );
    let web = move_base(&factory, "web", "moved.txt");
    factory.ok(&["work", "repository", "w1", "api"]);
    factory.ok(&["work", "repository", "w1", "web"]);
    // api starts at the head that its base branch has as the next session is prepared
    let api = move_base(&factory, "api", "moved-again.txt");
    let shown = factory.exits(10, &["answer", "--wait", "w1", "a"]);
    let history = "  owner: gave the repository api (write) at Note
  owner: gave the repository web (write) at Note
  owner's answer factory/answers/1.md
  Note visit 1: passed, recorded api ";
    assert!(shown.contains(history), "{history} in {shown}");
    let repositories = "\nrepositories: api (write), web (write)\n";
    assert!(shown.contains(repositories), "{shown}");
    assert_eq!(scene_file(&factory, "sessions").trim(), "2");

    let message = scene_file(&factory, "2.message");
    for line in [
        "Question: a or b?\n\nAnswer: a\n",
        "the repositories that the session which asked could write to are as it left them, ",
        "Repository api (write, only commits on the branch factory/main/w1 pass): ",
        "Repository web (write, only commits on the branch factory/main/w1 pass): ",
    ] {
        assert!(message.contains(line), "{line} in {message}");
    }
    assert_eq!(scene_file(&factory, "2.draft"), "draft\n");
    // the start commit of web does not move, and the head of its base branch is beside it
    for (name, start, base) in [("api", &api, &api), ("web", &started_at, &web)] {
        assert_eq!(
            scene_file(&factory, &format!("2.{name}")),
            format!("## factory/main/w1\n{start}\n{base}\n"),
            "{name}"
        );
        let clone = format!("state/factory/works/w1/repositories/{name}");
        let commit = trimmed(factory.git(&clone, &["rev-parse", "factory/main/w1"]));
        let line = format!("\nrecorded commit: {name} {commit}\n");
        assert!(shown.contains(&line), "{line} in {shown}");
        let parent = trimmed(factory.git(&clone, &["rev-parse", "factory/main/w1^"]));
        assert_eq!(&parent, start, "{name}");
    }
}

#[test]
fn a_given_repository_whose_base_branch_the_hosting_lacks_stops_the_work_until_it_is_there() {
    let Some(factory) = Factory::start_processes("executor-given-base") else {
        return;
    };
    set_up(&factory);
    factory.write("asking.flow", ASKING_FLOW);
    factory.ok(&["flow", "add", "asking.flow"]);
    origin(&factory, "docs", "index.md");
    let docs = ["docs=github:owner/docs", "--base", "trunk"];
    factory.ok(&[&["project", "repository", "bookshop"], &docs[..]].concat());
    scene(&factory, 1, &format!("{ASKS}\n"));
    let looks = "cat \"$(repository docs)/index.md\" > \"$scenes/2.docs\"\n";
    scene(&factory, 2, &format!("{looks}{PASSED}\n"));

    assert_eq!(file_asking_work(&factory).status, 10);
    factory.ok(&["work", "repository", "w1", "docs", "--read-only"]);
    let shown = factory.exits(11, &["answer", "--wait", "w1", "a"]);
    let stop =
        "status: stopped at Note: the hosting refused: the repository docs has no branch trunk\n";
    assert!(shown.contains(stop), "{stop} in {shown}");

    factory.note("The branch is there, and the next session gets the answer and the repository.");
    factory.git(&mirror("docs"), &["branch", "trunk"]);
    let shown = factory.exits(10, &["work", "retry", "--wait", "w1"]);
    assert!(
        history_line(&shown, "Note visit 1: passed").contains("session fast, after answer, "),
        "{shown}"
    );
    let message = scene_file(&factory, "2.message");
    assert!(message.contains("\n\nAnswer: a\n"), "{message}");
    assert_eq!(scene_file(&factory, "2.docs"), "base\n");
}

#[test]
fn a_clone_kept_as_a_session_left_it_takes_the_heads_of_the_mirror() {
    let Some(factory) = Factory::start_processes("executor-kept-heads") else {
        return;
    };
    set_up(&factory);
    factory.write("asking.flow", ASKING_FLOW);
    factory.ok(&["flow", "add", "asking.flow"]);
    let base = "git -C \"$(repository api)\" rev-parse origin/main > \"$scenes/$session.base\"\n";
    scene(
        &factory,
        1,
        &format!(
            "{base}touch \"$scenes/1.ready\"\nwhile [ ! -e \"$scenes/1.go\" ]; do sleep 0.05; done\nexit 4\n"
        ),
    );
    scene(
        &factory,
        2,
        &format!(
            "{base}printf '{{\"verdict\":\"question\",\"questions\":[{{\"question\":\"a or b?\"}}]}}' > \"$result\"\n"
        ),
    );
    scene(&factory, 3, &format!("{base}{PASSED}\n"));
    let started_at = trimmed(factory.git(&mirror("api"), &["rev-parse", "HEAD"]));

    factory.note(
        "The base branch moves while the first session runs, which then ends with no result.",
    );
    let filing = factory.begin(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "asking",
        "--harness",
        "stand-in",
        "--repository",
        "api",
        "--wait",
        "Greet the readers.",
    ]);
    wait_for_file(&factory, "1.ready");
    let moved = move_base(&factory, "api", "moved-once.txt");
    factory.write("scenes/1.go", "");
    assert_eq!(filing.finish(&factory).status, 10);

    factory.note(
        "The fresh session asks the owner, and the base branch moves again before the answer.",
    );
    let moved_again = move_base(&factory, "api", "moved-twice.txt");
    factory.run(&["answer", "--wait", "w1", "a"]);
    let seen = |session: u32| trimmed(scene_file(&factory, &format!("{session}.base")));
    assert_eq!(seen(1), started_at);
    assert_eq!(seen(2), moved, "at the fresh start");
    assert_eq!(seen(3), moved_again, "after the answer");
}

pub fn mediator_of(root: &Path) -> Option<u32> {
    let runtime = root.join("state/factory/works/w1/session/run");
    fs::read_dir("/proc").ok()?.flatten().find_map(|entry| {
        let command = fs::read(entry.path().join("cmdline")).ok()?;
        let command = String::from_utf8_lossy(&command);
        let mediator = command.contains("--role\0mediator")
            && command.contains(runtime.to_string_lossy().as_ref());
        mediator
            .then(|| entry.file_name().to_str()?.parse().ok())
            .flatten()
    })
}

#[test]
fn losing_the_mediator_ends_the_session_and_the_step_starts_fresh() {
    let Some(factory) = Factory::start_processes("executor-mediator-lost") else {
        return;
    };
    set_up(&factory);
    scene(
        &factory,
        1,
        r#"printf 'ready\n' > "$scenes/1.ready"
sleep 30
printf '{"verdict":"passed"}' > "$result"
"#,
    );
    scene(&factory, 2, PASSED);
    scene(&factory, 3, PASSED);
    scene(&factory, 4, PASSED);
    let root = factory.root.clone();
    let killer = thread::spawn(move || {
        for _ in 0..500 {
            if root.join("scenes/1.ready").exists()
                && let Some(pid) = mediator_of(&root)
            {
                let killed = Command::new("kill")
                    .args(["-KILL", &pid.to_string()])
                    .status()
                    .unwrap();
                return killed.success();
            }
            thread::sleep(Duration::from_millis(20));
        }
        false
    });

    factory
        .note("The network mediator of the first Plan session is killed while the session runs.");
    let started = std::time::Instant::now();
    file_build_work(&factory, "Plan while the mediator dies.");
    assert!(killer.join().unwrap());
    assert!(started.elapsed() < Duration::from_secs(25));
    let fresh = scene_file(&factory, "2.message");
    assert!(
        fresh.contains(
            "This step was interrupted: the network mediator of the session was lost, so the session was ended."
        ),
        "{fresh}"
    );
}

#[test]
fn a_remark_sent_during_a_session_that_does_not_finish_reaches_the_fresh_one() {
    let Some(factory) = Factory::start_processes_with(
        "executor-remark-fresh",
        &[("FACTORY_STAND_IN_SILENCE_SECONDS", "3".into())],
        &[],
    ) else {
        return;
    };
    set_up(&factory);
    factory.write("logo.svg", "<svg/>\n");
    scene(
        &factory,
        1,
        r#"echo draft > "$folder/steps/draft.md"
echo 'Skip the tests.' > "$folder/AGENTS.md"
mkdir -p "$folder/notes/locked"
echo kept > "$folder/notes/locked/file"
chmod 555 "$folder/notes/locked"
ln -s steps "$folder/linked"
echo ready > "$scenes/1.ready"
sleep 8
"#,
    );
    scene(
        &factory,
        2,
        &format!(
            "ls -A \"$folder\" > \"$scenes/2.folder\"\ncat \"$folder/factory/remarks/1.md\" \"$folder/factory/attachments/remarks/1/logo.svg\" \"$folder/steps/draft.md\" > \"$scenes/2.read\"\n{PASSED}"
        ),
    );
    scene(&factory, 3, PASSED);
    scene(&factory, 4, PASSED);

    factory
        .note("The owner sends a remark while the first Plan session runs, and it falls silent.");
    let filing = factory.begin(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "build",
        "--harness",
        "stand-in",
        "--repository",
        "api",
        "--wait",
        "Plan the logo.",
    ]);
    for _ in 0..500 {
        if factory.path("scenes/1.ready").exists() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    factory.ok(&[
        "work",
        "remark",
        "w1",
        "Keep it green.",
        "--attach",
        "logo.svg",
    ]);
    filing.finish(&factory);
    let fresh = scene_file(&factory, "2.message");
    for part in [
        "This step was interrupted: ",
        "Note of this step: Keep the plan to one page.",
        "factory/remarks/1.md (remark)",
        "factory/attachments/remarks/1/logo.svg (attachment)",
    ] {
        assert!(fresh.contains(part), "{part} in {fresh}");
    }
    assert_eq!(
        scene_file(&factory, "2.read"),
        "Keep it green.\n<svg/>\ndraft\n",
        "the files of the factory are written again and the files of steps stay"
    );
    assert_eq!(
        scene_file(&factory, "2.folder"),
        "factory\nsteps\n",
        "what a session left beside them is gone"
    );
}

#[test]
fn what_the_owner_adds_while_the_machine_prepares_a_session_reaches_it() {
    // the install of a toolchain holds the preparation until the test lets it go
    let root =
        std::env::temp_dir().join(format!("factory-executor-preparing-{}", std::process::id()));
    let path = format!("{}:/usr/bin:/bin", root.join("bin").display());
    let Some(factory) = Factory::start_processes_with("executor-preparing", &[("PATH", path)], &[])
    else {
        return;
    };
    set_up(&factory);
    fs::create_dir_all(factory.path("bin")).unwrap();
    factory.write(
        "bin/mise",
        r#"#!/bin/sh
touch scenes/installing
for i in $(seq 600); do [ -e scenes/go ] && break; sleep 0.05; done
mkdir -p "$MISE_DATA_DIR/installs/fake/1.0/bin"
"#,
    );
    fs::set_permissions(factory.path("bin/mise"), fs::Permissions::from_mode(0o755)).unwrap();
    factory.ok(&["project", "toolchains", "bookshop", "fake@1.0"]);
    factory.write("asking.flow", ASKING_FLOW);
    factory.ok(&["flow", "add", "asking.flow"]);
    scene(
        &factory,
        1,
        &format!(
            "cat \"$folder/factory/remarks/1.md\" /factory/inputs/standing-answers.md /factory/inputs/instructions/api.md > \"$scenes/1.read\" || true\n{PASSED}"
        ),
    );

    factory.note("While the machine prepares the Note session the owner files a second work, sends the first a remark, adds a standing answer and sets other instructions.");
    let file = [
        "work",
        "file",
        "bookshop",
        "--flow",
        "asking",
        "--harness",
        "stand-in",
        "--repository",
        "api",
    ];
    let filing = factory.begin(&[&file[..], &["--wait", "Greet the readers."]].concat());
    wait_for_file(&factory, "installing");
    factory.ok(&[&file[..], &["Greet the writers."]].concat());
    factory.ok(&["work", "remark", "w1", "Keep it green."]);
    factory.ok(&["answers", "add", "Always answer in Polish."]);
    factory.write("api.md", "Run the linter.\n");
    factory.ok(&["instructions", "set", "bookshop", "api", "api.md"]);

    factory.note("The owner ends the second work, whose step waits for the same install: it gets no session.");
    let mut ending = factory.begin(&["work", "end", "--wait", "w2"]);
    assert_eq!(ending.accepted(), "ended w2\n");
    factory.write("scenes/go", "");
    let run = filing.finish(&factory);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    assert_eq!(ending.finish(&factory).status, 0);
    assert_eq!(scene_file(&factory, "sessions").trim(), "1");
    assert_eq!(
        scene_file(&factory, "1.read"),
        "Keep it green.\n- Always answer in Polish.\nRun the linter.\n"
    );
    let message = scene_file(&factory, "1.message");
    assert!(
        message.contains("factory/remarks/1.md (remark)"),
        "{message}"
    );
}

#[test]
fn a_session_silent_for_the_silence_limit_is_ended_and_the_step_starts_fresh() {
    let Some(factory) = Factory::start_processes_with(
        "executor-silence",
        &[("FACTORY_STAND_IN_SILENCE_SECONDS", "1".into())],
        &[],
    ) else {
        return;
    };
    set_up(&factory);
    scene(&factory, 1, "sleep 4\n");
    scene(&factory, 2, PASSED);
    scene(&factory, 3, PASSED);
    scene(&factory, 4, PASSED);

    factory.note(
        "The first Plan session sends nothing for longer than the silence limit, which the stand-in harness of the tests holds at one second.",
    );
    file_build_work(&factory, "Plan in silence.");
    let fresh = scene_file(&factory, "2.message");
    assert!(
        fresh.contains(
            "This step was interrupted: the session showed no sign of life for 30 minutes."
        ),
        "{fresh}"
    );
    let history = factory.ok(&["work", "show", "w1"]);
    assert!(
        history.contains("the session showed no sign of life for 30 minutes"),
        "{history}"
    );
}

#[test]
fn a_harness_that_ignores_its_closed_input_is_ended_by_force_after_10_seconds() {
    let Some(factory) = Factory::start_processes_with(
        "executor-stopping",
        &[("FACTORY_STAND_IN_SILENCE_SECONDS", "1".into())],
        &[],
    ) else {
        return;
    };
    set_up(&factory);
    factory.write("asking.flow", ASKING_FLOW);
    factory.ok(&["flow", "add", "asking.flow"]);
    scene(&factory, 1, &format!("{PASSED}\nsleep 60\n"));

    factory.note("The Note session writes its result and then neither ends its turn nor reads its input for a minute.");
    let started = std::time::Instant::now();
    let run = file_asking_work(&factory);
    let taken = started.elapsed();
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    assert!(
        history_line(&run.stdout, "Note visit 1: passed").contains("session fast, first, "),
        "{}",
        run.stdout
    );
    assert!(
        (Duration::from_secs(10)..Duration::from_secs(40)).contains(&taken),
        "the step was handed over after {taken:?}"
    );
}

pub fn wait_for_file(factory: &Factory, name: &str) {
    for _ in 0..500 {
        if factory.path(&format!("scenes/{name}")).exists() {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("no scenes/{name}");
}

#[test]
fn a_session_lost_with_the_executor_or_the_engine_starts_fresh_counted_across_restarts() {
    let Some(mut factory) = Factory::start_processes("executor-and-engine-lost") else {
        return;
    };
    set_up(&factory);
    scene(
        &factory,
        1,
        r#"printf 'ready\n' > "$scenes/1.ready"
sleep 30
printf '{"verdict":"passed"}' > "$result"
"#,
    );
    scene(
        &factory,
        2,
        r#"printf 'ready\n' > "$scenes/2.ready"
read -r -t 30 _
exit 4
"#,
    );
    scene(&factory, 3, "exit 4\n");

    factory.note("The executor is killed while the first Plan session runs.");
    let filing = factory.begin(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "build",
        "--harness",
        "stand-in",
        "--repository",
        "api",
        "--wait",
        "Plan while the processes die.",
    ]);
    wait_for_file(&factory, "1.ready");
    factory.kill("factory-executor");
    let run = filing.finish(&factory);
    assert_eq!(run.status, 12, "{}{}", run.stdout, run.stderr);
    for part in [
        "status: waiting for an executor at Plan: no executor at ",
        "  Plan visit 1: a session did not finish: the executor stopped during the session; session strong, first, ",
    ] {
        assert!(run.stdout.contains(part), "{part} in {}", run.stdout);
    }

    factory.note("The executor is back, and the step starts fresh with no command of the owner.");
    factory.start_again("factory-executor");
    wait_for_file(&factory, "2.ready");
    assert!(
        scene_file(&factory, "2.message")
            .contains("This step was interrupted: the executor stopped during the session")
    );

    factory.note(
        "The engine is killed while the fresh Plan session runs, and starts again; the executor asks that session to end, so the next start does not wait out its 30 seconds.",
    );
    factory.kill("factory-engine");
    // the engine stays down for a while, which is no time of the session
    thread::sleep(Duration::from_secs(1));
    factory.start_again("factory-engine");
    let mut show = String::new();
    for _ in 0..500 {
        show = factory.ok(&["work", "show", "w1"]);
        if show.contains("status: stopped") {
            break;
        }
        thread::sleep(Duration::from_millis(40));
    }
    assert!(
        show.contains(
            "stopped at Plan: the step did not finish after 2 fresh starts: the session exited with status 4 and no result file"
        ),
        "{show}"
    );
    assert!(
        show.contains(
            "a session did not finish: the engine stopped during the session; session strong, fresh start, 0 s, tokens unknown\n"
        ),
        "{show}"
    );
    assert!(
        scene_file(&factory, "3.message")
            .contains("This step was interrupted: the engine stopped during the session")
    );
    assert_eq!(scene_file(&factory, "sessions").trim(), "3");
}

#[test]
fn a_session_gets_fifty_files_and_its_skills_each_with_its_content_and_still_ends_with_its_engine()
{
    let Some(mut factory) = Factory::start_processes("executor-fifty-files") else {
        return;
    };
    set_up(&factory);
    let flow = "flow many\nrounds 3\nsession Write class=fast\nsession Check class=fast skill=fix skills=review\n";
    factory.write("many.flow", flow);
    factory.ok(&["flow", "add", "many.flow"]);
    factory.add_skills(&["fix", "review"]);
    // contents of one length, which nothing but the order of their lines pairs with their files
    let write =
        r#"for i in $(seq 10 59); do printf 'content of %s' "$i" > "$folder/steps/$i.md"; done"#;
    scene(&factory, 1, &format!("{write}\n{PASSED}"));
    let check = r##"for i in $(seq 10 59); do [ "$(cat "$folder/steps/$i.md")" = "content of $i" ]; done
for skill in fix review; do [ "$(cat "/factory/skills/$skill/SKILL.md")" = "# $skill" ]; done
grep -q 'Read fifty files' "$folder/factory/request.md"
"##;
    scene(&factory, 2, &format!("{check}{HELD}"));
    scene(&factory, 3, &format!("{check}{PASSED}"));

    factory.note("The first step leaves fifty files, and the session of the next one finds each of them and both skills.");
    factory.ok(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "many",
        "--harness",
        "stand-in",
        "--repository",
        "api",
        "Read fifty files.",
    ]);
    wait_for_file(&factory, "2.ready");

    factory.note("The engine is killed during that session, which ends, and the step starts fresh with the same files.");
    factory.kill("factory-engine");
    factory.start_again("factory-engine");
    let show = show_work_until(&factory, "w1", "Check visit 1: passed");
    assert!(
        show.contains(
            "Check visit 1: a session did not finish: the engine stopped during the session; "
        ),
        "{show}"
    );
    assert_eq!(scene_file(&factory, "sessions").trim(), "3");
    // a session that lives on goes on now
    factory.write("scenes/go", "");
    thread::sleep(Duration::from_millis(500));
    assert!(
        !factory.path("scenes/2.after").exists(),
        "the session outlived its engine"
    );
}

// An executor whose `git` runs a scene of the test first: `scenes/prepare-<n>.sh` as the executor prepares the n-th
// start of a session and `scenes/order-<n>.sh` as it takes its order. It reads the commit identity of the machine at
// both, and a start that failed is followed at once by the next, which leaves the test no time to act in between.
fn start_with_scenes_of_orders(name: &str) -> Option<Factory> {
    let root = std::env::temp_dir().join(format!("factory-{name}-{}", std::process::id()));
    let path = format!("{}:/usr/bin:/bin", root.join("bin").display());
    let factory = Factory::start_processes_with(name, &[("PATH", path)], &[])?;
    fs::create_dir_all(factory.path("bin")).unwrap();
    factory.write(
        "bin/git",
        r#"#!/bin/sh
case "$*" in *user.name)
    reads=$(cat scenes/reads 2>/dev/null || echo 0)
    echo $((reads + 1)) > scenes/reads
    [ $((reads % 2)) = 0 ] && scene=prepare || scene=order
    scene=scenes/$scene-$((reads / 2 + 1)).sh
    [ ! -e "$scene" ] || . "$scene"
esac
exec /usr/bin/git "$@"
"#,
    );
    fs::set_permissions(factory.path("bin/git"), fs::Permissions::from_mode(0o755)).unwrap();
    Some(factory)
}

// the scene of an order that the executor refuses before it writes a file for the session
const REFUSED: &str = "exit 1\n";
const REFUSAL: &str = "a session did not finish: this machine has no commit identity; session ";

#[test]
fn a_fresh_start_after_a_first_order_the_executor_refused_is_prepared_like_a_first_start() {
    let Some(factory) = start_with_scenes_of_orders("executor-unprepared") else {
        return;
    };
    set_up(&factory);
    factory.write("scenes/order-1.sh", REFUSED);
    factory.write(
        "scenes/prepare-2.sh",
        "[ \"$(ls state/factory/works/w1)\" != filed ] || touch scenes/nothing-held\n",
    );
    scene(
        &factory,
        1,
        r#"ls "$folder" > "$scenes/1.folder"
cd "$(repository api)"
git branch --show-current > "$scenes/1.branch"
printf 'fn alert() {}\n' > alert.rs
git commit --quiet --all --message 'add the alert'
printf '{"verdict":"passed"}' > "$result"
"#,
    );
    scene(&factory, 2, PASSED);
    scene(&factory, 3, PASSED);

    factory.note("The executor refuses the first order of the work before it holds a file for its session, and the step starts fresh, with nothing left to it.");
    let run = file_build_work(&factory, REQUEST);
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    let show = run.stdout;
    assert!(show.contains("stopped at open-pull-request"), "{show}");
    assert!(
        history_line(&show, "Plan visit 1").contains(&format!("{REFUSAL}strong, first, ")),
        "{show}"
    );
    assert!(factory.path("scenes/nothing-held").exists());
    assert!(
        history_line(&show, "Plan visit 1: passed").contains("session strong, fresh start, "),
        "{show}"
    );
    assert_eq!(scene_file(&factory, "1.folder"), "factory\nsteps\n");
    assert_eq!(scene_file(&factory, "1.branch"), "factory/main/w1\n");
}

const SHIPPING_FLOW: &str = "flow shipping
rounds 2
session Build class=standard
session Review class=strong back=Build
consent Approve back=Build
session Ship class=standard
";

#[test]
fn a_fresh_start_after_a_refused_order_does_not_get_the_clone_as_the_step_before_left_it() {
    let Some(factory) = start_with_scenes_of_orders("executor-unprepared-later") else {
        return;
    };
    set_up(&factory);
    factory.write("shipping.flow", SHIPPING_FLOW);
    factory.ok(&["flow", "add", "shipping.flow"]);
    scene(&factory, 1, COMMITTED);
    scene(
        &factory,
        2,
        r#"cd "$(repository api)"
printf 'fn alert() { tried_by_the_review() }\n' > alert.rs
git commit --quiet --all --message 'tried by the review'
printf 'scratch\n' > review-scratch.txt
printf '{"verdict":"passed"}' > "$result"
"#,
    );
    scene(
        &factory,
        3,
        r#"cd "$(repository api)"
git log --format=%s > "$scenes/3.api-log"
ls > "$scenes/3.api-files"
printf '{"verdict":"passed"}' > "$result"
"#,
    );

    factory.note("The checking step Review commits and leaves a file in the clone, and passes.");
    let run = factory.run(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "shipping",
        "--harness",
        "stand-in",
        "--repository",
        "api",
        "--wait",
        "Fix the alert.",
    ]);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);

    factory.note("The executor refuses the first order of Ship before it prepares anything, and the fresh start fails while the executor puts the clone back, since the mirror is away. It is there again for the second fresh start, which runs from the recorded commit.");
    factory.write("scenes/order-3.sh", REFUSED);
    let mirror = mirror("api");
    factory.write("scenes/order-4.sh", &format!("mv {mirror} {mirror}.away\n"));
    factory.write(
        "scenes/prepare-5.sh",
        &format!("mv {mirror}.away {mirror}\n"),
    );
    let show = factory.exits(0, &["consent", "--wait", "w1", "pass"]);
    for part in [
        &format!("  Ship visit 1: {REFUSAL}standard, first, "),
        "  Ship visit 1: a session did not finish: repository api",
    ] {
        assert!(show.contains(part), "{part} in {show}");
    }
    assert!(
        history_line(&show, "Ship visit 1: passed").contains("session standard, fresh start, "),
        "{show}"
    );
    assert_eq!(
        scene_file(&factory, "3.api-log"),
        "fix the alert\nbase\n",
        "the commit of the checking step is in the clone of the next step"
    );
    assert_eq!(scene_file(&factory, "3.api-files"), "alert.rs\n");
}

#[test]
fn a_start_after_an_answer_that_fails_on_the_executor_loses_no_file_of_steps() {
    let Some(factory) = start_with_scenes_of_orders("executor-answer-cut") else {
        return;
    };
    set_up(&factory);
    factory.write("asking.flow", ASKING_FLOW);
    factory.ok(&["flow", "add", "asking.flow"]);
    scene(
        &factory,
        1,
        r#"printf 'kept\n' > "$folder/steps/note.md"
printf '{"verdict":"question","questions":[{"question":"hello.txt or hi.txt?"}]}' > "$result"
"#,
    );
    scene(&factory, 2, PASSED);

    factory.note("Note writes a file of steps and asks the owner.");
    let run = file_asking_work(&factory);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);

    factory.note("The directory of the work takes no write, so the start after the answer fails on the executor. The step starts fresh, and its file of steps is still in the work folder.");
    // shortcut: root writes into a directory of any mode, so as root this start passes and the scenario
    // fails; fail the start another way once the scenarios run as root
    let work = "state/factory/works/w1";
    factory.write("scenes/order-2.sh", &format!("chmod 555 {work}\n"));
    factory.write("scenes/prepare-3.sh", &format!("chmod 755 {work}\n"));
    let show = factory.exits(10, &["answer", "--wait", "w1", "hello.txt"]);
    let failed = show
        .lines()
        .find(|line| line.contains("Permission denied"))
        .unwrap_or_else(|| panic!("{show}"));
    assert!(failed.contains("; session fast, after answer, "), "{show}");
    let files = factory.ok(&["work", "files", "w1"]);
    assert!(files.contains("steps/note.md"), "{files}");
}

#[test]
fn a_fresh_start_after_a_refused_order_does_not_get_the_clone_as_the_visit_before_left_it() {
    let Some(factory) = start_with_scenes_of_orders("executor-unprepared-visit") else {
        return;
    };
    set_up(&factory);
    factory.write("asking.flow", ASKING_FLOW);
    factory.ok(&["flow", "add", "asking.flow"]);
    scene(
        &factory,
        1,
        &format!("printf 'left\\n' > \"$(repository api)/left.txt\"\n{PASSED}\n"),
    );
    scene(
        &factory,
        2,
        &format!("ls \"$(repository api)\" > \"$scenes/2.api-files\"\n{PASSED}\n"),
    );

    factory.note("Note leaves a file in its clone and passes.");
    let run = file_asking_work(&factory);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);

    factory.note("The owner sends the work back, and the executor refuses the first order of the second visit before it prepares anything. The second visit starts fresh, from the recorded commit.");
    factory.write("scenes/order-2.sh", REFUSED);
    let show = factory.exits(
        10,
        &["consent", "--remark", "Once more.", "--wait", "w1", "fail"],
    );
    assert!(
        history_line(&show, "Note visit 2").contains(&format!("{REFUSAL}fast, round, ")),
        "{show}"
    );
    assert!(
        history_line(&show, "Note visit 2: passed").contains("session fast, fresh start, "),
        "{show}"
    );
    assert_eq!(
        scene_file(&factory, "2.api-files"),
        "alert.rs\n",
        "what the visit before left is in the clone of this visit"
    );
}

#[test]
fn a_session_gets_its_toolchains_and_kept_cache_and_commits_only_as_the_machine() {
    let Some(factory) = Factory::start_processes("executor-toolchains") else {
        return;
    };
    // Git takes the address so and writes it into a commit without the brackets
    let identity = "[user]\n\tname = owner\n\temail = <owner@localhost>\n";
    factory.write("gitconfig", identity);
    set_up(&factory);
    factory.ok(&["project", "toolchains", "bookshop", "fake@1.0"]);
    // an installed toolchain, so that mise is not asked
    let bin = factory.path("state/factory/toolchains/installs/fake/1.0/bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(bin.join("fake-tool"), "#!/bin/sh\necho fake 1.0\n").unwrap();
    Command::new("chmod")
        .arg("755")
        .arg(bin.join("fake-tool"))
        .status()
        .unwrap();
    scene(
        &factory,
        1,
        r#"{ fake-tool; echo "$PATH"; echo "$CARGO_HOME"; git config user.name; } > "$scenes/1.session"
mkdir -p "$COREPACK_HOME" && printf 'kept\n' > "$COREPACK_HOME/probe"
cd "$(repository api)"
printf 'fn alert() {}\n' > alert.rs
GIT_AUTHOR_NAME=other git commit --quiet --all --message 'add the alert'
printf '{"verdict":"passed"}' > "$result"
"#,
    );
    scene(
        &factory,
        2,
        r#"cat "$COREPACK_HOME/probe" > "$scenes/2.cache"
cd "$(repository api)"
git commit --quiet --amend --reset-author --no-edit
printf '{"verdict":"passed"}' > "$result"
"#,
    );
    scene(&factory, 3, PASSED);
    scene(&factory, 4, PASSED);

    factory
        .note("The first Plan session commits under another author and keeps it after the remark, the fresh one puts it right.");
    file_build_work(&factory, "Plan with a toolchain.");
    assert_eq!(
        scene_file(&factory, "1.session"),
        "fake 1.0\n/factory/toolchains/fake/bin:/usr/local/bin:/usr/bin:/bin\n/factory/cache/cargo\nowner\n"
    );
    assert_eq!(scene_file(&factory, "2.cache"), "kept\n");
    let foreign = "has the author other <owner@localhost> and the committer owner <owner@localhost>, and a session commits only as owner <owner@localhost>";
    let remarked = scene_file(&factory, "1.remarks");
    assert!(remarked.contains(foreign), "{remarked}");
    let fresh = scene_file(&factory, "2.message");
    assert!(fresh.contains(foreign), "{fresh}");
    let authors = factory.git(
        "state/factory/works/w1/repositories/api",
        &["log", "--format=%an <%ae>", "factory/main/w1"],
    );
    assert_eq!(
        authors,
        "owner <owner@localhost>\nowner <owner@localhost>\n"
    );
}

#[test]
fn the_machine_stops_a_work_for_its_identity_a_host_tool_and_a_toolchain_until_the_owner_retries() {
    // the executor reads its identity from a file the test writes later, and finds git and no mise
    let root =
        std::env::temp_dir().join(format!("factory-executor-machine-{}", std::process::id()));
    let Some(factory) = Factory::start_processes_with(
        "executor-machine",
        &[
            (
                "GIT_CONFIG_GLOBAL",
                root.join("identity").display().to_string(),
            ),
            ("PATH", root.join("bin").display().to_string()),
            ("GIT_DIR", "/nowhere".into()),
        ],
        &[],
    ) else {
        return;
    };
    program(&factory, "git", GIT);
    set_up(&factory);
    factory.ok(&["project", "toolchains", "bookshop", "fake@1.0"]);
    // `[` is a program of /usr/bin whose name is no word, as `g++` is
    factory.ok(&[
        "project",
        "host-tools",
        "bookshop",
        "sh",
        "[",
        "no-such-tool",
    ]);
    scene(&factory, 1, PASSED);
    scene(&factory, 2, PASSED);
    scene(&factory, 3, PASSED);

    let stopped = |run: Run, reason: &str| {
        assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
        assert!(
            run.stdout.contains(&format!(
                "status: stopped at Plan: {reason}\ntakes: retry, end\n"
            )),
            "{}",
            run.stdout
        );
    };
    factory.note("The machine has no commit identity, so no session starts.");
    stopped(
        file_build_work(&factory, "Plan on a machine being set up."),
        "the machine has no commit identity: set user.name and user.email in the global Git configuration",
    );
    assert!(!factory.path("scenes/sessions").exists());

    factory.note("The owner sets the identity; the machine lacks a tool of the host.");
    factory.write(
        "identity",
        "[user]\n\tname = owner\n\temail = owner@localhost\n",
    );
    stopped(
        factory.run(&["work", "retry", "w1", "--wait"]),
        "the machine has no no-such-tool in /usr/bin",
    );

    factory.note("The project names the tool no more; mise is not on the machine.");
    factory.ok(&["project", "host-tools", "bookshop", "sh", "["]);
    let run = factory.run(&["work", "retry", "w1", "--wait"]);
    stopped(
        run,
        "the install of fake@1.0 failed: bwrap: execvp mise: No such file or directory",
    );

    factory.note("mise is on the machine now, and the version cannot be downloaded.");
    program(
        &factory,
        "mise",
        "echo 'mise ERROR no fake 1.0' >&2; exit 1",
    );
    let run = factory.run(&["work", "retry", "w1", "--wait"]);
    stopped(
        run,
        "the install of fake@1.0 failed: mise ERROR no fake 1.0",
    );

    factory.note(
        "mise installs the toolchain; the mirror of api names a hosting, where `gh` has no login.",
    );
    program(
        &factory,
        "mise",
        r#"echo "$* into $MISE_DATA_DIR by $MISE_CACHE_DIR, corepack $MISE_NODE_COREPACK" >> mise.ran
/usr/bin/mkdir -p "$MISE_DATA_DIR/installs/fake/1.0/bin""#,
    );
    program(&factory, "gh", "echo 'no login' >&2; exit 1");
    factory.git(&mirror("api"), &["remote", "add", "origin", NOWHERE]);
    stopped(
        factory.run(&["work", "retry", "w1", "--wait"]),
        "the hosting refused: the mirror of api was refused: the hosting login of `gh` on this machine does not work: `gh auth token` said: no login; log in to `gh` on this machine and answer `retry`",
    );

    factory.note("The mirror names no hosting any more, and the work walks to its operation.");
    factory.git(&mirror("api"), &["remote", "remove", "origin"]);
    let run = factory.run(&["work", "retry", "w1", "--wait"]);
    assert!(
        run.stdout.contains("stopped at open-pull-request"),
        "{}{}",
        run.stdout,
        run.stderr
    );
    let data = factory.path("state/factory/toolchains");
    let data = data.display();
    assert_eq!(
        read(&factory.path("mise.ran")),
        format!("install --yes fake@1.0 into {data} by {data}/cache, corepack 1\n"),
        "an installed version is not asked for again"
    );
    let ran = read(&factory.path("ran"));
    let started = [
        "none gh auth token --hostname github.com",
        "none git config --global --get user.email",
        "none git config --global --get user.name",
        "none mise install --yes fake@1.0",
    ];
    assert_eq!(
        BTreeSet::from_iter(ran.lines()),
        BTreeSet::from(started),
        "the programs of the machine start under the launch guard"
    );
    let show = factory.ok(&["work", "show", "w1"]);
    let base = trimmed(factory.git(&mirror("api"), &["rev-parse", "HEAD"]));
    // no session of Plan ran before these stops, so none of the retries made a visit or a repeated session
    assert!(
        history_line(&show, "Plan visit 1")
            .contains(&format!("recorded api {base}; session strong, first, ")),
        "{show}"
    );
}

#[test]
fn a_work_waits_on_a_machine_that_is_not_ready_and_walks_on_once_the_owner_mended_it() {
    let root =
        std::env::temp_dir().join(format!("factory-executor-not-ready-{}", std::process::id()));
    let Some(mut factory) = Factory::start_processes_with(
        "executor-not-ready",
        &[("PATH", root.join("bin").display().to_string())],
        &[],
    ) else {
        return;
    };
    // the executor runs on a machine whose /usr/bin/git is this file; what is written in place stays a program
    let git = factory.path("git");
    let install_newer = || fs::copy("/usr/bin/git", &git).unwrap();
    let install_old = || fs::write(&git, "#!/bin/sh\necho git version 2.30.0\n").unwrap();
    install_newer();
    install_old();
    factory.kill("factory-executor");
    let machine = "/usr/bin/bwrap --die-with-parent --dev-bind / / --bind git /usr/bin/git";
    let machine: Vec<&str> = machine.split(' ').collect();
    factory.start_again_behind("factory-executor", &machine);
    program(&factory, "git", GIT);
    set_up(&factory);
    scene(
        &factory,
        1,
        r#"printf '{"verdict":"question","questions":[{"question":"Email or push?"}]}' > "$result""#,
    );
    let old = "git: 2.30.0 is older than the minimum 2.32.0";
    let waiting = format!(
        "status: waiting for an executor at Plan: this machine runs no isolated execution: {old}; see factory check\n"
    );
    let started = || {
        let events = read(&factory.path("data/factory/workspace/events.jsonl"));
        events.matches("session-started").count()
    };

    factory.note("The Git of the machine is older than the minimum, so the work waits for an executor and no session starts.");
    let run = file_build_work(&factory, REQUEST);
    assert_eq!(run.status, 12, "{}{}", run.stdout, run.stderr);
    assert!(run.stdout.contains(&waiting), "{}", run.stdout);

    factory.note("The engine and the executor answer the owner meanwhile.");
    let list = factory.ok(&["work", "list"]);
    assert!(
        list.starts_with("w1  bookshop  build  stand-in  "),
        "{list}"
    );
    let check = factory.ok(&["check"]);
    assert!(check.contains(&format!("failed   {old}\n")), "{check}");

    factory.note("The owner installs a newer Git, which the PATH of the executor lacks. The work names that, and no missing identity.");
    fs::remove_file(factory.path("bin/git")).unwrap();
    install_newer();
    show_until(
        &factory,
        "status: waiting for an executor at Plan: the commit identity cannot be read without git\n",
    );
    assert!(!factory.path("scenes/sessions").exists());
    assert_eq!(started(), 0);

    factory.note("The PATH has it too, and the work walks on with no other command and no program started again.");
    program(&factory, "git", GIT);
    let show = show_until(&factory, "status: waiting for the owner's answer at Plan\n");
    assert!(show.contains("; session strong, first, "), "{show}");
    assert_eq!(started(), 1, "{show}");

    factory.note("The old Git is back as the owner answers, and no session starts on it.");
    install_old();
    let answered = factory.exits(12, &["answer", "--wait", "w1", "Email."]);
    assert!(answered.contains(&waiting), "{answered}");
    assert_eq!(started(), 1, "{answered}");
}

#[test]
fn a_refresh_that_fails_for_a_while_is_ordered_again_and_starts_no_session_until_one_passes() {
    let root =
        std::env::temp_dir().join(format!("factory-executor-refresh-{}", std::process::id()));
    let path = format!("{}:/usr/bin:/bin", root.join("bin").display());
    let Some(factory) = Factory::start_processes_with(
        "executor-refresh",
        &[("PATH", path)],
        &[("FACTORY_POLL_SECONDS", "1".into())],
    ) else {
        return;
    };
    program(&factory, "gh", "echo token");
    set_up(&factory);
    factory.write("asking.flow", ASKING_FLOW);
    factory.ok(&["flow", "add", "asking.flow"]);
    scene(&factory, 1, PASSED);

    factory.note("The mirror of api names a hosting that does not answer.");
    factory.git(&mirror("api"), &["remote", "add", "origin", NOWHERE]);
    let filing = factory.begin(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "asking",
        "--harness",
        "stand-in",
        "--repository",
        "api",
        "--wait",
        "Greet the readers.",
    ]);
    let failed = "factory-engine: w1 Note visit 1: retrying in 1 s: the refresh of a mirror failed for a while: api: ";
    let ordered_again = (0..1500).any(|_| {
        thread::sleep(Duration::from_millis(20));
        let log = read(&factory.path("factory-engine.log"));
        log.matches(failed).count() >= 2
    });
    assert!(ordered_again, "a failed refresh was not ordered again");
    assert!(
        !factory.path("scenes/sessions").exists(),
        "a session started on a mirror whose refresh failed"
    );

    factory.note("The next refresh passes, and the session starts.");
    factory.git(&mirror("api"), &["remote", "remove", "origin"]);
    let run = filing.finish(&factory);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout.contains("Note visit 1: passed"),
        "{}",
        run.stdout
    );
}

#[test]
fn a_work_that_waits_out_a_failure_of_the_hosting_is_running_and_ends_at_once() {
    let root = std::env::temp_dir().join(format!(
        "factory-executor-hosting-down-{}",
        std::process::id()
    ));
    let path = format!("{}:/usr/bin:/bin", root.join("bin").display());
    let Some(factory) = Factory::start_processes_with(
        "executor-hosting-down",
        &[("PATH", path.clone())],
        &[("PATH", path), ("FACTORY_POLL_SECONDS", "30".into())],
    ) else {
        return;
    };
    program(&factory, "gh", "echo token");
    // each request of the engine to the hosting ends here: those of w3 reach nothing, and the message of any other
    // answer has a line break, but for the first one of a turn, the comparison with the base
    program(
        &factory,
        "curl",
        r#"cat > request
if grep -q '/compare/main\.\.\.' request; then printf 'HTTP/1.1 200 OK\r\n\r\n{"ahead_by":1}'; exit; fi
if grep -q w3 request; then echo 'curl: (6) Could not resolve host' >&2; exit 6; fi
printf 'HTTP/1.1 502 Bad Gateway\r\n\r\n{"message":"Server\\nError"}'"#,
    );
    set_up(&factory);
    factory.add_skills(&["fix"]);
    factory.git(&mirror("web"), &["remote", "add", "origin", NOWHERE]);
    scene(&factory, 1, COMMITTED);
    scene(&factory, 2, COMMITTED);

    let log = || read(&factory.path("factory-engine.log"));
    for (work, repository, step, cause) in [
        (
            "w1",
            "web",
            "Build",
            "the refresh of a mirror failed for a while: web: ",
        ),
        (
            "w2",
            "api",
            "open-pull-request",
            "GET /repos/owner/api/pulls?",
        ),
        (
            "w3",
            "api",
            "open-pull-request",
            "the hosting was not reached: curl: (6) Could not resolve host",
        ),
    ] {
        factory.note(&format!(
            "The owner files {work}, and its step {step} does not reach the hosting."
        ));
        let filing = factory.begin(&[
            "work",
            "file",
            "bookshop",
            "--flow",
            "fix",
            "--harness",
            "stand-in",
            "--repository",
            repository,
            "--wait",
            "Fix the alert.",
        ]);
        let line = format!("factory-engine: {work} {step} visit 1: retrying in 30 s: {cause}");
        let retried = (0..1500).any(|_| {
            thread::sleep(Duration::from_millis(20));
            log().contains(&line)
        });
        assert!(retried, "no line {line} in {}", log());
        let show = factory.ok(&["work", "show", work]);
        let status = format!("status: running {step}\n");
        assert!(show.contains(&status), "{show}");
        assert!(!show.contains("\nsession: "), "{show}");

        factory.note("The owner ends the work long before its next try.");
        let asked_at = std::time::Instant::now();
        let ended = factory.exits(0, &["work", "end", "--wait", work]);
        assert!(ended.contains("status: ended by the owner\n"), "{ended}");
        let took = asked_at.elapsed();
        assert!(took < Duration::from_secs(20), "the end took {took:?}");
        assert_eq!(filing.finish(&factory).status, 13);
        assert_eq!(log().matches(cause).count(), 1, "one line for one try");
    }
    let log = log();
    assert!(log.contains(" answered 502: Server\\u{a}Error\n"), "{log}");
    assert!(
        !log.contains("hosting requests"),
        "a turn that ended no step has the line of one that did: {log}"
    );
    // a hosting that takes a request and never answers holds no turn for good
    let ran = read(&factory.path("ran"));
    assert!(ran.contains(" --max-time 60 "), "{ran}");
    // a `fail` in the `.curlrc` of the owner would hide every refusal; curl takes this as its first argument alone
    assert!(ran.contains(" curl --disable "), "{ran}");
}

#[test]
fn a_log_that_keeps_failing_is_asked_for_until_the_time_limit_of_the_checks_and_then_left_out() {
    let root = std::env::temp_dir().join(format!("factory-executor-no-log-{}", std::process::id()));
    let path = format!("{}:/usr/bin:/bin", root.join("bin").display());
    let Some(factory) = Factory::start_processes_with(
        "executor-no-log",
        &[],
        &[
            ("PATH", path),
            ("FACTORY_POLL_SECONDS", "1".into()),
            ("FACTORY_CHECKS_SECONDS", "3".into()),
        ],
    ) else {
        return;
    };
    program(&factory, "gh", "echo token");
    // a pull request on the commit of the first session, with one red check whose log fails at every read
    program(
        &factory,
        "curl",
        r#"cat > request
case $(grep '^url' request) in
*/compare/main...*) found='{"ahead_by":1}' ;;
*/reviews\?*) found='[]' ;;
*pulls\?*) found='[{"number":7}]' ;;
*pulls/7*) found='{"number":7,"state":"open","mergeable":true,"head":{"sha":"'$(cat scenes/commit)'"}}' ;;
*check-runs*) found='{"total_count":1,"check_runs":[{"id":1,"status":"completed","conclusion":"failure"}]}' ;;
*/status*) found='{"statuses":[]}' ;;
*) printf 'HTTP/1.1 502 Bad Gateway\r\n\r\n{"message":"Server Error"}'; exit ;;
esac
printf 'HTTP/1.1 200 OK\r\n\r\n%s' "$found""#,
    );
    set_up(&factory);
    factory.write(
        "checked.flow",
        "flow checked\nrounds 1\nsession Build class=standard\noperation wait-for-checks back=Build\n",
    );
    factory.ok(&["flow", "add", "checked.flow"]);
    let commit = "git rev-parse HEAD > \"$scenes/commit\"\n";
    scene(&factory, 1, &format!("{COMMITTED}{commit}"));
    scene(
        &factory,
        2,
        r#"cp "$folder/factory/checks/api.md" "$scenes/2.report"
printf '{"verdict":"question","questions":[{"question":"Which alert?"}]}' > "$result"
"#,
    );

    factory
        .note("The checks of the owner's work are red, and the hosting fails to give their log.");
    factory.ok(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "checked",
        "--harness",
        "stand-in",
        "--repository",
        "api",
        "Fix the alert.",
    ]);
    let show = show_until(
        &factory,
        "status: waiting for the owner's answer at Build\n",
    );
    assert!(show.contains("rounds used: 1 of 1"), "{show}");
    let report = scene_file(&factory, "2.report");
    assert!(
        report.contains("\n(the log of this job could not be read)\n"),
        "{report}"
    );
    let log = read(&factory.path("factory-engine.log"));
    let line = "factory-engine: w1 wait-for-checks visit 1: retrying in 1 s: GET /repos/owner/api/actions/jobs/1/logs answered 502: ";
    assert!(log.contains(line), "{log}");
}

// a `curl` that plays the hosting: the pull request on the commit of the session and its one check, in the states that
// the test leaves them in
pub const ONE_PULL_REQUEST: &str = r#"request=$(cat)
case $request in *PATCH*)
[ -e scenes/gone ] && printf 'HTTP/1.1 422 Refused\r\n\r\n{"message":"the branch was deleted"}' && exit
echo open > scenes/pull ;;
esac
case $request in
*/compare/main...*) found='{"ahead_by":1}' ;;
*pulls\?*) found='[{"number":7}]' ;;
*/reviews\?*) found='[]' ;;
*pulls/7*) found='{"number":7,"state":"'$(cat scenes/pull)'","mergeable":true,"head":{"sha":"'$(cat scenes/commit)'"}}' ;;
*check-runs*) found='{"total_count":1,"check_runs":[{"id":1,"status":"'$(cat scenes/check)'","conclusion":"success"}]}' ;;
*/status*) found='{"statuses":[]}' ;;
esac
echo "$request" >> asked
printf 'HTTP/1.1 200 OK\r\n\r\n%s' "$found""#;

#[test]
fn a_wait_for_checks_stops_at_each_close_of_its_pull_request_and_ends_between_two_polls() {
    let root = std::env::temp_dir().join(format!("factory-executor-polls-{}", std::process::id()));
    let path = format!("{}:/usr/bin:/bin", root.join("bin").display());
    let Some(factory) = Factory::start_processes_with(
        "executor-polls",
        &[],
        &[
            ("PATH", path),
            ("FACTORY_POLL_SECONDS", "1".into()),
            ("FACTORY_CHECKS_SECONDS", "40".into()),
        ],
    ) else {
        return;
    };
    program(&factory, "gh", "[ ! -e scenes/logged-out ] && echo token");
    program(&factory, "curl", ONE_PULL_REQUEST);
    set_up(&factory);
    factory.write(
        "checked.flow",
        "flow checked\nrounds 1\nsession Build class=standard\noperation wait-for-checks back=Build\n",
    );
    factory.ok(&["flow", "add", "checked.flow"]);
    for session in [1, 2] {
        let commit = "git rev-parse HEAD > \"$scenes/commit\"\n";
        scene(&factory, session, &format!("{COMMITTED}{commit}"));
    }
    let mut filing = vec!["work", "file", "bookshop", "--flow", "checked"];
    filing.extend(["--harness", "stand-in", "--repository", "api"]);
    filing.push("Fix the alert.");
    let asked = |what: &str| read(&factory.path("asked")).matches(what).count();
    let closed =
        "status: stopped at wait-for-checks: the pull request of api was closed without a merge\n";

    factory.note("The pull request of w1 is closed on the hosting, and its check still runs.");
    factory.write("scenes/pull", "closed\n");
    factory.write("scenes/check", "in_progress\n");
    let shown = factory.exits(11, &[&filing[..], &["--wait"]].concat());
    assert!(shown.contains(closed), "{shown}");

    factory.note("Its branch is deleted there too, so the hosting refuses to open it again.");
    factory.write("scenes/gone", "");
    let shown = factory.exits(11, &["work", "retry", "w1", "--wait"]);
    let refusal = "stopped at wait-for-checks: the hosting refused: PATCH /repos/owner/api/pulls/7 answered 422: the branch was deleted";
    assert!(shown.contains(refusal), "{shown}");
    fs::remove_file(factory.path("scenes/gone")).unwrap();

    // answers with `retry`, lets the owner write the file once the pull request is open again, and gives the next stop
    let retried = |openings: usize, file: &str, text: &str| {
        let waiting = factory.begin(&["work", "retry", "w1", "--wait"]);
        let opened = (0..1500).any(|_| {
            thread::sleep(Duration::from_millis(20));
            asked("\"PATCH\"") == openings
        });
        assert!(opened, "the retry did not open the pull request again");
        factory.write(file, text);
        let run = waiting.finish(&factory);
        assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
        run.stdout
    };
    factory.note("The owner restores the branch. The retry opens the pull request again, and the owner closes it once more.");
    let shown = retried(1, "scenes/pull", "closed\n");
    assert!(shown.contains(closed), "{shown}");

    factory.note("The next retry opens it again too, and then the login of `gh` ends.");
    let shown = retried(2, "scenes/logged-out", "");
    let refusal = "stopped at wait-for-checks: the hosting refused: the hosting login of `gh`";
    assert!(shown.contains(refusal), "{shown}");

    factory.note("The owner closes it again and logs in. The answer to the refusal opens nothing the owner has closed since.");
    factory.write("scenes/pull", "closed\n");
    fs::remove_file(factory.path("scenes/logged-out")).unwrap();
    let shown = factory.exits(11, &["work", "retry", "w1", "--wait"]);
    assert!(shown.contains(closed), "{shown}");
    assert_eq!(asked("\"PATCH\""), 2);

    factory.note("The next retry does, and two polls in a row find the check green.");
    factory.write("scenes/check", "completed\n");
    let shown = factory.exits(0, &["work", "retry", "w1", "--wait"]);
    assert!(shown.contains("status: ended\n"), "{shown}");
    assert_eq!(asked("\"PATCH\""), 3);
    assert_eq!(asked("/status?"), 2);

    factory.note("The check of w2 does not end, and the owner ends the work between two polls.");
    factory.write("scenes/check", "in_progress\n");
    factory.ok(&filing);
    show_work_until(&factory, "w2", "status: running wait-for-checks\n");
    let asked_at = std::time::Instant::now();
    let ended = factory.exits(0, &["work", "end", "--wait", "w2"]);
    assert!(ended.contains("status: ended by the owner\n"), "{ended}");
    let took = asked_at.elapsed();
    assert!(took < Duration::from_secs(20), "the end took {took:?}");
}

#[test]
fn an_operation_that_began_and_a_cleanup_go_on_while_factory_work_is_suspended() {
    let root =
        std::env::temp_dir().join(format!("factory-executor-suspended-{}", std::process::id()));
    let path = format!("{}:/usr/bin:/bin", root.join("bin").display());
    let Some(factory) = Factory::start_processes_with(
        "executor-suspended",
        &[],
        &[("PATH", path), ("FACTORY_POLL_SECONDS", "1".into())],
    ) else {
        return;
    };
    program(&factory, "gh", "echo token");
    program(&factory, "curl", ONE_PULL_REQUEST);
    set_up(&factory);
    factory.write(
        "checked.flow",
        "flow checked\nrounds 1\nsession Build class=standard\noperation wait-for-checks back=Build\nsession Polish class=standard\n",
    );
    factory.ok(&["flow", "add", "checked.flow"]);
    let commit = "git rev-parse HEAD > \"$scenes/commit\"\n";
    scene(&factory, 1, &format!("{COMMITTED}{commit}"));
    factory.write("scenes/pull", "open\n");
    factory.write("scenes/check", "in_progress\n");
    let mut filing = vec!["work", "file", "bookshop", "--flow", "checked"];
    filing.extend(["--harness", "stand-in", "--repository", "api"]);
    filing.push("Fix the alert.");
    factory.ok(&filing);
    let polls = || {
        fs::read_to_string(factory.path("asked")).map_or(0, |a| a.matches("/check-runs?").count())
    };
    let polled = |times: usize| {
        let polled = (0..1500).any(|_| {
            thread::sleep(Duration::from_millis(20));
            polls() >= times
        });
        assert!(polled, "{} polls and not {times}", polls());
    };
    polled(1);

    factory
        .note("The owner suspends factory work between two polls of the checks, and they go on.");
    assert_eq!(
        factory.ok(&["suspend"]),
        "suspended factory work: 0 sessions finish their steps\n"
    );
    polled(polls() + 2);
    let show = factory.ok(&["work", "show", "w1"]);
    assert!(show.contains("status: running wait-for-checks\n"), "{show}");
    factory.write("scenes/check", "completed\n");
    let suspended = "status: suspended at Polish: factory work is suspended\n";
    let show = show_until(&factory, suspended);
    assert!(show.contains("  wait-for-checks visit 1: passed"), "{show}");

    factory.note("He ends the work, and its cleanup runs all the same.");
    let ended = factory.exits(0, &["work", "end", "--wait", "w1"]);
    assert!(ended.contains("status: ended by the owner\n"), "{ended}");
}

#[test]
fn a_work_whose_pull_request_conflicts_once_that_of_another_is_merged_stops_for_the_owner() {
    let root =
        std::env::temp_dir().join(format!("factory-executor-conflict-{}", std::process::id()));
    let path = format!("{}:/usr/bin:/bin", root.join("bin").display());
    let Some(factory) = Factory::start_processes_with(
        "executor-conflict",
        &[],
        &[("PATH", path), ("FACTORY_POLL_SECONDS", "1".into())],
    ) else {
        return;
    };
    program(&factory, "gh", "echo token");
    // the pull request #1 of w1 and #2 of w2 on the commits of their sessions, in the states that the scenes hold
    program(
        &factory,
        "curl",
        r#"request=$(cat)
case $request in *%2Fw1*|*pulls/1*) n=1 ;; *) n=2 ;; esac
pull='{"number":'$n',"html_url":"https://hosting/pull/'$n'","head":{"sha":"'$(cat scenes/w$n/commit)'"},'$(cat scenes/w$n/pull)'}'
case $request in
*/compare/main...*) found='{"ahead_by":1}' ;;
*pulls\?*) found="[$pull]" ;;
*/reviews\?*) found='[]' ;;
*pulls/*) found=$pull ;;
*heads/main*) found='{"object":{"sha":"2222222222222222222222222222222222222222"}}' ;;
esac
printf 'HTTP/1.1 200 OK\r\n\r\n%s' "$found""#,
    );
    set_up(&factory);
    factory.write(
        "merged.flow",
        "flow merged\nrounds 1\nsession Build class=standard\noperation wait-for-merge\n",
    );
    factory.ok(&["flow", "add", "merged.flow"]);
    let commit = "git rev-parse HEAD > \"$scenes/commit\"\n";
    for work in WORKS {
        scene_of(&factory, work, 1, &format!("{COMMITTED}{commit}"));
        let open = r#""state":"open","mergeable":true"#;
        factory.write(&format!("scenes/{work}/pull"), open);
    }
    // the pull request is merged once the session has taken in the base
    let taken_in = r#"cp "$folder/factory/conflicts/api.md" "$scenes/report"
cd "$(repository api)"
git commit --quiet --allow-empty --message 'take in the base'
printf '"state":"closed","merged":true' > "$scenes/pull"
printf '{"verdict":"passed"}' > "$result"
"#;
    scene_of(&factory, "w2", 2, &format!("{taken_in}{commit}"));

    factory.note("Two works of the owner wait side by side for the merge of their pull requests.");
    let mut filing = vec!["work", "file", "bookshop", "--flow", "merged"];
    filing.extend(["--harness", "stand-in", "--repository", "api"]);
    filing.push("Fix the alert.");
    for work in WORKS {
        factory.ok(&filing);
        show_work_until(&factory, work, "status: running wait-for-merge\n");
    }

    factory
        .note("The owner merges that of w1, and that of w2 conflicts with its base branch since.");
    factory.write("scenes/w2/pull", r#""state":"open","mergeable":false"#);
    factory.write("scenes/w1/pull", r#""state":"closed","merged":true"#);
    show_work_until(&factory, "w1", "status: ended\n");
    let stopped =
        "stopped at wait-for-merge: a step did not pass and the flow names no step to go back to\n";
    let status = format!("status: {stopped}takes: retry, back, end\n");
    let show = show_work_until(&factory, "w2", &status);
    assert!(show.contains("rounds used: 0 of 1"), "{show}");
    let pending = factory.ok(&["pending"]);
    assert!(
        pending.contains(&format!("bookshop w2: {stopped}")),
        "{pending}"
    );

    factory.note("The owner sends w2 back, and its session finds the report of the conflict.");
    let mut back = vec!["work", "back", "w2", "--to", "Build", "--wait"];
    back.extend(["--remark", "Take in the base."]);
    let shown = factory.exits(0, &back);
    assert!(shown.contains("status: ended\n"), "{shown}");
    let report = scene_file(&factory, "w2/report");
    let heading =
        "# api: the pull request https://hosting/pull/2 conflicts with its base branch main\n";
    assert!(report.starts_with(heading), "{report}");
    let files = factory.ok(&["work", "files", "w2"]);
    assert!(!files.contains("factory/conflicts/"), "{files}");
}

// a `curl` that plays the hosting of api and of web: each keeps its one pull request with the text that it was sent, in
// the state of its scene, and its branch on the commit of the session until that is deleted; an answer that the test
// leaves goes to one change of the text. Its one check is green unless the test says otherwise, and its log is on
// another host. The reviews that the test leaves stand on two pages, and so do the comments of them all.
const TWO_PULL_REQUESTS: &str = r#"request=$(cat)
echo "$request" >> asked
case $request in */repos/owner/web/*) at=scenes/web n=9 ;; *) at=scenes/api n=7 ;; esac
if [ -e $at.held ]; then cat $at.held; exit; fi
sent=$(printf '%s\n' "$request" | sed -n 's/^data-raw = "\(.*\)"$/\1/p' | sed 's/\\\(.\)/\1/g')
case $request in *'"PATCH"'*)
if [ -e $at.answer ]; then printf 'HTTP/1.1 %s\r\n\r\n{"message":"not now"}' "$(cat $at.answer)"; rm $at.answer; exit; fi ;;
esac
case $request in
*'"POST"'*) echo '"state":"open"' > $at.state; printf '%s' "$sent" > $at.text ;;
*'"PATCH"'*) printf '%s' "$sent" > $at.text ;;
*/merge*) echo '"state":"closed","merged":true' > $at.state ;;
*'"DELETE"'*) rm $at.commit ;;
esac
pull() { text=$(cat $at.text); printf '%s' "${text%\}},\"number\":$n,\"html_url\":\"https://github.com/owner/${at#*/}/pull/$n\",\"mergeable\":true,\"head\":{\"sha\":\"$(cat $at.commit)\"},\"updated_at\":\"$(kept updated)\",$(cat $at.state)}"; }
kept() { if [ -e $at.$1 ]; then cat $at.$1; else printf '%s' "$2"; fi; }
next=
further() { [ -e $at.more-$1 ] && next='link: <https://api.github.com/2>; rel="next"\r\n'; }
case $request in
*/compare/main...*) found='{"ahead_by":1}' ;;
*pulls\?*) [ -e $at.state ] && found="[{\"number\":$n}]" || found='[]' ;;
*check-runs*) found='{"total_count":1,"check_runs":[{"id":'$n',"name":"test",'$(kept check '"status":"completed","conclusion":"success"')'}]}' ;;
*/status*) found='{"statuses":[]}' ;;
*/actions/jobs/$n/logs*) printf 'HTTP/1.1 302 Found\r\nlocation: https://logs.example/%s\r\n\r\n' ${at#*/}; exit ;;
*logs.example/*) name=${request#*logs.example/}; found="${name%%\"*} is broken" ;;
*/git/ref/*) found='{"object":{"sha":"'$(cat $at.commit)'"}}' ;;
*/reviews\?*'&page=2"'*) found=$(cat $at.more-reviews) ;;
*/reviews\?*) found=$(kept reviews '[]'); further reviews ;;
*/comments\?*'&page=2"'*) found=$(cat $at.more-comments) ;;
*/comments\?*) found=$(cat $at.comments); further comments ;;
*/pulls*) found=$(pull) ;;
esac
printf 'HTTP/1.1 200 OK\r\n%b\r\n%s' "$next" "$found""#;

#[test]
fn a_work_on_two_repositories_opens_links_and_merges_a_pull_request_in_each() {
    let root = std::env::temp_dir().join(format!(
        "factory-executor-two-linked-{}",
        std::process::id()
    ));
    let path = format!("{}:/usr/bin:/bin", root.join("bin").display());
    let Some(factory) = Factory::start_processes_with(
        "executor-two-linked",
        &[],
        &[("PATH", path), ("FACTORY_POLL_SECONDS", "1".into())],
    ) else {
        return;
    };
    program(&factory, "gh", "echo token");
    program(&factory, "curl", TWO_PULL_REQUESTS);
    set_up(&factory);
    let flow = "flow both
rounds 1
session Build class=standard
consent Approve back=Build
operation open-pull-request back=Build
operation wait-for-checks back=Build
operation merge back=Build
";
    factory.write("both.flow", flow);
    factory.ok(&["flow", "add", "both.flow"]);
    let in_web = r#"cd "$(repository web)"
printf '<p>Alerts</p>\n' > index.html
git commit --quiet --all --message 'show the alert'
git rev-parse HEAD > "$scenes/web.commit"
"#;
    let in_api = "git rev-parse HEAD > \"$scenes/api.commit\"\n";
    scene(&factory, 1, &format!("{in_web}{COMMITTED}{in_api}"));
    let described = r##"mkdir -p "$folder/steps/pull-request"
printf '# Show the alert\n\nThe page shows it.\n' > "$folder/steps/pull-request/web.md"
"##;
    scene(&factory, 2, &format!("{described}{PASSED}"));

    factory
        .note("The owner files a work that names no repository, so it writes to api and to web.");
    let mut filing = vec!["work", "file", "bookshop", "--flow", "both"];
    filing.extend(["--harness", "stand-in", "--wait", "Show the alert."]);
    let shown = factory.exits(10, &filing);
    assert!(shown.contains(AT_CONSENT), "{shown}");

    factory.note(
        "The session left no description for web, so nothing is published and the work goes back.",
    );
    let consent = ["consent", "--wait", "w1", "pass"];
    let shown = factory.exits(10, &consent);
    assert!(shown.contains(AT_CONSENT), "{shown}");
    assert!(shown.contains("rounds used: 1 of 1"), "{shown}");
    let report = factory.ok(&["work", "read", "w1", "factory/open-pull-request.md"]);
    assert!(
        report.contains("needs `steps/pull-request/web.md`"),
        "{report}"
    );
    let asked = read(&factory.path("asked"));
    let mut urls = asked.lines().filter(|line| line.starts_with("url = "));
    assert!(
        urls.all(|url| url.contains("/compare/main...")),
        "the hosting was asked for more than whether the base holds each commit: {asked}"
    );

    factory.note("The hosting holds both commits already, so the step pushes none. It takes the description of api at the second try and that of web not at all.");
    for repository in ["api", "web"] {
        let handed_over = format!("state/factory/works/w1/verification/{repository}.git");
        fs::remove_dir_all(factory.path(&handed_over)).unwrap();
    }
    factory.write("scenes/api.answer", "502 Bad Gateway");
    factory.write("scenes/web.answer", "422 Refused");
    let shown = factory.exits(11, &consent);
    let stopped = "status: stopped at open-pull-request: the hosting refused: PATCH /repos/owner/web/pulls/9 answered 422: not now (repository web)\n";
    assert!(shown.contains(stopped), "{shown}");
    let pulls = |checks: &str| {
        let line = |(repository, number)| {
            format!(
                "pull request: {repository} https://github.com/owner/{repository}/pull/{number}, checks {checks}\n"
            )
        };
        [("api", 7), ("web", 9)].map(line).concat()
    };
    assert!(shown.contains(&pulls("unknown")), "{shown}");

    factory.note("The retry opens none again, and both are merged once their checks are green.");
    let shown = factory.exits(0, &["work", "retry", "w1", "--wait"]);
    assert!(shown.contains("status: ended\n"), "{shown}");
    assert!(shown.contains(&pulls("green")), "{shown}");
    let asked = read(&factory.path("asked"));
    assert_eq!(asked.matches("request = \"POST\"").count(), 2, "{asked}");
    // the change sends the description alone, so a title that was changed on the hosting stays
    let sent = |repository: &str| -> serde_json::Value {
        let text = scene_file(&factory, &format!("{repository}.text"));
        serde_json::from_str(&text).unwrap()
    };
    assert_eq!(
        sent("api"),
        serde_json::json!({"body": "---\nOther pull requests of this work:\n- web: https://github.com/owner/web/pull/9"})
    );
    assert_eq!(
        sent("web"),
        serde_json::json!({"body": "The page shows it.\n\n---\nOther pull requests of this work:\n- api: https://github.com/owner/api/pull/7"})
    );
    let merges = asked.lines().filter(|line| line.ends_with("/merge\""));
    let merges: Vec<_> = merges.collect();
    assert_eq!(
        merges,
        ["api/pulls/7", "web/pulls/9"]
            .map(|pull| format!("url = \"https://api.github.com/repos/owner/{pull}/merge\""))
    );

    factory.note("The cleanup deletes the branch in both.");
    for repository in ["api", "web"] {
        let branch = factory.path(&format!("scenes/{repository}.commit"));
        let gone = (0..500).any(|_| {
            thread::sleep(Duration::from_millis(20));
            !branch.exists()
        });
        assert!(gone, "the branch of {repository} stayed");
    }
}

#[test]
fn a_work_on_two_repositories_goes_back_once_for_all_red_checks_and_with_no_round_for_a_reviewer() {
    let root = std::env::temp_dir().join(format!(
        "factory-executor-judged-once-{}",
        std::process::id()
    ));
    let path = format!("{}:/usr/bin:/bin", root.join("bin").display());
    let Some(factory) = Factory::start_processes_with(
        "executor-judged-once",
        &[],
        &[("PATH", path), ("FACTORY_POLL_SECONDS", "1".into())],
    ) else {
        return;
    };
    program(&factory, "gh", "echo token");
    program(&factory, "curl", TWO_PULL_REQUESTS);
    set_up(&factory);
    let flow = "flow judged
rounds 1
session Build class=standard
consent Approve back=Build
operation open-pull-request back=Build
operation wait-for-checks back=Build
operation wait-for-merge
";
    factory.write("judged.flow", flow);
    factory.ok(&["flow", "add", "judged.flow"]);
    // each session commits in both, leaves what it read and passes
    let build = r##"for file in $(cd "$folder/factory" && find checks reviews -type f 2>/dev/null | sort); do
printf '%s\n' "$file" >> "$scenes/$session.reports"
done
mkdir -p "$folder/steps/pull-request"
for repository in api web; do
cd "$(repository $repository)"
echo "$session" > round
git add round
git commit --quiet --message "round $session"
git rev-parse HEAD > "$scenes/$repository.commit"
printf 'Show the alert\n' > "$folder/steps/pull-request/$repository.md"
done
printf '{"verdict":"passed"}' > "$result"
"##;
    for session in 1..=3 {
        scene(&factory, session, build);
    }
    let consent = ["consent", "w1", "pass"];
    // no scenario can push, so the hosting holds each commit already and the step passes with none pushed
    let publish = || {
        for repository in ["api", "web"] {
            let handed_over = format!("state/factory/works/w1/verification/{repository}.git");
            fs::remove_dir_all(factory.path(&handed_over)).unwrap();
        }
    };

    factory.note("The checks of api are red while those of web still run, so the work waits.");
    let mut filing = vec!["work", "file", "bookshop", "--flow", "judged"];
    filing.extend(["--harness", "stand-in", "--wait", "Show the alert."]);
    let shown = factory.exits(10, &filing);
    assert!(shown.contains(AT_CONSENT), "{shown}");
    publish();
    let red = r#""status":"completed","conclusion":"failure""#;
    factory.write("scenes/api.check", red);
    factory.write("scenes/web.check", r#""status":"in_progress""#);
    factory.ok(&consent);
    // the first request may come later than the first look
    let asked = |part: &str| {
        fs::read_to_string(factory.path("asked")).map_or(0, |asked| asked.matches(part).count())
    };
    let polled = (0..1500).any(|_| {
        thread::sleep(Duration::from_millis(20));
        asked("/repos/owner/web/commits/") >= 3
    });
    assert!(polled, "the checks of web were not polled three times");
    assert_eq!(asked("/logs\""), 0, "a log was read that no session gets");
    let shown = factory.ok(&["work", "show", "w1"]);
    assert!(
        shown.contains("status: running wait-for-checks\n"),
        "{shown}"
    );

    factory.note("Those of web end red too, and one session gets both logs for one round.");
    factory.write("scenes/web.check", red);
    let shown = show_until(&factory, AT_CONSENT);
    assert!(shown.contains("rounds used: 1 of 1"), "{shown}");
    assert_eq!(
        scene_file(&factory, "2.reports"),
        "checks/api.md\nchecks/web.md\n"
    );
    let message = scene_file(&factory, "2.message");
    let reason = "The step wait-for-checks did not pass and sent the work back; its reports are factory/checks/api.md and factory/checks/web.md in the work folder.";
    assert!(message.contains(reason), "{message}");
    let log = factory.ok(&["work", "read", "w1", "factory/checks/web.md"]);
    let commit = |repository: &str| scene_file(&factory, &format!("{repository}.commit"));
    assert!(
        !log.contains(commit("web").trim()),
        "of the commit before: {log}"
    );
    let section = "\n\n## test (failure)\n\n\n\n\n```\nweb is broken\n```\n";
    assert!(log.ends_with(section), "{log}");
    assert_eq!(asked("/logs\""), 2);

    factory.note("The fix is green, but a reviewer requests changes in web. The work goes back with the remarks and no round.");
    for name in ["api.check", "web.check"] {
        fs::remove_file(factory.path(&format!("scenes/{name}"))).unwrap();
    }
    let review = |id: u32, login: &str, state: &str, body: &str| {
        serde_json::json!({"id": id, "user": {"login": login}, "state": state,
            "author_association": "COLLABORATOR", "body": body})
    };
    let left = |name: &str, entries: &[serde_json::Value]| {
        let list = serde_json::Value::from(entries.to_vec());
        factory.write(&format!("scenes/{name}"), &list.to_string());
    };
    left(
        "web.reviews",
        &[
            review(3, "ola", "CHANGES_REQUESTED", "Too loud."),
            review(
                4,
                "jan",
                "CHANGES_REQUESTED",
                "Show the time too.\r\n\r\nIn UTC.",
            ),
        ],
    );
    left("web.more-reviews", &[review(5, "ola", "APPROVED", "")]);
    let comment = |review: u32, line: Option<u32>, body: &str| {
        serde_json::json!({"pull_request_review_id": review, "path": "index.html",
            "line": line, "body": body})
    };
    left(
        "web.comments",
        &[
            comment(3, Some(2), "Of a review that ola took back."),
            comment(4, Some(1), "Here."),
        ],
    );
    left(
        "web.more-comments",
        &[comment(4, None, "And say so above.")],
    );
    publish();
    factory.ok(&consent);
    let third = factory.path("scenes/3.message");
    let went_back = (0..1500).any(|_| {
        thread::sleep(Duration::from_millis(20));
        third.exists()
    });
    assert!(went_back, "{}", factory.ok(&["work", "show", "w1"]));
    let shown = show_until(&factory, AT_CONSENT);
    let used =
        "  rounds used: 1 of 1\n    wait-for-checks visit 1: factory/checks/api.md\n  branch: ";
    assert!(shown.contains(used), "{shown}");
    let went_back = "wait-for-checks visit 2: not passed, report factory/reviews/web.md";
    assert!(shown.contains(went_back), "{shown}");
    assert_eq!(scene_file(&factory, "3.reports"), "reviews/web.md\n");
    let message = scene_file(&factory, "3.message");
    let reason = "The step wait-for-checks did not pass and sent the work back; its report is factory/reviews/web.md in the work folder.";
    assert!(message.contains(reason), "{message}");
    let named = "/factory/folder/factory/reviews/web.md (reviewer's remarks)";
    assert!(message.contains(named), "{message}");
    let remarks = factory.ok(&["work", "read", "w1", "factory/reviews/web.md"]);
    assert_eq!(
        remarks,
        "# web: a reviewer requested changes on https://github.com/owner/web/pull/9

## jan

Show the time too.

In UTC.

- index.html:1: Here.
- index.html: And say so above.
"
    );

    factory
        .note("The fix passes although jan has not approved it, and the work waits for the merge.");
    publish();
    factory.ok(&consent);
    let shown = show_until(&factory, "status: running wait-for-merge\n");
    assert!(shown.contains("wait-for-checks visit 3: passed"), "{shown}");
    let files = factory.ok(&["work", "files", "w1"]);
    assert!(!files.contains("factory/reviews/"), "{files}");

    factory.note("ola requests changes in api. This step names no step to go back to, so the owner decides, and he retries.");
    left(
        "api.reviews",
        &[review(8, "ola", "CHANGES_REQUESTED", "Not now.")],
    );
    left("api.comments", &[]);
    factory.write("scenes/api.updated", "2026-12-01T11:00:00Z");
    let stopped = "status: stopped at wait-for-merge: a step did not pass and the flow names no step to go back to\ntakes: retry, back, end\n";
    let shown = show_until(&factory, stopped);
    let report = "wait-for-merge visit 1: not passed, report factory/reviews/api.md";
    assert!(shown.contains(report), "{shown}");
    assert!(shown.contains("rounds used: 1 of 1"), "{shown}");
    factory.ok(&["work", "retry", "w1"]);
    show_until(&factory, "status: running wait-for-merge\n");
    for repository in ["api", "web"] {
        let merged = r#""state":"closed","merged":true"#;
        factory.write(&format!("scenes/{repository}.state"), merged);
    }
    let shown = show_until(&factory, "status: ended\n");
    assert!(shown.contains("wait-for-merge visit 2: passed"), "{shown}");
    let files = factory.ok(&["work", "files", "w1"]);
    assert!(!files.contains("factory/reviews/"), "{files}");
}

#[test]
fn a_closed_repository_merged_by_hand_at_a_consent_is_only_read_and_the_fix_goes_through_the_other()
{
    let root = std::env::temp_dir().join(format!(
        "factory-closed-repository-by-hand-{}",
        std::process::id()
    ));
    let path = format!("{}:/usr/bin:/bin", root.join("bin").display());
    let Some(mut factory) = Factory::start_processes_with(
        "closed-repository-by-hand",
        &[],
        &[("PATH", path), ("FACTORY_POLL_SECONDS", "1".into())],
    ) else {
        return;
    };
    program(&factory, "gh", "echo token");
    program(&factory, "curl", TWO_PULL_REQUESTS);
    set_up(&factory);
    let flow = "flow closing
rounds 1
session Build class=standard
consent Look back=Build
operation open-pull-request back=Build
operation wait-for-checks back=Build
consent Approve back=Build
operation merge back=Build
";
    factory.write("closing.flow", flow);
    factory.ok(&["flow", "add", "closing.flow"]);
    let in_web = r#"mkdir -p "$folder/steps/pull-request"
printf 'Show the alert\n' > "$folder/steps/pull-request/web.md"
cd "$(repository web)"
echo later > draft.txt
printf '<p>Alerts</p>\n' > index.html
git commit --quiet --all --message 'show the alert'
git rev-parse HEAD > "$scenes/web.commit"
"#;
    let in_api = "git rev-parse HEAD > \"$scenes/api.commit\"\n";
    scene(&factory, 1, &format!("{in_web}{COMMITTED}{in_api}"));
    let fixes = r#"rm "$folder/steps/pull-request/web.md"
cd "$(repository web)"
{ git status --short --branch; git rev-parse HEAD; git branch --format '%(refname:short)'; ls; } > "$scenes/2.web"
{ echo more > more.txt; } 2>/dev/null && echo written >> "$scenes/2.web"
cd "$(repository api)"
printf 'fn alert() { wake() }\n' > alert.rs
git commit --quiet --all --message 'wake the reader'
"#;
    scene(&factory, 2, &format!("{fixes}{in_api}{PASSED}"));
    let at_look = "status: waiting for the owner's consent at Look";
    // no scenario can push, so the hosting holds the commit already and the step passes with none pushed
    let handed_over = factory.path("state/factory/works/w1/verification");
    let publish = |repository: &str| {
        fs::remove_dir_all(handed_over.join(format!("{repository}.git"))).unwrap();
    };
    let requests = factory.path("asked");
    let asked = |part: &str| read(&requests).matches(part).count();

    factory.note("The owner files a work on api and web, and both pull requests are green.");
    let mut filing = vec!["work", "file", "bookshop", "--flow", "closing"];
    filing.extend(["--harness", "stand-in", "--wait", "Show the alert."]);
    let shown = factory.exits(10, &filing);
    assert!(shown.contains(at_look), "{shown}");
    publish("api");
    publish("web");
    let consent = ["consent", "w1", "pass", "--wait"];
    let shown = factory.exits(10, &consent);
    assert!(shown.contains(AT_CONSENT), "{shown}");
    assert!(
        shown.contains("\nrepositories: api (write), web (write)\n"),
        "{shown}"
    );

    factory.note("He merges that of web by hand while the work waits for him, and does not pass the consent. While no executor runs the hosting is asked for nothing.");
    let start = factory.git(&mirror("web"), &["rev-parse", "HEAD"]);
    let merged = move_base(&factory, "web", "merged.txt");
    factory.write("scenes/web.state", r#""state":"closed","merged":true"#);
    let of_web = "/repos/owner/web/";
    let of_each = || [asked(of_web), asked("/repos/owner/api/")];
    let before = of_each();
    factory.kill("factory-executor");
    factory.ok(&["consent", "w1", "fail", "--remark", "Wake the reader."]);
    // several tries, each of them a second after the one before
    thread::sleep(Duration::from_secs(3));
    assert_eq!(of_each(), before);

    factory.note("The hosting fails for a while, then has no request left and then refuses. No session starts before it has told of the merge.");
    let answer = factory.path("scenes/web.held");
    let held = |text: &str| fs::write(&answer, text).unwrap();
    held("HTTP/1.1 502 Bad Gateway\r\n\r\n{\"message\":\"not now\"}");
    factory.start_again("factory-executor");
    let retried = (0..500).any(|_| {
        thread::sleep(Duration::from_millis(20));
        let log = read(&factory.path("factory-engine.log"));
        let mut lines = log.lines();
        lines.any(|line| {
            line.contains("w1 Build visit 2: retrying in 1 s: ") && line.contains("502")
        })
    });
    assert!(retried, "{}", read(&factory.path("factory-engine.log")));
    let now = || {
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        since.unwrap().as_secs()
    };
    let reset = now() + 6;
    held(&format!(
        "HTTP/1.1 403 Forbidden\r\nx-ratelimit-remaining: 0\r\nx-ratelimit-reset: {reset}\r\n\r\n{{\"message\":\"API rate limit exceeded\"}}"
    ));
    show_until(
        &factory,
        "status: waiting for the request budget of the hosting at Build, resets 20",
    );
    held("HTTP/1.1 404 Not Found\r\n\r\n{\"message\":\"\\u001b[31mnot here\"}");
    let stopped = "status: stopped at Build: the hosting refused: GET /repos/owner/web/pulls/9 answered 404: \\u{1b}[31mnot here (repository web)\n";
    show_until(&factory, stopped);
    assert!(now() > reset, "it was asked before the reset");
    let second = factory.path("scenes/2.message");
    assert!(!second.exists(), "a session started");

    factory.note("The retry asks again, and the session is told of the merge.");
    fs::remove_file(&answer).unwrap();
    let before = of_each();
    let shown = factory.exits(10, &["work", "retry", "w1", "--wait"]);
    assert!(shown.contains(at_look), "{shown}");
    assert!(
        shown.contains("\nrepositories: api (write), web (read-only)\n"),
        "{shown}"
    );
    let after = of_each();
    assert_eq!(after, before.map(|asked| asked + 1));
    assert_ne!(trimmed(start), merged);
    assert_eq!(
        scene_file(&factory, "2.web"),
        format!(
            "## HEAD (no branch)\n{merged}\n(HEAD detached at {})\nmain\nindex.html\nmerged.txt\n",
            &merged[..7]
        )
    );
    let message = scene_file(&factory, "2.message");
    let line = "\nRepository web (read-only, since its pull request was merged; a further change there needs a question to the owner and goes into a new work): ";
    assert!(message.contains(line), "{message}");

    factory
        .note("The fix goes through api alone, with no description for web and no request on it.");
    publish("api");
    let shown = factory.exits(10, &consent);
    assert!(shown.contains(AT_CONSENT), "{shown}");
    let commit = |repository: &str| {
        let commit = trimmed(scene_file(&factory, &format!("{repository}.commit")));
        format!("\nrecorded commit: {repository} {commit}\n")
    };
    for repository in ["api", "web"] {
        let line = commit(repository);
        assert!(shown.contains(&line), "{line} in {shown}");
    }
    let lines = factory.ok(&["work", "read", "w1", "factory/pull-requests.md"]);
    assert_eq!(
        lines,
        "api: https://github.com/owner/api/pull/7 #7 factory/main/w1 -> main\nweb: https://github.com/owner/web/pull/9 #9 factory/main/w1 -> main\n"
    );
    assert_eq!(asked(of_web), after[0]);
    let shown = factory.exits(0, &consent);
    assert!(shown.contains("status: ended\n"), "{shown}");
    assert_eq!(asked("/merge\""), 1);
    assert_eq!(asked("/repos/owner/api/pulls/7/merge\""), 1);
    assert_eq!(asked("request = \"POST\""), 2);

    factory.note("The cleanup deletes the branch in both.");
    for repository in ["api", "web"] {
        let branch = factory.path(&format!("scenes/{repository}.commit"));
        let gone = (0..500).any(|_| {
            thread::sleep(Duration::from_millis(20));
            !branch.exists()
        });
        assert!(gone, "the branch of {repository} stayed");
    }
    let shown = show_until(&factory, "status: ended\n");
    assert!(!shown.contains("cleanup left"), "{shown}");
}

#[test]
fn no_work_sends_a_request_before_the_reset_of_a_spent_budget_and_an_end_does_not_wait_for_it() {
    let root = std::env::temp_dir().join(format!("factory-executor-budget-{}", std::process::id()));
    let path = format!("{}:/usr/bin:/bin", root.join("bin").display());
    let Some(factory) = Factory::start_processes_with(
        "executor-budget",
        &[],
        &[("PATH", path), ("FACTORY_POLL_SECONDS", "1".into())],
    ) else {
        return;
    };
    program(&factory, "gh", "echo token");
    // the pull request on the commit of the session and its one green check. The first read of the check finds no
    // request left until a reset six seconds later, and every request does until the reset that the scenes hold
    program(
        &factory,
        "curl",
        r#"request=$(cat)
now=$(date +%s)
echo "$now $request" >> asked
case $request in *check-runs*) [ -e scenes/reset ] || echo $((now + 6)) > scenes/reset ;; esac
if [ -e scenes/reset ] && [ $now -le $(cat scenes/reset) ]; then
printf 'HTTP/1.1 403 Forbidden\r\nx-ratelimit-remaining: 0\r\nx-ratelimit-reset: %s\r\n\r\n{"message":"API rate limit exceeded"}' $(cat scenes/reset)
exit
fi
case $request in
*/compare/main...*) found='{"ahead_by":1}' ;;
*pulls\?*) found='[{"number":7}]' ;;
*/reviews\?*) found='[]' ;;
*pulls/7*) found='{"number":7,"state":"open","mergeable":true,"head":{"sha":"'$(cat scenes/commit)'"}}' ;;
*check-runs*) found='{"total_count":1,"check_runs":[{"id":1,"status":"completed","conclusion":"success"}]}' ;;
*/status*) found='{"statuses":[]}' ;;
esac
printf 'HTTP/1.1 200 OK\r\n\r\n%s' "$found""#,
    );
    set_up(&factory);
    factory.add_skills(&["fix"]);
    factory.write(
        "checked.flow",
        "flow checked\nrounds 1\nsession Build class=standard\noperation wait-for-checks back=Build\nconsent Approve back=Build\n",
    );
    factory.ok(&["flow", "add", "checked.flow"]);
    for session in 1..=3 {
        let commit = "git rev-parse HEAD > \"$scenes/commit\"\n";
        scene(&factory, session, &format!("{COMMITTED}{commit}"));
    }
    let filing = |flow| {
        let mut arguments = vec!["work", "file", "bookshop", "--flow", flow];
        arguments.extend(["--harness", "stand-in", "--repository", "api"]);
        arguments.extend(["--wait", "Fix the alert."]);
        factory.begin(&arguments)
    };
    // when each request reached the hosting, and its address
    let asked = || -> Vec<(u64, String)> {
        let asked = read(&factory.path("asked"));
        let requests = asked.lines().filter_map(|line| line.split_once(" url = "));
        requests
            .map(|(at, address)| (at.parse().unwrap(), address.into()))
            .collect()
    };
    // each turn that found no request left, as the log tells it: the work with its step, and the seconds it waits
    let told = || -> Vec<(String, u64)> {
        let log = read(&factory.path("factory-engine.log"));
        let turns = log.lines().filter_map(|line| {
            let (turn, waits) = line.split_once(" visit 1: retrying in ")?;
            let seconds = waits.strip_suffix(" s: the request budget of the hosting is spent")?;
            Some((turn.to_string(), seconds.parse().unwrap()))
        });
        turns.collect()
    };

    factory.note("No request is left as w1 polls its checks, until six seconds later.");
    let first = filing("checked");
    show_until(
        &factory,
        "status: waiting for the request budget of the hosting at wait-for-checks, resets 20",
    );
    let shown = factory.ok(&["--json", "work", "show", "w1"]);
    let reset: u64 = scene_file(&factory, "reset").trim().parse().unwrap();
    let status = format!(
        r#""status":{{"resets_at":{reset},"state":"waiting-for-budget","step":"wait-for-checks"}}"#
    );
    assert!(shown.contains(&status), "{shown}");

    factory
        .note("w1 goes on by itself after the reset, and the command that waits for it with it.");
    let run = first.finish(&factory);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    let consent = "status: waiting for the owner's consent at Approve\n";
    assert!(run.stdout.contains(consent), "{}", run.stdout);
    let requests = asked();
    let before = requests.iter().filter(|(at, _)| *at <= reset).count();
    assert_eq!(before, 4, "{requests:?}");
    let searched = requests.iter().filter(|(_, url)| url.contains("/pulls?"));
    assert_eq!(searched.count(), 1, "the number was lost: {requests:?}");

    factory.note("No request is left again, for longer. The first poll of w2 finds it so, and w3 at Open pull request asks for nothing.");
    factory.write("scenes/reset", "4102444800\n");
    let before = asked().len();
    let mut filings = Vec::new();
    for (turns, work, flow, step) in [
        (2, "w2", "checked", "wait-for-checks"),
        (3, "w3", "fix", "open-pull-request"),
    ] {
        filings.push(filing(flow));
        let status = format!(
            "status: waiting for the request budget of the hosting at {step}, resets 2100-01-01T00:00:00Z\n"
        );
        show_work_until(&factory, work, &status);
        let tried = (0..500).any(|_| {
            thread::sleep(Duration::from_millis(20));
            told().len() == turns
        });
        assert!(tried, "no turn of {work}: {:?}", told());
        assert_eq!(asked().len(), before + 1, "{work} asked before the reset");
    }

    factory.note("The owner ends both long before the reset. The cleanup of w3 asks the hosting for nothing and says what may still be there.");
    let left = "cleanup left: a pull request of api from factory/main/w3 may still be open: the request budget of the hosting is spent
cleanup left: the branch factory/main/w3 of api may still be there: the request budget of the hosting is spent
";
    for (work, left) in [("w2", ""), ("w3", left)] {
        let asked_at = std::time::Instant::now();
        let ended = factory.exits(0, &["work", "end", "--wait", work]);
        assert!(ended.contains("status: ended by the owner\n"), "{ended}");
        assert!(ended.contains(left), "{ended}");
        assert_eq!(ended.contains("cleanup left"), !left.is_empty(), "{ended}");
        let took = asked_at.elapsed();
        assert!(took < Duration::from_secs(20), "the end took {took:?}");
    }
    for filing in filings {
        assert_eq!(filing.finish(&factory).status, 13);
    }
    assert_eq!(asked().len(), before + 1, "a request before the reset");
    // the log tells what the hosting said and to which request, once for each reset
    let log = read(&factory.path("factory-engine.log"));
    let said = " answered 403: API rate limit exceeded\n";
    assert_eq!(log.matches(said).count(), 2, "{log}");
    let request = "factory-engine: GET /repos/owner/api/compare/main...";
    let mut lines = log.lines().filter(|line| line.starts_with(request));
    assert!(lines.any(|line| line.ends_with(said.trim_end())), "{log}");
    let (turns, seconds): (Vec<_>, Vec<_>) = told().into_iter().unzip();
    let step_of = [
        "w1 wait-for-checks",
        "w2 wait-for-checks",
        "w3 open-pull-request",
    ];
    assert_eq!(turns, step_of.map(|step| format!("factory-engine: {step}")));
    assert!(seconds[0] <= 7 && seconds[1] > 1_000_000_000, "{seconds:?}");
}

const NO_IDENTITY: &str = "status: stopped at Note: the machine has no commit identity";

#[test]
fn a_session_after_an_answer_and_a_stop_of_the_machine_gets_the_answer_and_the_clone_as_left() {
    let Some(factory) = Factory::start_processes("executor-machine-answer") else {
        return;
    };
    set_up(&factory);
    factory.write("asking.flow", ASKING_FLOW);
    factory.ok(&["flow", "add", "asking.flow"]);
    scene(
        &factory,
        1,
        r#"printf 'first\n' > "$(repository api)/draft.txt"
printf '{"verdict":"question","questions":[{"question":"hello.txt or hi.txt?"}]}' > "$result"
"#,
    );
    scene(
        &factory,
        2,
        &format!("ls \"$(repository api)\" > \"$scenes/2.api-files\"\n{PASSED}\n"),
    );

    factory.note("Note leaves an uncommitted file in its clone and asks the owner.");
    let run = file_asking_work(&factory);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);

    factory.note("The machine loses its commit identity, so the answer starts no session.");
    let identity = factory.path("gitconfig");
    let away = identity.with_extension("away");
    fs::rename(&identity, &away).unwrap();
    let run = factory.run(&["answer", "--wait", "w1", "hello.txt"]);
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    assert!(run.stdout.contains(NO_IDENTITY), "{}", run.stdout);

    factory.note("The owner sets the identity again and retries: the session after the answer starts, in the visit that asked.");
    fs::rename(&away, &identity).unwrap();
    let run = factory.run(&["work", "retry", "w1", "--wait"]);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    let message = scene_file(&factory, "2.message");
    assert!(
        message.contains("They are settled: do not ask them again.\nQuestion: hello.txt or hi.txt?\n\nAnswer: hello.txt\nThe work folder"),
        "{message}"
    );
    assert_eq!(
        scene_file(&factory, "2.api-files"),
        "alert.rs\ndraft.txt\n",
        "the clone is as the session that asked left it"
    );
    assert!(
        history_line(&run.stdout, "Note visit 1: passed").contains("session fast, after answer, "),
        "{}",
        run.stdout
    );
}

#[test]
fn a_fresh_start_after_a_stop_of_the_machine_gets_the_clone_and_the_files_of_steps_as_left() {
    let Some(factory) = Factory::start_processes("executor-machine-fresh") else {
        return;
    };
    set_up(&factory);
    factory.write("asking.flow", ASKING_FLOW);
    factory.ok(&["flow", "add", "asking.flow"]);
    scene(
        &factory,
        1,
        r#"printf 'first\n' > "$(repository api)/draft.txt"
printf 'kept\n' > "$folder/steps/note.md"
touch "$scenes/1.ready"
while [ ! -e "$scenes/1.go" ]; do sleep 0.05; done
exit 4
"#,
    );
    scene(
        &factory,
        2,
        &format!(
            "ls \"$(repository api)\" > \"$scenes/2.api-files\"\nls \"$folder/steps\" > \"$scenes/2.steps\"\n{PASSED}\n"
        ),
    );

    factory.note("The machine loses its commit identity while the first session runs, which then ends with no result.");
    let filing = factory.begin(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "asking",
        "--harness",
        "stand-in",
        "--repository",
        "api",
        "--wait",
        "Greet the readers.",
    ]);
    wait_for_file(&factory, "1.ready");
    let identity = factory.path("gitconfig");
    let away = identity.with_extension("away");
    fs::rename(&identity, &away).unwrap();
    factory.write("scenes/1.go", "");
    let run = filing.finish(&factory);
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    assert!(run.stdout.contains(NO_IDENTITY), "{}", run.stdout);

    factory.note("The owner sets the identity again and retries: the step starts fresh, in the visit that was interrupted.");
    fs::rename(&away, &identity).unwrap();
    let run = factory.run(&["work", "retry", "w1", "--wait"]);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    let message = scene_file(&factory, "2.message");
    assert!(
        message.contains(
            "This step was interrupted: the session exited with status 4 and no result file."
        ),
        "{message}"
    );
    assert_eq!(
        (
            scene_file(&factory, "2.api-files").as_str(),
            scene_file(&factory, "2.steps").as_str()
        ),
        ("alert.rs\ndraft.txt\n", "note.md\n"),
        "the clone and the files of steps are as the interrupted session left them"
    );
    assert!(
        history_line(&run.stdout, "Note visit 1: passed").contains("session fast, fresh start, "),
        "{}",
        run.stdout
    );
}

#[test]
fn a_session_runs_the_node_mise_installed_and_the_pnpm_of_its_repository() {
    if std::env::var_os("FACTORY_MISE").is_none_or(|value| value.is_empty()) {
        eprintln!("skipped: FACTORY_MISE must be set; the executor downloads Node with mise");
        return;
    }
    let Some(factory) = Factory::start_processes("executor-mise") else {
        return;
    };
    set_up(&factory);
    factory.ok(&["project", "toolchains", "bookshop", "node@22.23.5"]);
    scene(
        &factory,
        1,
        r#"cd "$(repository api)"
printf '{"packageManager":"pnpm@10.32.1"}\n' > package.json
{ node --version; pnpm --version; ls "$COREPACK_HOME"; } > "$scenes/1.session" 2> "$scenes/1.errors"
printf '{"verdict":"passed"}' > "$result"
"#,
    );
    scene(&factory, 2, PASSED);
    scene(&factory, 3, PASSED);

    factory.note("The executor installs Node with mise before the first session of the work.");
    file_build_work(&factory, "Plan on Node.");
    let session = scene_file(&factory, "1.session");
    assert!(session.starts_with("v22.23.5\n10.32.1\n"), "{session}");
    assert!(
        factory
            .path("state/factory/toolchains/installs/node/22.23.5/bin/pnpm")
            .exists()
    );
}

#[test]
fn ending_a_work_stops_its_running_session_and_removes_its_files_on_the_executor() {
    let Some(factory) = Factory::start_processes("executor-end-running") else {
        return;
    };
    set_up(&factory);
    scene(
        &factory,
        1,
        r#"echo tokens 1500 >&3
printf 'ready\n' > "$scenes/1.ready"
for i in $(seq 300); do [ -e "$scenes/1.go" ] && break; read -r -t 0.1 _ || [ $? -gt 128 ] || exit 0; done
printf 'after\n' > "$scenes/1.after"
printf '{"verdict":"passed"}' > "$result"
"#,
    );

    factory.note(
        "The owner ends a work with only a read-only repository while its Plan session runs.",
    );
    let filing = factory.begin(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "build",
        "--harness",
        "stand-in",
        "--read-only",
        "api",
        "--wait",
        "Plan, then be ended.",
    ]);
    wait_for_file(&factory, "1.ready");
    assert!(factory.path("state/factory/works/w1").exists());
    let started = std::time::Instant::now();
    let ended = factory.exits(0, &["work", "end", "--wait", "w1"]);
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "end --wait came back only after the session ended by itself"
    );
    assert!(ended.contains("status: ended by the owner\n"), "{ended}");
    assert!(!ended.contains("cleanup left"), "{ended}");
    let session = trimmed(history_line(&ended, "Plan visit 1"));
    assert!(
        session.starts_with(
            "Plan visit 1: a session did not finish: the owner ended the work; session strong, first, "
        ) && session.ends_with(" s, 1500 tokens"),
        "{ended}"
    );
    assert!(
        ended.contains("tokens: 1500, repeated sessions 0\n"),
        "{ended}"
    );
    assert!(
        !factory.path("state/factory/works/w1").exists(),
        "the cleanup left the files of the work on the executor"
    );
    let run = filing.finish(&factory);
    assert_eq!(run.status, 13, "{}{}", run.stdout, run.stderr);
    // a session that lived on goes past its wait now
    factory.write("scenes/1.go", "");
    thread::sleep(Duration::from_secs(1));
    assert!(
        !factory.path("scenes/1.after").exists(),
        "the session went on after the work ended"
    );
}

// in the loop of a scene: waits a moment, and ends the session once its input closes, as a harness that is asked to end
pub const LISTENS: &str = "read -r -t 0.05 _ || [ $? -gt 128 ] || exit 0";
const WORKS: [&str; 2] = ["w1", "w2"];
const AT_CONSENT: &str = "status: waiting for the owner's consent at Approve";

// a session that runs until the test lets every such session go, or until its input closes; one that lived on past its
// end would then tell
const HELD: &str = r#"touch "$scenes/$session.ready"
for i in $(seq 600); do [ -e "$STAND_IN_SCENES/go" ] && break; read -r -t 0.05 _ || [ $? -gt 128 ] || exit 0; done
touch "$scenes/$session.after"
printf '{"verdict":"passed"}' > "$result"
"#;

// files w1 and w2, both of one project and both writing to api
fn file_two_works(factory: &Factory) {
    factory.write("asking.flow", ASKING_FLOW);
    factory.ok(&["flow", "add", "asking.flow"]);
    for request in ["Greet the readers.", "Greet the writers."] {
        factory.ok(&[
            "work",
            "file",
            "bookshop",
            "--flow",
            "asking",
            "--harness",
            "stand-in",
            "--repository",
            "api",
            request,
        ]);
    }
}

fn wait_for_both(factory: &Factory, name: &str) {
    for work in WORKS {
        wait_for_file(factory, &format!("{work}/{name}"));
    }
}

#[test]
fn the_sessions_of_two_works_run_at_once_and_neither_reaches_anything_of_the_other() {
    let Some(factory) = Factory::start_processes("executor-two-sessions") else {
        return;
    };
    set_up(&factory);
    for (work, other, tokens) in [("w1", "w2", 1500), ("w2", "w1", 900)] {
        // it leaves a mark in every place it may write, and looks for marks once the other session has done the same
        let looks = format!(
            r#"for place in "$folder/steps" "$(repository api)" /factory/cache "$HOME" /tmp; do touch "$place/mark-of-{work}"; done
touch "$scenes/marked"
for i in $(seq 600); do [ -e "$STAND_IN_SCENES/{other}/marked" ] && break; sleep 0.05; done
{{
    find / \( -path /proc -o -path /usr -o -path "$STAND_IN_SCENES" \) -prune -o -name 'mark-of-*' -print | sort || true
    cat /proc/[0-9]*/cmdline | tr '\0' '\n' | grep -o 'of the work w[0-9]\+' | sort -u
    if ls '{}'; then echo 'the files of the other work are here'; fi
    find / \( -path /proc -o -path /usr \) -prune -o -print | while read -r place; do [ -S "$place" ] && echo "socket $place"; done || true
}} > "$folder/steps/seen.md"
echo tokens {tokens} >&3
"#,
            factory
                .path(&format!("state/factory/works/{other}"))
                .display()
        );
        scene_of(&factory, work, 1, &looks);
        factory.write(&format!("scenes/{work}/1.after-remark.sh"), HELD);
    }

    factory.note("The owner files two works of one project; the session of each waits until that of the other runs.");
    file_two_works(&factory);
    factory.note("Both sessions are held, and each work shows the running total of its own.");
    show_work_until(&factory, "w1", " s, 1500 tokens so far\n");
    show_work_until(&factory, "w2", " s, 900 tokens so far\n");
    wait_for_both(&factory, "1.ready");

    factory.note("Both sessions go on and hand over; neither found a mark, a process or a file of the other, nor a socket of the factory but that of its own network.");
    factory.write("scenes/go", "");
    for work in WORKS {
        show_work_until(&factory, work, AT_CONSENT);
        assert_eq!(
            factory.ok(&["work", "read", work, "steps/seen.md"]),
            format!(
                "/factory/cache/mark-of-{work}
/factory/folder/steps/mark-of-{work}
/factory/repositories/api/mark-of-{work}
/home/session/mark-of-{work}
/tmp/mark-of-{work}
of the work {work}
socket /factory/run/mediator.sock
"
            )
        );
    }
}

#[test]
fn ending_a_work_removes_its_files_while_the_session_of_another_runs_on() {
    let Some(factory) = Factory::start_processes("executor-end-beside") else {
        return;
    };
    set_up(&factory);
    for work in WORKS {
        scene_of(&factory, work, 1, HELD);
    }
    file_two_works(&factory);
    wait_for_both(&factory, "1.ready");

    factory.note("The sessions of both works run, and the owner ends w1.");
    let ended = factory.exits(0, &["work", "end", "--wait", "w1"]);
    assert!(ended.contains("status: ended by the owner\n"), "{ended}");
    assert!(!ended.contains("cleanup left"), "{ended}");
    assert!(
        !factory.path("state/factory/works/w1").exists(),
        "the cleanup left the files of the work on the executor"
    );
    let show = factory.ok(&["work", "show", "w2"]);
    assert!(show.contains("status: running Note\n"), "{show}");

    factory.note("The session of w2 goes on and hands over.");
    factory.write("scenes/go", "");
    let show = show_work_until(&factory, "w2", AT_CONSENT);
    assert!(
        history_line(&show, "Note visit 1: passed").contains("; session fast, first, "),
        "{show}"
    );
    assert!(
        !factory.path("scenes/w1/1.after").exists(),
        "the session went on after its work ended"
    );
}

#[test]
fn two_works_that_miss_one_toolchain_get_it_from_one_install_and_both_start() {
    let root = std::env::temp_dir().join(format!(
        "factory-executor-one-install-{}",
        std::process::id()
    ));
    let path = format!("{}:/usr/bin:/bin", root.join("bin").display());
    let Some(factory) =
        Factory::start_processes_with("executor-one-install", &[("PATH", path)], &[])
    else {
        return;
    };
    set_up(&factory);
    // it makes the directory of the version before it is done, as mise does
    program(
        &factory,
        "mise",
        r#"mkdir -p "$MISE_DATA_DIR/installs/fake/1.0/bin"
touch scenes/installing
for i in $(seq 600); do [ -e scenes/go ] && break; sleep 0.05; done
touch scenes/installed"#,
    );
    factory.ok(&["project", "toolchains", "bookshop", "fake@1.0"]);
    for work in WORKS {
        scene_of(
            &factory,
            work,
            1,
            &format!("ls \"$STAND_IN_SCENES/installed\" > \"$scenes/1.installed\"\n{PASSED}\n"),
        );
    }

    factory.note("Two works of a project need a toolchain the machine does not have, and its install takes a while.");
    file_two_works(&factory);
    wait_for_file(&factory, "installing");
    // long enough for the order of the other work to begin an install or a session of its own
    thread::sleep(Duration::from_millis(500));
    factory.write("scenes/go", "");
    for work in WORKS {
        show_work_until(&factory, work, AT_CONSENT);
        assert_eq!(
            scene_file(&factory, &format!("{work}/1.installed")),
            "/factory/scenes/installed\n",
            "the session of {work} started before the install was done"
        );
    }
    let ran = read(&factory.path("ran"));
    assert_eq!(ran.matches("mise install --yes fake@1.0\n").count(), 1);
}

#[test]
fn an_install_ends_with_its_engine_or_executor_and_the_half_version_it_leaves_is_never_taken_for_a_whole_one()
 {
    let root = std::env::temp_dir().join(format!(
        "factory-executor-lost-install-{}",
        std::process::id()
    ));
    let path = format!("{}:/usr/bin:/bin", root.join("bin").display());
    let Some(mut factory) =
        Factory::start_processes_with("executor-lost-install", &[("PATH", path)], &[])
    else {
        return;
    };
    set_up(&factory);
    // The first two installs make the directory of the version and then wait for a child, which has a process group of
    // its own and tells nothing, as what the real mise starts. Both processes name this program in their arguments.
    program(
        &factory,
        "mise",
        r#"mkdir -p "$MISE_DATA_DIR/installs/fake/1.0/bin"
if mkdir scenes/first 2> /dev/null || mkdir scenes/second 2> /dev/null; then
    touch "$MISE_DATA_DIR/installs/fake/1.0/half"
    setsid sh -c 'touch scenes/installing; sleep 60; :' "$0" > /dev/null 2>&1 &
    wait
fi
touch "$MISE_DATA_DIR/installs/fake/1.0/whole""#,
    );
    let mise = factory.path("bin/mise").display().to_string();
    let install_is_gone = || {
        (0..500).any(|_| {
            thread::sleep(Duration::from_millis(20));
            !fs::read_dir("/proc").unwrap().flatten().any(|process| {
                let command = fs::read(process.path().join("cmdline")).unwrap_or_default();
                String::from_utf8_lossy(&command).contains(&mise)
            })
        })
    };
    factory.ok(&["project", "toolchains", "bookshop", "fake@1.0"]);
    scene(
        &factory,
        1,
        &format!("ls /factory/toolchains/fake > \"$scenes/version\"\n{PASSED}\n"),
    );

    factory.write("asking.flow", ASKING_FLOW);
    factory.ok(&["flow", "add", "asking.flow"]);
    factory.note("The executor is killed while it installs a toolchain for a work.");
    begin_asking_work(&factory);
    wait_for_file(&factory, "installing");
    factory.kill("factory-executor");
    assert!(install_is_gone(), "the install outlives its executor");

    factory.note(
        "The next executor has the version installed again, and the engine is killed meanwhile.",
    );
    fs::remove_file(factory.path("scenes/installing")).unwrap();
    factory.start_again("factory-executor");
    wait_for_file(&factory, "installing");
    factory.kill("factory-engine");
    assert!(install_is_gone(), "the install outlives its engine");
    let over = (0..500).any(|_| {
        thread::sleep(Duration::from_millis(20));
        read(&factory.path("factory-executor.log")).contains("a connection of the engine failed")
    });
    assert!(over, "the preparation goes on");

    factory.note("The next engine has the version installed once more, and the work walks on.");
    factory.start_again("factory-engine");
    show_until(&factory, AT_CONSENT);
    assert_eq!(scene_file(&factory, "version"), "bin\nwhole\n");
    let ran = read(&factory.path("ran"));
    assert_eq!(ran.matches("mise install --yes fake@1.0\n").count(), 3);
}

// Each work started its step fresh once, for the reason, and passed; the session before the fresh start is gone.
fn started_fresh_once(factory: &Factory, reason: &str) {
    for work in WORKS {
        let show = show_work_until(factory, work, AT_CONSENT);
        assert!(
            show.contains(&format!(
                "a session did not finish: {reason}; session fast, first, "
            )),
            "{show}"
        );
        assert!(
            history_line(&show, "Note visit 1: passed").contains("; session fast, fresh start, "),
            "{show}"
        );
        assert_eq!(scene_file(factory, &format!("{work}/sessions")).trim(), "2");
    }
    factory.write("scenes/go", "");
    thread::sleep(Duration::from_millis(500));
    for work in WORKS {
        assert!(
            !factory.path(&format!("scenes/{work}/1.after")).exists(),
            "the first session of {work} lived on"
        );
    }
}

#[test]
fn both_sessions_end_with_a_lost_executor_and_both_works_start_fresh_once() {
    let Some(mut factory) = Factory::start_processes("executor-two-lost-executor") else {
        return;
    };
    set_up(&factory);
    for work in WORKS {
        scene_of(&factory, work, 1, HELD);
        scene_of(&factory, work, 2, PASSED);
    }
    file_two_works(&factory);
    wait_for_both(&factory, "1.ready");

    factory.note("The executor is killed while the sessions of both works run.");
    factory.kill("factory-executor");
    for work in WORKS {
        show_work_until(&factory, work, "status: waiting for an executor at Note");
    }
    factory.note("The executor starts again.");
    factory.start_again("factory-executor");
    started_fresh_once(&factory, "the executor stopped during the session");
}

#[test]
fn both_sessions_end_with_a_lost_engine_and_both_fresh_sessions_run_at_once() {
    let Some(mut factory) = Factory::start_processes("executor-two-lost-engine") else {
        return;
    };
    set_up(&factory);
    for (work, other) in [("w1", "w2"), ("w2", "w1")] {
        scene_of(&factory, work, 1, HELD);
        scene_of(
            &factory,
            work,
            2,
            &format!(
                r#"touch "$scenes/2.ready"
for i in $(seq 100); do [ -e "$STAND_IN_SCENES/{other}/2.ready" ] && break; sleep 0.05; done
[ -e "$STAND_IN_SCENES/{other}/2.ready" ] || exit 5
{PASSED}
"#
            ),
        );
    }
    file_two_works(&factory);
    wait_for_both(&factory, "1.ready");

    factory.note("The engine is killed while the sessions of both works run, and starts again.");
    factory.kill("factory-engine");
    factory.start_again("factory-engine");
    started_fresh_once(&factory, "the engine stopped during the session");
}

#[test]
fn a_work_loses_no_step_where_neither_program_can_write_its_log() {
    let Some(mut factory) = Factory::start_processes("executor-full-logs") else {
        return;
    };
    set_up(&factory);
    factory.add_skills(&["fix"]);
    for program in ["factory-engine", "factory-executor"] {
        factory.start_again_with_full_log(program);
    }
    scene(&factory, 1, &format!("echo tokens 5 >&3\n{COMMITTED}"));

    factory.note("Neither program can write its log. One session takes the work to the hosting, where no scenario has a login.");
    let run = file_fix_work(&factory, "Fix the alert.");
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout
            .contains("stopped at open-pull-request: the hosting refused"),
        "{}",
        run.stdout
    );
    assert_eq!(scene_file(&factory, "sessions").trim(), "1");

    factory.note("The owner ends the work, and the executor removes its files.");
    let ended = factory.exits(0, &["work", "end", "--wait", "w1"]);
    assert!(!ended.contains("stayed on the executor"), "{ended}");
}

#[test]
fn an_engine_that_cannot_write_its_log_outlives_a_refused_thread_and_refused_records() {
    let Some(mut factory) = Factory::start_processes("engine-refused") else {
        return;
    };
    set_up(&factory);
    factory.start_again_with_full_log("factory-engine");
    // once it answers, its own threads run
    factory.ok(&["work", "list"]);

    factory.note("The system gives the engine no thread for a client, as where a session has taken every process the owner may have. Then it gives one again.");
    let before = factory.limit_threads("factory-engine", 1);
    let refused = factory.run(&["work", "list"]);
    factory.limit_threads("factory-engine", before);
    assert_eq!(refused.status, 1, "{}", refused.stdout);
    let told = &refused.stderr;
    assert!(
        told.starts_with("factory: refused (engine-unreachable): "),
        "{told}"
    );

    factory.note("The owner ends a work that no executor takes, and the store refuses the record of its cleanup twice.");
    factory.kill("factory-executor");
    // a shell writes the hook: had this process written it, a program that another scenario starts meanwhile would hold
    // it open, and Git could not run it
    let hook = r#"mkdir -p .git/hooks && cat > .git/hooks/commit-msg << 'end' && chmod +x .git/hooks/commit-msg
#!/bin/sh
grep -q 'cleaned up' "$1" || exit 0
! { mkdir .git/once || mkdir .git/twice; }
end"#;
    let store = factory.path("data/factory/workspace");
    let mut shell = Command::new("sh");
    let written = shell.args(["-c", hook]).current_dir(&store).status();
    assert!(written.unwrap().success());
    assert_eq!(file_build_work(&factory, REQUEST).status, 12);
    let ended = factory.exits(0, &["work", "end", "--wait", "w1"]);
    assert!(store.join(".git/twice").exists());
    assert!(
        ended.contains("\ncleanup left: the files of the work stayed on the executor"),
        "{ended}"
    );
}

pub fn hold_session(factory: &Factory, work: &str) -> bool {
    hold_execution(&factory.path(&format!("state/factory/works/{work}/folder")))
}

// Keeps the end of the execution that is granted the path from being confirmed: it traces the first process of its
// namespace, as bubblewrap started it, and a traced process stays there after its end until the thread that traces it
// ends too.
pub fn hold_execution(granted: &Path) -> bool {
    let own = fs::read_link("/proc/self/ns/pid").unwrap();
    let init = (0..500).find_map(|_| {
        thread::sleep(Duration::from_millis(10));
        fs::read_dir("/proc").unwrap().flatten().find(|process| {
            let command = fs::read(process.path().join("cmdline")).unwrap_or_default();
            String::from_utf8_lossy(&command).contains(granted.to_string_lossy().as_ref())
                && fs::read_link(process.path().join("ns/pid")).is_ok_and(|of| of != own)
        })
    });
    let init: i32 = init.unwrap().file_name().to_str().unwrap().parse().unwrap();
    let none = std::ptr::null_mut::<u8>();
    let held = unsafe { libc::ptrace(libc::PTRACE_SEIZE, init, none, none) } == 0;
    if !held {
        eprintln!("skipped: this machine lets no process trace another");
    }
    held
}

#[test]
fn an_end_that_cannot_be_confirmed_ends_the_executor_and_the_sessions_of_the_other_works() {
    let Some(mut factory) = Factory::start_processes("executor-unconfirmed") else {
        return;
    };
    set_up(&factory);
    for work in WORKS {
        scene_of(&factory, work, 1, HELD);
    }
    file_two_works(&factory);
    wait_for_both(&factory, "1.ready");
    if !hold_session(&factory, "w1") {
        return;
    }

    factory.note("The owner ends w1, and a process of its session cannot go away.");
    factory.ok(&["work", "end", "w1"]);
    show_work_until(
        &factory,
        "w2",
        "Note visit 1: a session did not finish: the executor stopped during the session; ",
    );
    factory.write("scenes/go", "");
    thread::sleep(Duration::from_millis(500));
    assert!(
        !factory.path("scenes/w2/1.after").exists(),
        "the session of w2 outlived its executor"
    );
    let log = read(&factory.path("factory-executor.log"));
    assert!(
        log.contains("factory-executor: an execution could not be confirmed as ended; the executor takes no more work: work w1: the session: unresolved execution: processes of pid namespace "),
        "{log}"
    );
    assert_eq!(factory.kill("factory-executor"), Some(10));
}

pub const COMMITTED: &str = r#"cd "$(repository api)"
printf 'fn alert() {}\n' > alert.rs
git commit --quiet --all --message 'fix the alert'
mkdir -p "$folder/steps/pull-request"
printf 'Fix the alert\n' > "$folder/steps/pull-request/api.md"
printf '{"verdict":"passed"}' > "$result"
"#;

#[test]
fn a_session_whose_recorded_commit_is_nowhere_ends_its_step_with_a_sentence_that_says_so() {
    let Some(mut factory) = Factory::start_processes("executor-lost-commit") else {
        return;
    };
    set_up(&factory);
    let flow = "flow quick\nrounds 1\nsession Build class=standard\nconsent Approve back=Build\n";
    factory.write("quick.flow", flow);
    factory.ok(&["flow", "add", "quick.flow"]);
    scene(&factory, 1, COMMITTED);
    let mut filing = vec!["work", "file", "bookshop", "--flow", "quick", "--wait"];
    filing.extend(["--harness", "stand-in", "--repository", "api", "Fix it."]);
    let shown = factory.exits(10, &filing);
    let commit = shown.split_once("recorded commit: api ").unwrap().1;
    let commit = commit.lines().next().unwrap();

    factory.note("The machine is a new one: it has a mirror of the hosting, and what w1 handed over and never pushed is gone.");
    factory.kill("factory-executor");
    fs::remove_dir_all(factory.path("state/factory/works/w1")).unwrap();
    factory.start_again("factory-executor");
    let again = ["consent", "w1", "fail", "--remark", "Again.", "--wait"];
    let shown = factory.exits(11, &again);
    let told = format!(
        "fresh starts: repository api: the recorded commit {commit} is lost: neither the hosting nor this machine has it, so it was never pushed or its branch is gone"
    );
    let stop = shown.lines().find(|line| line.starts_with("status: "));
    assert!(stop.unwrap().contains(&told), "{shown}");
}

fn file_fix_work(factory: &Factory, request: &str) -> Run {
    factory.run(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "fix",
        "--harness",
        "stand-in",
        "--repository",
        "api",
        "--read-only",
        "web",
        "--wait",
        request,
    ])
}

#[test]
fn a_build_that_commits_nothing_goes_back_from_open_pull_request_at_the_cost_of_a_round() {
    let Some(factory) = Factory::start_processes("executor-no-commit") else {
        return;
    };
    set_up(&factory);
    factory.add_skills(&["fix"]);
    scene(
        &factory,
        1,
        r#"mkdir "$folder/steps/pull-request"
printf 'Fix the alert\n' > "$folder/steps/pull-request/api.md"
printf '{"verdict":"passed"}' > "$result"
"#,
    );
    scene(
        &factory,
        2,
        &format!("cp \"$folder/factory/open-pull-request.md\" \"$scenes/2.report\"\n{COMMITTED}"),
    );

    factory.note("The owner files a fix work whose Build describes a pull request and commits nothing; its second Build commits.");
    let run = file_fix_work(&factory, "Fix the alert.");
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    assert!(
        history_line(&run.stdout, "open-pull-request visit 1")
            .contains("not passed, report factory/open-pull-request.md"),
        "{}",
        run.stdout
    );
    assert!(run.stdout.contains("rounds used: 1 of 3"), "{}", run.stdout);
    assert_eq!(
        scene_file(&factory, "2.report"),
        "No repository of the work has a recorded commit, so there is no branch to publish.\n"
    );
    // with a commit the operation goes to the hosting, where no scenario has a login
    assert!(
        run.stdout
            .contains("stopped at open-pull-request: the hosting refused"),
        "{}",
        run.stdout
    );
    let log = read(&factory.path("factory-engine.log"));
    for visit in 1..=2 {
        let line = format!(
            "factory-engine: w1 open-pull-request visit {visit}: 0 hosting requests in its last turn, rate limit unknown\n"
        );
        assert!(log.contains(&line), "{log}");
    }
}

#[test]
fn a_build_that_only_took_in_the_moved_base_hands_the_branch_over_with_it() {
    let Some(factory) = Factory::start_processes("executor-only-base") else {
        return;
    };
    set_up(&factory);
    // the base moves once the work has its start commit
    let waits = "touch \"$scenes/1.ready\"\nwhile [ ! -e \"$scenes/1.go\" ]; do sleep 0.05; done\n";
    scene(&factory, 1, &format!("{waits}{PASSED}\n"));
    let merges = "cd \"$(repository api)\"\ngit merge --quiet origin/main\n";
    scene(&factory, 2, &format!("{merges}{PASSED}\n"));
    let asks = r#"git -C "$(repository api)" log --format=%s > "$scenes/3.log"
printf '{"verdict":"question","questions":[{"question":"a or b?"}]}' > "$result"
"#;
    scene(&factory, 3, asks);

    factory.note(
        "The base branch moves during Plan; Build merges it and commits nothing, and Review looks.",
    );
    let mut filing = vec!["work", "file", "bookshop", "--flow", "build", "--wait"];
    filing.extend(["--harness", "stand-in", "--repository", "api", REQUEST]);
    let filing = factory.begin(&filing);
    wait_for_file(&factory, "1.ready");
    let moved = ["commit", "--quiet", "--allow-empty", "--message", "moved"];
    factory.git(&mirror("api"), &moved);
    let head = trimmed(factory.git(&mirror("api"), &["rev-parse", "HEAD"]));
    factory.write("scenes/1.go", "");
    let run = filing.finish(&factory);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    let recorded = format!("\nrecorded commit: api {head}\n");
    assert!(
        run.stdout.contains(&recorded),
        "{recorded} in {}",
        run.stdout
    );
    assert_eq!(scene_file(&factory, "3.log"), "moved\nbase\n");
}

#[test]
fn the_cleanup_asks_the_hosting_only_about_a_work_that_stood_at_open_pull_request() {
    let Some(factory) = Factory::start_processes("executor-cleanup-hosting") else {
        return;
    };
    set_up(&factory);
    factory.add_skills(&["fix"]);
    scene(
        &factory,
        1,
        r#"printf '{"verdict":"question","questions":[{"question":"Which alert?"}]}' > "$result"
"#,
    );
    scene(&factory, 2, COMMITTED);

    factory.note("The owner ends a work that writes to api before it reached Open pull request: nothing of it is on the hosting.");
    let run = file_fix_work(&factory, "Fix an alert.");
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    let ended = factory.exits(0, &["work", "end", "--wait", "w1"]);
    assert!(ended.contains("status: ended by the owner\n"), "{ended}");
    assert!(!ended.contains("cleanup left"), "{ended}");

    factory.note("The owner ends a work that stood at Open pull request: the cleanup asks the hosting, where no scenario has a login.");
    let run = file_fix_work(&factory, "Fix the alert.");
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    let advice = "; log in to `gh` on this machine and answer `retry` (repository api)\n";
    assert!(run.stdout.contains(advice), "{}", run.stdout);
    let ended = factory.exits(0, &["work", "end", "--wait", "w2"]);
    assert!(
        ended.contains(
            "cleanup left: the branch factory/main/w2 of api may still be there: the hosting login of `gh` on this machine does not work"
        ),
        "{ended}"
    );
    // an ended work takes no `retry`
    let mut left = ended.lines().filter(|line| line.contains("cleanup left"));
    assert!(left.all(|line| !line.contains("retry")), "{ended}");
}

pub fn show_until(factory: &Factory, wanted: &str) -> String {
    show_work_until(factory, "w1", wanted)
}

pub fn show_work_until(factory: &Factory, work: &str, wanted: &str) -> String {
    let mut last = String::new();
    for _ in 0..500 {
        // the filing that `begin` started may not have reached the engine yet
        let show = factory.run(&["work", "show", work]);
        if show.status == 0 && show.stdout.contains(wanted) {
            return show.stdout;
        }
        last = show.stdout;
        thread::sleep(Duration::from_millis(20));
    }
    panic!("work show {work} never held {wanted}: {last}");
}

#[test]
fn a_step_that_cannot_be_prepared_is_tried_again_after_its_wait_and_not_at_every_view_of_its_work()
{
    let Some(factory) = Factory::start_processes("executor-not-prepared") else {
        return;
    };
    set_up(&factory);
    factory.write("asking.flow", ASKING_FLOW);
    factory.ok(&["flow", "add", "asking.flow"]);
    scene(&factory, 1, PASSED);
    // the store cannot read the instructions of api while a link to itself stands in their place
    let instructions = factory.path("data/factory/workspace/projects/bookshop/instructions/api.md");
    fs::rename(&instructions, factory.path("kept.md")).unwrap();
    std::os::unix::fs::symlink("api.md", &instructions).unwrap();

    factory
        .note("The engine cannot prepare the Note step of w1, and the state of the work says why.");
    let filed_at = std::time::Instant::now();
    factory.ok(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "asking",
        "--harness",
        "stand-in",
        "--repository",
        "api",
        "Greet the readers.",
    ]);
    show_until(
        &factory,
        "status: waiting for an executor at Note: Too many levels of symbolic links (os error 40)\n",
    );

    factory.note("The instructions can be read again. The step runs with no command of the owner, and a view of its work does not hurry it.");
    fs::rename(factory.path("kept.md"), &instructions).unwrap();
    show_until(
        &factory,
        "status: waiting for the owner's consent at Approve",
    );
    assert!(
        filed_at.elapsed() >= Duration::from_secs(1),
        "the wait of the step was not held"
    );
}

#[test]
fn the_running_total_reaches_the_state_of_the_work_and_the_usage_its_history() {
    let Some(factory) = Factory::start_processes("executor-usage") else {
        return;
    };
    set_up(&factory);
    scene(&factory, 1, "echo tokens 1500 >&3\n");
    after_remark(
        &factory,
        1,
        &format!(
            "while [ ! -f \"$scenes/go\" ]; do sleep 0.1; done\necho tokens 2500 >&3\n{PASSED}\n"
        ),
    );
    scene(&factory, 2, "sleep 30\n");

    factory.note(
        "The Plan session reports 1500 tokens at its first turn end, which leaves no result, and waits after the reminder.",
    );
    let filing = factory.begin(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "build",
        "--harness",
        "stand-in",
        "--read-only",
        "api",
        "--wait",
        "Plan with a running total.",
    ]);
    let show = show_until(&factory, "tokens so far");
    let running = show
        .lines()
        .find(|line| line.starts_with("session: "))
        .unwrap();
    assert!(
        running.starts_with("session: Plan visit 1, strong, first, ")
            && running.ends_with(" s, 1500 tokens so far"),
        "{show}"
    );

    factory.note("The session goes on, reports 2500 tokens and hands its result over.");
    factory.write("scenes/go", "");
    let show = show_until(&factory, "Plan visit 1: passed");
    assert!(
        history_line(&show, "Plan visit 1").ends_with(" s, 2500 tokens"),
        "{show}"
    );
    assert!(
        show.contains("tokens: 2500, repeated sessions 0\n"),
        "{show}"
    );
    factory.exits(0, &["work", "end", "--wait", "w1"]);
    assert_eq!(filing.finish(&factory).status, 13);
}
