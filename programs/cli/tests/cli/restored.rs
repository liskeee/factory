use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use crate::children;
use crate::executor::{
    COMMITTED, ONE_PULL_REQUEST, PASSED, program, scene_of, set_up, show_work_until, wait_for_file,
};
use crate::session_limit;
use crate::store::{ENGINE_CHANNEL, STORE, at_next, of_format_1, signal};
use crate::support::{Factory, identified, read};

const COPY: &str = "data/copy";
const MARKER: &str = "data/factory/restored";

const FLOWS: [(&str, &str); 2] = [
    (
        "checked.flow",
        "flow checked\nrounds 1\nsession Build class=standard\noperation wait-for-checks back=Build\n",
    ),
    (
        "quick.flow",
        "flow quick\nrounds 1\nsession Build class=standard\nconsent Approve back=Build\n",
    ),
];

// the store as a backup of this moment holds it
fn back_up(factory: &Factory) {
    factory.git("data", &["clone", "--quiet", "factory/workspace", "copy"]);
}

// leaves the marker of a restore of the backup, which names its last commit
fn mark(factory: &Factory, marker: &str) -> String {
    let commit = factory.git(COPY, &["rev-parse", "HEAD"]);
    let commit = format!(r#"{{"commit":"{}","#, commit.trim());
    let marker = marker.replacen('{', &commit, 1);
    factory.write(MARKER, &marker);
    marker
}

// puts the backup in the place of the store, with the marker that a restore leaves
fn restore(factory: &Factory, marker: &str) -> String {
    let marker = mark(factory, marker);
    fs::remove_dir_all(factory.path(STORE)).unwrap();
    fs::rename(factory.path(COPY), factory.path(STORE)).unwrap();
    marker
}

// a session is known by the second of its start: no owner is as fast as a scenario, which could start two in one
pub fn next_second() {
    thread::sleep(Duration::from_secs(1));
}

// Starts an engine that waits for the lock of the store, which the test holds, and gives its process id too. It stands
// still there until it gets `-CONT`: it waits for one second alone, and the test may need more on a machine under load.
fn waiting_engine(factory: &Factory) -> (Child, u32) {
    let mut engine = factory.program("factory-engine");
    let started = engine.stderr(Stdio::piped()).spawn().unwrap();
    // the engine has read the marker once as it opens the lock; it is the child of `timeout`
    let children = format!("/proc/{0}/task/{0}/children", started.id());
    let mut id = String::new();
    let waits = (0..500).any(|_| {
        thread::sleep(Duration::from_millis(10));
        id = fs::read_to_string(&children).unwrap();
        fs::read_dir(format!("/proc/{}/fd", id.trim())).is_ok_and(|open| {
            open.flatten().any(|file| {
                fs::read_link(file.path()).is_ok_and(|file| file.ends_with("factory.lock"))
            })
        })
    });
    assert!(waits, "the engine never came to the lock of the store");
    let id = id.trim().parse().unwrap();
    signal(id, "-STOP");
    (started, id)
}

// The addresses of the requests to the hosting so far, without the two lists that the look for what is newer than the
// backup reads.
fn asked_for_works(factory: &Factory) -> Vec<String> {
    let asked = fs::read_to_string(factory.path("asked")).unwrap_or_default();
    let look = |url: &&str| url.contains("/git/matching-refs/") || url.contains("&sort=created&");
    let urls = asked.lines().filter(|line| line.starts_with("url = "));
    urls.filter(|url| !look(url)).map(str::to_string).collect()
}

// the lines of the log that hold a restore
fn restores(factory: &Factory) -> Vec<String> {
    let log = read(&factory.path(&format!("{STORE}/events.jsonl")));
    let lines = log
        .lines()
        .filter(|line| line.contains(r#""event":"restored""#));
    lines.map(str::to_string).collect()
}

#[test]
fn the_first_start_on_a_restored_store_stops_each_step_in_progress_and_repeats_none_by_itself() {
    let polls = [("FACTORY_POLL_SECONDS", "1".to_string())];
    let Some(mut factory) = Factory::start_processes_with("restored", &[], &polls) else {
        return;
    };
    program(&factory, "gh", "echo token");
    program(&factory, "curl", ONE_PULL_REQUEST);
    factory.write("scenes/pull", "open\n");
    factory.write("scenes/check", "in_progress\n");
    set_up(&factory);
    for (file, flow) in FLOWS {
        factory.write(file, flow);
        factory.ok(&["flow", "add", file]);
    }
    let file = |flow: &str, wait: &[&str]| {
        let mut filing = vec!["work", "file", "bookshop", "--flow", flow];
        filing.extend(["--harness", "stand-in", "--repository", "api"]);
        filing.push("Fix the alert.");
        factory.run(&[&filing[..], wait].concat()).stdout
    };
    let commit = "git rev-parse HEAD > \"$scenes/../commit\"\n";
    scene_of(&factory, "w1", 1, &format!("{COMMITTED}{commit}"));
    let held = r#"printf 'half\n' > "$folder/steps/half.md"
touch "$scenes/runs"
sleep 60
"#;
    scene_of(&factory, "w2", 1, held);
    // of a session that starts fresh: the files of the one before are gone
    scene_of(
        &factory,
        "w2",
        2,
        &format!("[ ! -e \"$folder/steps/half.md\" ]\n{PASSED}\n"),
    );
    // the session of w3 after the backup, and one that finds nothing of it
    let newer = r#"cd "$(repository api)"
git commit --quiet --allow-empty --message newer
touch draft.rs "$folder/steps/newer.md"
"#;
    scene_of(&factory, "w3", 1, &format!("{newer}{PASSED}\n"));
    let anew = r#"[ ! -e "$folder/steps/newer.md" ]
cd "$(repository api)"
[ ! -e draft.rs ]
[ "$(git log --format=%s)" = base ]
"#;
    scene_of(&factory, "w3", 2, &format!("{anew}{PASSED}\n"));
    for work in ["w4", "w5"] {
        scene_of(&factory, work, 1, PASSED);
    }
    let consent = "status: waiting for the owner's consent at Approve\n";

    factory.note("At the backup w1 waits for its checks, the session of w2 runs, and w3 waits for a place with no session of its own.");
    factory.ok(&["harness", "limit", "stand-in", "1"]);
    file("checked", &[]);
    show_work_until(&factory, "w1", "status: running wait-for-checks\n");
    file("quick", &[]);
    wait_for_file(&factory, "w2/runs");
    file("quick", &[]);
    let waits = "status: waiting for a free place on stand-in at Build\n";
    show_work_until(&factory, "w3", waits);
    back_up(&factory);

    factory.note("After it w3 goes on, and the owner files w4. Then both programs end, and the backup is restored.");
    factory.ok(&["harness", "limit", "stand-in", "3"]);
    show_work_until(&factory, "w3", consent);
    assert!(file("quick", &["--wait"]).contains(consent));
    factory.kill("factory-engine");
    factory.kill("factory-executor");
    // the backup is one of the engine before this one
    of_format_1(&factory, COPY);
    let marker = r#"{"at":1798005300,"file":"/backups/factory.tar"}"#;
    restore(&factory, marker);
    // a request that was on its way as the engine was killed is written down by then
    next_second();
    let asked = asked_for_works(&factory);
    factory.start_again("factory-executor");
    factory.start_again("factory-engine");
    assert!(!factory.path(MARKER).exists());

    factory.note("All three are stopped, and each says why and what it takes: the log does not tell whether w3 went on after the backup, and what its session left stays until the owner answers.");
    let reason = "the step was in progress in the restored backup";
    let takes = "takes: retry, end\n";
    let shown = factory.ok(&["work", "show", "w1"]);
    let stopped = format!("status: stopped at wait-for-checks: {reason}\n{takes}");
    assert!(shown.contains(&stopped), "{shown}");
    let stopped = format!("status: stopped at Build: {reason}\n{takes}");
    let shown = factory.ok(&["work", "show", "w3"]);
    assert!(shown.contains(&stopped), "{shown}");
    for left in ["folder/steps/newer.md", "repositories/api/draft.rs"] {
        assert!(
            factory
                .path(&format!("state/factory/works/w3/{left}"))
                .exists()
        );
    }
    let shown = factory.ok(&["work", "show", "w2"]);
    assert!(shown.contains(&stopped), "{shown}");
    let lost = "  Build visit 1: a session did not finish: the backup was made during the session; session standard, first, 0 s, tokens unknown\n";
    assert!(shown.contains(lost), "{shown}");
    let json = factory.ok(&["--json", "work", "show", "w2"]);
    let status = format!(
        r#""status":{{"commands":["retry","end"],"reason":"{reason}","state":"stopped","step":"Build","stop":"restored"}}"#
    );
    assert!(json.contains(&status), "{json}");
    let pending = factory.ok(&["pending"]);
    for (work, step) in [("w1", "wait-for-checks"), ("w2", "Build"), ("w3", "Build")] {
        assert!(
            pending.contains(&format!("stopped at {step}: {reason}")),
            "{pending}"
        );
        for command in ["retry", "end"] {
            assert!(pending.contains(&format!("factory work {command} {work}")));
        }
        assert!(!pending.contains(&format!("factory work back {work}")));
        assert!(!pending.contains(&format!("factory work pass {work}")));
        for (code, command) in [
            (
                "no-back",
                &["back", work, "--to", "Build", "--remark", "Again."][..],
            ),
            ("no-pass", &["pass", work]),
        ] {
            let run = factory.run(&[&["work"], command].concat());
            assert_eq!(run.status, 1, "{}{}", run.stdout, run.stderr);
            assert!(run.stderr.contains(code), "{}", run.stderr);
            assert!(run.stderr.contains("takes retry, end"), "{}", run.stderr);
        }
    }
    assert_eq!(
        factory.ok(&["work", "files", "w2", "--unfinished"]),
        "steps/half.md  unfinished Build visit 1\n"
    );

    factory.note("The next start of the engine stops nothing again. The hosting was asked for nothing of a work since the restore.");
    let log = |factory: &Factory| read(&factory.path(&format!("{STORE}/events.jsonl")));
    let before = log(&factory);
    factory.kill("factory-engine");
    factory.start_again("factory-engine");
    assert_eq!(log(&factory), before);
    let raises = ["log", "--format=%s", "--", "format"];
    let raises = factory.git(STORE, &raises);
    let raise = raises.lines().next().unwrap();
    assert!(
        raise.ends_with(": the store was restored from a backup"),
        "{raises}"
    );
    let [restored] = &restores(&factory)[..] else {
        panic!("not one restore in the log");
    };
    let event =
        r#"[{"event":"restored","at":1798005300,"file":"/backups/factory.tar","last_work":4},"#;
    assert!(restored.contains(event), "{restored}");
    assert_eq!(asked_for_works(&factory), asked);

    factory.note("The owner runs the steps again. The next work is w5: the executor holds the files of a w4 that the backup does not know.");
    let run = factory.exits(10, &["work", "retry", "w2", "--wait"]);
    assert!(run.contains("  Build visit 2: passed"), "{run}");
    let run = factory.exits(10, &["work", "retry", "w3", "--wait"]);
    assert!(run.contains("  Build visit 2: passed"), "{run}");
    factory.write("scenes/check", "completed\n");
    let run = factory.exits(0, &["work", "retry", "w1", "--wait"]);
    assert!(run.contains("status: ended\n"), "{run}");
    let filed = factory.exits(10, &session_limit::filing("quick", "stand-in", true));
    assert!(filed.starts_with("filed w5\n"), "{filed}");
}

#[test]
fn no_new_work_gets_a_number_that_the_machine_or_the_marker_knows_from_before_the_restore() {
    let mut factory = Factory::without_programs("restored-numbers");
    factory.spawn("factory-engine", &[], ENGINE_CHANNEL);
    session_limit::set_up(&factory);
    let filing = session_limit::filing("quick", "stand-in", false);
    assert_eq!(identified(&factory.ok(&filing)).1, "filed w1\n");
    let checked = session_limit::filing("checked", "stand-in", true);
    let shown = factory.exits(11, &checked);
    let stopped = "status: stopped at wait-for-checks: the checks gave no result: no repository of the work has a recorded commit, so no pull request has checks\n";
    assert!(shown.contains(stopped), "{shown}");

    factory.note("The executor holds the files of w7, and those of a w9 that it set aside.");
    let works = "state/factory/works";
    for held in ["w7", "w9.replaced-20261201T101500Z", "w12x", "notes"] {
        fs::create_dir_all(factory.path(&format!("{works}/{held}"))).unwrap();
    }
    back_up(&factory);
    factory.kill("factory-engine");
    restore(&factory, r#"{"at":1798005300,"file":"/backups/1.tar"}"#);
    factory.start_again("factory-engine");
    assert_eq!(identified(&factory.ok(&filing)).1, "filed w10\n");
    // a step that waited for the owner in the backup keeps its own stop
    let shown = factory.ok(&["work", "show", "w2"]);
    assert!(shown.contains(stopped), "{shown}");

    factory.note("The files are gone, and the count goes on after a second start too.");
    fs::remove_dir_all(factory.path(works)).unwrap();
    factory.kill("factory-engine");
    factory.start_again("factory-engine");
    assert_eq!(identified(&factory.ok(&filing)).1, "filed w11\n");

    factory.note("The marker of a later restore names the highest number of the store it replaced. The executor holds the files of a lower one.");
    fs::create_dir_all(factory.path(&format!("{works}/w12"))).unwrap();
    back_up(&factory);
    factory.kill("factory-engine");
    restore(
        &factory,
        r#"{"at":1798005400,"file":"/backups/2.tar","last_work":20}"#,
    );
    factory.start_again("factory-engine");
    assert_eq!(identified(&factory.ok(&filing)).1, "filed w21\n");
    assert_eq!(restores(&factory).len(), 2);
}

#[test]
fn an_engine_killed_before_it_removed_the_marker_records_the_restore_once() {
    let mut factory = Factory::without_programs("restored-killed");
    factory.spawn("factory-engine", &[], ENGINE_CHANNEL);
    session_limit::set_up(&factory);
    let filing = session_limit::filing("quick", "stand-in", false);
    factory.ok(&filing);
    back_up(&factory);
    factory.kill("factory-engine");
    of_format_1(&factory, COPY);
    restore(&factory, r#"{"at":1798005300,"file":"/backups/1.tar"}"#);

    factory.note("The engine is killed once the restore is recorded, and starts again.");
    let hooks = format!("{STORE}/.git/hooks");
    at_next(&factory, &hooks, "post-commit", "kill -KILL $engine");
    let killed = factory.program("factory-engine").output().unwrap();
    assert_eq!(killed.status.code(), None);
    assert!(factory.path(MARKER).exists());
    assert_eq!(restores(&factory).len(), 1);
    factory.start_again("factory-engine");
    assert!(!factory.path(MARKER).exists());
    assert_eq!(restores(&factory).len(), 1);
    assert_eq!(identified(&factory.ok(&filing)).1, "filed w2\n");
}

#[test]
fn an_engine_that_waited_for_the_store_while_it_was_replaced_finds_the_marker_too() {
    let mut factory = Factory::without_programs("restored-meanwhile");
    factory.spawn("factory-engine", &[], ENGINE_CHANNEL);
    session_limit::set_up(&factory);
    back_up(&factory);
    factory.kill("factory-engine");

    factory.note("The restore holds the store as the engine starts, and puts the backup there before it lets go.");
    let lock = File::open(factory.path(&format!("{STORE}/.git/factory.lock"))).unwrap();
    lock.lock().unwrap();
    let (mut started, engine) = waiting_engine(&factory);
    let data = File::open(factory.path("data/factory")).unwrap();
    assert!(
        data.try_lock().is_err(),
        "a restore could begin before the engine has the store"
    );
    restore(&factory, r#"{"at":1798005300,"file":"/backups/1.tar"}"#);
    lock.unlock().unwrap();
    signal(engine, "-CONT");
    for _ in 0..500 {
        if factory.run(&["work", "list"]).status == 0 {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    // `timeout` hands it on to the engine
    signal(started.id(), "-TERM");
    started.wait().unwrap();
    assert!(!factory.path(MARKER).exists());
    assert_eq!(restores(&factory).len(), 1);
}

#[test]
fn an_engine_that_cannot_record_the_restore_or_remove_its_marker_does_not_start() {
    let mut factory = Factory::without_programs("restored-unrecorded");
    factory.spawn("factory-engine", &[], ENGINE_CHANNEL);
    session_limit::set_up(&factory);
    back_up(&factory);
    factory.kill("factory-engine");
    let marker = restore(&factory, r#"{"at":1798005300,"file":"/backups/1.tar"}"#);
    let refused = |reason: &str, recorded: usize| {
        let output = factory.program("factory-engine").output().unwrap();
        let told = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{told}");
        assert!(
            told.starts_with(&format!("factory-engine: {reason}")),
            "{told}"
        );
        assert!(factory.path(MARKER).exists());
        assert_eq!(restores(&factory).len(), recorded);
    };

    factory.note("The works of the executor cannot be read, so a number could be given twice.");
    let works = factory.path("state/factory/works");
    fs::create_dir_all(works.parent().unwrap()).unwrap();
    fs::write(&works, "").unwrap();
    let place = works.display();
    refused(
        &format!("cannot read the works of the executor at {place}: "),
        0,
    );
    fs::remove_file(&works).unwrap();

    factory.note("The store takes no record of the restore.");
    let hooks = format!("{STORE}/.git/hooks");
    at_next(&factory, &hooks, "pre-commit", "exit 1");
    refused("cannot record the restore of the store: ", 0);

    factory.note("The restore is recorded, and its marker cannot be removed.");
    // a directory is no file to remove, also for root
    let replaced = "rm ../restored && mkdir ../restored";
    at_next(&factory, &hooks, "post-commit", replaced);
    let place = factory.path(MARKER).display().to_string();
    refused(
        &format!("cannot remove the marker of the restore at {place}: "),
        1,
    );
    fs::remove_dir(factory.path(MARKER)).unwrap();
    factory.write(MARKER, &marker);
    factory.start_again("factory-engine");
    assert!(!factory.path(MARKER).exists());
    assert_eq!(restores(&factory).len(), 1);
}

#[test]
fn an_engine_starts_on_no_marker_it_cannot_read_and_on_none_without_a_store() {
    let mut factory = Factory::without_programs("restored-refused");
    let marker = factory.path(MARKER).display().to_string();
    let refused = |reason: &str| {
        let output = factory.program("factory-engine").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        let told = String::from_utf8(output.stderr).unwrap();
        let start = format!("factory-engine: the marker of a restore at {marker} {reason}");
        assert!(told.starts_with(&start), "{told}");
        assert!(!factory.path(ENGINE_CHANNEL).exists());
        told
    };

    factory.note("A restore was cut short between its marker and its store.");
    fs::create_dir_all(factory.path("data/factory")).unwrap();
    factory.write(
        MARKER,
        r#"{"at":1798005300,"file":"/backups/1.tar","commit":"1f0c"}"#,
    );
    let again = "; restore the backup again with `factory restore /backups/1.tar`\n";
    let told = refused("has no store beside it; ");
    assert!(told.ends_with(again), "{told}");
    assert!(!factory.path(STORE).exists());
    fs::create_dir(factory.path(STORE)).unwrap();
    refused("has no store beside it; ");
    // fails where something was made in it
    fs::remove_dir(factory.path(STORE)).unwrap();

    factory.note("The marker does not read.");
    // the last one names no store
    let nameless = r#"{"at":1798005300,"file":"/backups/1.tar"}"#;
    for text in ["", "yesterday\n", r#"{"at":1798005300}"#, nameless] {
        factory.write(MARKER, text);
        let told = refused("cannot be read: ");
        let again = "; restore the backup again with `factory restore <file>`\n";
        assert!(told.ends_with(again), "{told}");
        assert!(!factory.path(STORE).exists());
    }
    fs::remove_file(factory.path(MARKER)).unwrap();
    factory.spawn("factory-engine", &[], ENGINE_CHANNEL);
}

#[test]
fn a_session_that_goes_on_takes_over_nothing_that_is_newer_than_the_backup() {
    let Some(mut factory) = Factory::start_processes("restored-answer") else {
        return;
    };
    set_up(&factory);
    let (file, flow) = FLOWS[1];
    factory.write(file, flow);
    factory.ok(&["flow", "add", file]);
    let asks = r#"cd "$(repository api)"
echo half > draft.rs
printf '{"verdict":"question","questions":[{"question":"By mail or by SMS?"}]}' > "$result"
"#;
    let commits = r#"cd "$(repository api)"
git add --all
git commit --quiet --message mail
"#;
    let looks = r#"cd "$(repository api)"
{ git log --format=%s; git status --short; ls "$folder/steps"; } > "$scenes/found"
"#;
    let mut filing = session_limit::filing("quick", "stand-in", true);
    filing.extend(["--repository", "api"]);
    for work in ["w1", "w2"] {
        scene_of(&factory, work, 1, asks);
        factory.exits(10, &filing);
    }
    scene_of(&factory, "w1", 2, &format!("{commits}{PASSED}\n"));
    let cut = "echo no-login The token was refused. >&3\n";
    scene_of(&factory, "w3", 1, cut);
    let writes = "touch \"$folder/steps/newer.md\"\n";
    scene_of(&factory, "w3", 2, &format!("{writes}{PASSED}\n"));
    for (work, session) in [("w1", 3), ("w2", 2), ("w3", 3)] {
        scene_of(&factory, work, session, &format!("{looks}{PASSED}\n"));
    }
    let host_tools = |tool| ["project", "host-tools", "bookshop", tool];

    factory.note("At the backup w1 and w2 wait for an answer, and w3 is stopped before the session that starts its step fresh.");
    filing.retain(|argument| *argument != "--wait");
    factory.ok(&filing);
    show_work_until(&factory, "w3", "status: waiting for stand-in to be resumed");
    factory.ok(&host_tools("no-such-tool"));
    factory.ok(&["harness", "resume", "stand-in"]);
    show_work_until(
        &factory,
        "w3",
        "status: stopped at Build: the machine has no",
    );
    back_up(&factory);
    next_second();

    factory.note("After it the owner answers w1, whose session commits, and retries w3, whose session writes a file of the step.");
    factory.ok(&host_tools("sh"));
    // one record more, so that the start of w1 has the number that its start after the restore gets
    factory.ok(&["harness", "limit", "stand-in", "3"]);
    factory.exits(10, &["answer", "w1", "By mail.", "--wait"]);
    factory.exits(10, &["work", "retry", "w3", "--wait"]);
    factory.kill("factory-engine");
    factory.kill("factory-executor");
    next_second();
    restore(
        &factory,
        r#"{"at":1798005300,"file":"/backups/factory.tar"}"#,
    );
    factory.start_again("factory-executor");
    factory.start_again("factory-engine");

    factory.note("The sessions of w1 and w3 start from the recorded commit and are told of nothing that was left. That of w2 gets what the one that asked left.");
    factory.ok(&host_tools("sh"));
    let answer = |work| ["answer", work, "By SMS.", "--wait"];
    let told = "that the session which asked could write to are as it left them, with its unfinished work.\n";
    for (work, command, found, holds, left) in [
        ("w1", answer("w1"), "base\n", "Answer: By SMS.\n", false),
        (
            "w2",
            answer("w2"),
            "base\n?? draft.rs\n",
            "Answer: By SMS.\n",
            true,
        ),
        (
            "w3",
            ["work", "retry", "w3", "--wait"],
            "base\n",
            "The token was refused; log in with the stand-in harness itself.\n",
            false,
        ),
    ] {
        factory.exits(10, &command);
        assert_eq!(
            read(&factory.path(&format!("scenes/{work}/found"))),
            found,
            "{work}"
        );
        let message = format!("state/factory/works/{work}/session/first-message.md");
        let message = read(&factory.path(&message));
        assert!(message.contains(holds), "{message}");
        assert_eq!(message.contains(told), left, "{message}");
    }
}

// every name below the directory of a work on the executor, and the sum of the content of each file
pub fn listing(directory: &Path) -> String {
    let list = "find . | sort; find . -type f -exec sha256sum {} + | sort";
    let listed = Command::new("sh")
        .args(["-ec", list])
        .current_dir(directory)
        .output()
        .unwrap();
    assert!(listed.status.success(), "{listed:?}");
    String::from_utf8(listed.stdout).unwrap()
}

// what the executor set aside of the works of this number, the oldest first
fn set_aside(factory: &Factory, work: &str) -> Vec<PathBuf> {
    let works = fs::read_dir(factory.path("state/factory/works")).unwrap();
    let mut aside: Vec<_> = works
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let name = path.file_name().unwrap().to_str().unwrap();
            name.starts_with(&format!("{work}.replaced-"))
        })
        .collect();
    aside.sort();
    aside
}

#[test]
fn a_work_takes_over_no_files_of_another_store_and_removes_none_of_them() {
    let Some(mut factory) = Factory::start_processes("another-store") else {
        return;
    };
    set_up(&factory);
    let (file, flow) = FLOWS[1];
    factory.write(file, flow);
    factory.ok(&["flow", "add", file]);
    let leaves = r#"cd "$(repository api)"
echo kept.txt >> .git/info/exclude
echo kept > kept.txt
echo draft > draft.rs
"#;
    let mut filing = session_limit::filing("quick", "stand-in", true);
    filing.extend(["--repository", "api"]);
    factory.note("Two works of a store wait for the owner, and their files are on the executor.");
    let [first, second] = ["w1", "w2"].map(|work| {
        scene_of(&factory, work, 1, &format!("{leaves}{PASSED}\n"));
        factory.exits(10, &filing);
        let directory = factory.path(&format!("state/factory/works/{work}"));
        let listed = listing(&directory);
        assert!(listed.contains("./repositories/api/kept.txt\n"), "{listed}");
        (directory, listed)
    });

    factory.note("A new store takes the place of that one, and counts its works from w1 again.");
    factory.kill("factory-engine");
    fs::remove_dir_all(factory.path(STORE)).unwrap();
    next_second();
    factory.start_again("factory-engine");
    let mut project = vec!["project", "add", "bookshop"];
    project.extend(["--repository", "api=github:owner/api", "--base", "main"]);
    factory.ok(&project);
    factory.ok(&["flow", "add", file]);

    factory.note(
        "The new w1 is ended before its preparation passed, and the files of the other w1 stay.",
    );
    let host_tools = |tool| ["project", "host-tools", "bookshop", tool];
    factory.ok(&host_tools("no-such-tool"));
    let mut begun = filing.clone();
    begun.retain(|argument| *argument != "--wait");
    assert_eq!(identified(&factory.ok(&begun)).1, "filed w1\n");
    show_work_until(
        &factory,
        "w1",
        "status: stopped at Build: the machine has no",
    );
    let ended = factory.exits(0, &["work", "end", "--wait", "w1"]);
    assert!(!ended.contains("cleanup left"), "{ended}");
    assert_eq!(listing(&first.0), first.1);
    assert!(set_aside(&factory, "w1").is_empty());

    factory.note("The new w2 starts in a clone of its own, and the directory of the other one lies beside it as it was.");
    factory.ok(&host_tools("sh"));
    let looks = r#"cd "$(repository api)"
{ git log --format=%s; git status --short --ignored; ls "$folder/steps"; } > "$scenes/found"
"#;
    let asks = r#"echo half > draft.rs
printf '{"verdict":"question","questions":[{"question":"By mail or by SMS?"}]}' > "$result"
"#;
    scene_of(&factory, "w2", 2, &format!("{looks}{asks}"));
    scene_of(&factory, "w2", 3, &format!("{looks}{PASSED}\n"));
    factory.exits(10, &filing);
    let found = || read(&factory.path("scenes/w2/found"));
    assert_eq!(found(), "base\n");
    let aside = set_aside(&factory, "w2");
    let [other] = &aside[..] else {
        panic!("{aside:?}");
    };
    assert_eq!(listing(other), second.1);
    let log = read(&factory.path("factory-executor.log"));
    assert!(log.contains(&*other.to_string_lossy()), "{log}");

    factory.note("A directory that tells no filing, as an older factory left it, is set aside too, and the session after an answer is told of nothing that was left.");
    fs::remove_file(second.0.join("filed")).unwrap();
    next_second();
    factory.exits(10, &["answer", "w2", "By SMS.", "--wait"]);
    assert_eq!(found(), "base\n");
    let message = read(&second.0.join("session/first-message.md"));
    assert!(message.contains("Answer: By SMS.\n"), "{message}");
    assert!(!message.contains("left them"), "{message}");
    let aside = set_aside(&factory, "w2");
    assert_eq!(aside.len(), 2, "{aside:?}");
    let half = read(&aside[1].join("repositories/api/draft.rs"));
    assert_eq!(half, "half\n");
    factory.exits(0, &["work", "end", "--wait", "w2"]);
    assert!(
        !second.0.exists(),
        "the cleanup removes the files of its own"
    );
    assert_eq!(set_aside(&factory, "w2"), aside);
}

#[test]
fn the_cleanup_of_a_work_that_had_ended_in_the_backup_asks_the_hosting_for_nothing() {
    let Some(mut factory) = Factory::start_processes("restored-ended") else {
        return;
    };
    program(&factory, "gh", "exit 1");
    set_up(&factory);
    factory.write(
        "opened.flow",
        "flow opened\nrounds 1\nsession Build class=standard\noperation open-pull-request\n",
    );
    factory.ok(&["flow", "add", "opened.flow"]);
    scene_of(&factory, "w1", 1, COMMITTED);
    let mut filing = vec!["work", "file", "bookshop", "--flow", "opened", "--wait"];
    filing.extend(["--harness", "stand-in", "--repository", "api"]);
    filing.push("Fix the alert.");
    factory.exits(11, &filing);
    let filed = read(&factory.path("state/factory/works/w1/filed"));
    let ended = factory.exits(0, &["work", "end", "--wait", "w1"]);
    let left = "cleanup left: the branch factory/main/w1 of api may still be there: ";
    let refused = format!("{left}the hosting login");
    assert!(ended.contains(&refused), "{ended}");

    factory.note("The backup holds the work as ended and does not hold its cleanup.");
    back_up(&factory);
    factory.git(COPY, &["reset", "--quiet", "--hard", "HEAD~1"]);
    factory.kill("factory-engine");
    factory.kill("factory-executor");
    restore(
        &factory,
        r#"{"at":1798005300,"file":"/backups/factory.tar"}"#,
    );
    program(&factory, "gh", "echo token");
    program(&factory, "curl", "cat >> asked\nexit 1");
    let files = factory.path("state/factory/works/w1/repositories");
    fs::create_dir_all(&files).unwrap();
    factory.write("state/factory/works/w1/filed", &filed);
    factory.start_again("factory-executor");
    factory.start_again("factory-engine");
    let why = "the backup that was restored does not say whether this cleanup ran, and it runs no second time\n";
    let shown = show_work_until(&factory, "w1", &format!("{left}{why}"));
    let open = "cleanup left: a pull request of api from factory/main/w1 may still be open: ";
    assert!(shown.contains(&format!("{open}{why}")), "{shown}");
    assert_eq!(asked_for_works(&factory), [""; 0]);
    assert!(!files.exists(), "the files of the work on this machine go");
}

#[test]
fn an_engine_takes_no_other_store_for_the_restored_one() {
    let mut factory = Factory::without_programs("restored-other");
    factory.spawn("factory-engine", &[], ENGINE_CHANNEL);
    session_limit::set_up(&factory);
    back_up(&factory);
    let filing = session_limit::filing("quick", "stand-in", false);
    factory.ok(&filing);
    factory.kill("factory-engine");
    let refused = |engine: Child| {
        let output = engine.wait_with_output().unwrap();
        let told = String::from_utf8(output.stderr).unwrap();
        let marker = factory.path(MARKER).display().to_string();
        assert_eq!(output.status.code(), Some(1), "{told}");
        assert_eq!(
            told,
            format!(
                "factory-engine: the marker of a restore at {marker} has another store beside it; restore the backup again with `factory restore /backups/1.tar`\n"
            )
        );
        assert!(factory.path(MARKER).exists());
    };

    factory.note("A restore was cut short between its marker and the exchange of the stores.");
    mark(&factory, r#"{"at":1798005300,"file":"/backups/1.tar"}"#);
    let log = factory.path(&format!("{STORE}/events.jsonl"));
    let before = read(&log);
    let mut engine = factory.program("factory-engine");
    refused(engine.stderr(Stdio::piped()).spawn().unwrap());
    assert_eq!(read(&log), before);

    factory.note("An engine waits for the old store, and the restore is cut short once that is out of the way.");
    fs::remove_file(factory.path(MARKER)).unwrap();
    let lock = File::open(factory.path(&format!("{STORE}/.git/factory.lock"))).unwrap();
    lock.lock().unwrap();
    let (started, engine) = waiting_engine(&factory);
    mark(&factory, r#"{"at":1798005300,"file":"/backups/1.tar"}"#);
    fs::rename(factory.path(STORE), factory.path("data/replaced")).unwrap();
    lock.unlock().unwrap();
    signal(engine, "-CONT");
    refused(started);
    assert!(!log.exists(), "the empty store is no restored one");
}

const RESTORED: &str = r#"{"at":1798005300,"file":"/backups/factory.tar"}"#;

#[test]
fn a_restored_child_work_waits_for_the_owner_and_its_parent_only_for_the_child_work() {
    let Some(mut factory) = Factory::start_processes("parent-restored-waiting") else {
        return;
    };
    set_up(&factory);
    children::add_flows(&factory);
    scene_of(&factory, "w1", 1, children::LISTS);
    scene_of(&factory, "w1", 2, PASSED);
    let runs = "touch \"$scenes/runs\"\nread -r -t 60 _\n";
    scene_of(&factory, "w2", 1, runs);
    let commits = format!("{}{PASSED}", children::COMMITS);
    scene_of(&factory, "w2", 2, &commits);
    scene_of(&factory, "w3", 1, &commits);

    factory.note(
        "The backup is made while the parent waits for the session of its first child work, and restored where the machine holds no files of works.",
    );
    // it writes to web too, and commits nothing there
    let mut filing = vec!["work", "file", "bookshop", "--flow", "collecting"];
    filing.extend(["--harness", "stand-in", "Audit it."]);
    factory.ok(&filing);
    wait_for_file(&factory, "w2/runs");
    back_up(&factory);
    factory.kill("factory-engine");
    factory.kill("factory-executor");
    restore(&factory, RESTORED);
    fs::remove_dir_all(factory.path("state/factory/works")).unwrap();
    next_second();
    factory.start_again("factory-executor");
    factory.start_again("factory-engine");

    factory.note("The owner is asked once, for the child work, and its parent waits on.");
    let stopped = "status: stopped at Build: the step was in progress in the restored backup\n";
    let shown = factory.ok(&["work", "show", "w2"]);
    assert!(shown.contains(stopped), "{shown}");
    let shown = factory.ok(&["work", "show", "w1"]);
    assert!(shown.contains(children::WAITS), "{shown}");
    let pending = factory.ok(&["pending"]);
    assert!(pending.contains("factory work retry w2"), "{pending}");
    assert!(!pending.contains("w1"), "{pending}");

    factory.note("The retry of the child work leads all to their ends. The second one starts from the commit of the first, which the parent holds, though its files have nothing of web.");
    factory.exits(0, &["work", "retry", "w2", "--wait"]);
    let ended = show_work_until(&factory, "w1", "status: ended\n");
    assert!(ended.contains("  Report visit 1: passed"), "{ended}");
    assert!(!ended.contains("Audit visit 2"), "{ended}");
    assert_eq!(children::works(&factory), ["w1", "w2", "w3"]);
    let history = read(&factory.path("scenes/w3/1.api"));
    assert_eq!(history, "fix of w2\nbase\n");
}

#[test]
fn a_restored_child_work_goes_on_from_its_commit_which_its_parent_has_since_collected() {
    let Some(mut factory) = Factory::start_processes("child-restored-collected") else {
        return;
    };
    set_up(&factory);
    for (name, steps) in [
        (
            "patch",
            "session Build class=standard\nsession Check class=fast\n",
        ),
        (
            "patching",
            "session Audit class=strong collected=patch\nsession Report class=fast\n",
        ),
    ] {
        factory.write(name, &format!("flow {name}\nrounds 1\n{steps}"));
        factory.ok(&["flow", "add", name]);
    }
    let lists = r#"printf '%s' '{"verdict":"child-works","children":[{"request":"Fix the alert."}]}' > "$result""#;
    scene_of(&factory, "w1", 1, lists);
    let runs = "touch \"$scenes/$session.runs\"\nread -r -t 60 _\n";
    scene_of(&factory, "w1", 2, runs);
    scene_of(&factory, "w1", 3, PASSED);
    let commits = format!("{}{PASSED}", children::COMMITS);
    scene_of(&factory, "w2", 1, &commits);
    let waits = "touch \"$scenes/2.runs\"\nwhile [ ! -e \"$scenes/2.go\" ]; do sleep 0.05; done\n";
    scene_of(&factory, "w2", 2, &format!("{waits}{PASSED}"));
    let looks = "git -C \"$(repository api)\" log --format=%s > \"$scenes/3.api\"\n";
    scene_of(&factory, "w2", 3, &format!("{looks}{PASSED}"));

    factory.note("The backup holds a child work at its second step, with the commit of the first.");
    children::file_work(&factory, "patching");
    wait_for_file(&factory, "w2/2.runs");
    let commit = children::recorded(&factory.ok(&["work", "show", "w2"])).to_string();
    back_up(&factory);

    factory.note("After it the child work ends, its parent takes the commit, and its files go.");
    factory.write("scenes/w2/2.go", "");
    wait_for_file(&factory, "w1/2.runs");
    assert_eq!(children::handed_over(&factory, "w1"), commit);
    wait_until_gone(&factory, "w2");
    factory.kill("factory-engine");
    factory.kill("factory-executor");
    restore(&factory, RESTORED);
    next_second();
    factory.start_again("factory-executor");
    factory.start_again("factory-engine");

    factory.note("Its retry goes on from the commit, which only the files of its parent hold.");
    factory.exits(0, &["work", "retry", "w2", "--wait"]);
    let history = read(&factory.path("scenes/w2/3.api"));
    assert_eq!(history, "fix of w2\nbase\n");
    let ended = show_work_until(&factory, "w1", "status: ended\n");
    assert_eq!(children::recorded(&ended), commit);
}

// waits until the executor has removed the files of the work
fn wait_until_gone(factory: &Factory, work: &str) {
    let files = factory.path(&children::files_of(work));
    let gone = (0..500).any(|_| {
        thread::sleep(Duration::from_millis(20));
        !files.exists()
    });
    assert!(gone, "the files of {work} stay");
}

#[test]
fn a_parent_restored_between_two_child_works_files_nothing_before_its_retry_which_makes_no_new_list()
 {
    let Some(mut factory) = Factory::start_processes("parent-restored-between") else {
        return;
    };
    set_up(&factory);
    children::add_flows(&factory);
    scene_of(&factory, "w1", 1, children::LISTS);
    let looks = "git -C \"$(repository api)\" log --format=%s > \"$scenes/2.api\"\n";
    scene_of(&factory, "w1", 2, &format!("{looks}{PASSED}"));
    for work in ["w2", "w4"] {
        let commits = format!("{}{PASSED}", children::COMMITS);
        scene_of(&factory, work, 1, &commits);
    }
    let runs = "touch \"$scenes/runs\"\nread -r -t 60 _\n";
    scene_of(&factory, "w3", 1, runs);

    factory.note(
        "The backup holds the end of the first child work and not that its parent took the commit.",
    );
    children::refuse(&factory, "collect w2");
    children::file_work(&factory, "collecting");
    show_work_until(&factory, "w1", "status: waiting for an executor at Audit: ");
    let shown = factory.ok(&["work", "show", "w2"]);
    let commit = children::recorded(&shown).to_string();
    back_up(&factory);

    factory.note("After it the parent takes the commit, the files of the child work go, and the second one starts.");
    children::refuse(&factory, "nothing");
    wait_for_file(&factory, "w3/runs");
    assert_eq!(children::handed_over(&factory, "w1"), commit);
    wait_until_gone(&factory, "w2");
    factory.kill("factory-engine");
    factory.kill("factory-executor");
    restore(&factory, RESTORED);
    next_second();
    factory.start_again("factory-executor");
    factory.start_again("factory-engine");

    factory.note("The parent stops where it waited, and nothing goes on by itself.");
    let waited = "stopped at Audit: the work waited for its child works in the restored backup\n";
    let stopped = format!("status: {waited}takes: retry, end\n");
    // time enough for a child work, had one been owed
    thread::sleep(Duration::from_millis(300));
    let shown = factory.ok(&["work", "show", "w1"]);
    assert!(shown.contains(&stopped), "{shown}");
    assert_ne!(children::recorded(&shown), commit);
    assert_eq!(children::works(&factory), ["w1", "w2"]);
    let pending = factory.ok(&["pending"]);
    let told = format!("bookshop w1: {waited}");
    assert!(pending.contains(&told), "{pending}");
    for command in ["retry", "end"] {
        let command = format!("factory work {command} w1");
        assert!(pending.contains(&command), "{pending}");
    }

    factory.note("Its retry takes the commit from what the executor holds of the parent and files the second entry, under a number that the machine does not know.");
    factory.ok(&["work", "retry", "w1"]);
    let ended = show_work_until(&factory, "w1", "status: ended\n");
    assert_eq!(children::works(&factory), ["w1", "w2", "w4"]);
    let last = factory.ok(&["work", "show", "w4"]);
    assert_eq!(children::recorded(&ended), children::recorded(&last));
    let history = read(&factory.path("scenes/w1/2.api"));
    assert_eq!(history, "fix of w4\nfix of w2\nbase\n");
    let list = factory.ok(&["work", "read", "w1", "factory/children.md"]);
    assert_eq!(
        list,
        "w2 finished: Fix the alert.\nw4 finished: Fix the mail.\n"
    );
    assert!(ended.contains(&format!("  {waited}")), "{ended}");
    assert!(ended.contains("  Report visit 1: passed"), "{ended}");
    assert!(ended.contains("; session fast, first, "), "{ended}");
    assert!(!ended.contains("Audit visit 2"), "{ended}");
}
