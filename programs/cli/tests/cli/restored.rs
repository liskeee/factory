use std::fs::{self, File};
use std::thread;
use std::time::Duration;

use crate::executor::{
    COMMITTED, ONE_PULL_REQUEST, PASSED, program, scene_of, set_up, show_work_until, wait_for_file,
};
use crate::session_limit;
use crate::store::{ENGINE_CHANNEL, STORE, at_next, signal};
use crate::support::{Factory, read};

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

// puts the backup in the place of the store, with the marker that a restore leaves
fn restore(factory: &Factory, marker: &str) {
    fs::remove_dir_all(factory.path(STORE)).unwrap();
    fs::rename(factory.path(COPY), factory.path(STORE)).unwrap();
    factory.write(MARKER, marker);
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
    for work in ["w3", "w4", "w5"] {
        scene_of(&factory, work, 1, PASSED);
        scene_of(&factory, work, 2, PASSED);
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
    let marker = r#"{"at":1798365300,"file":"/backups/factory.tar"}"#;
    restore(&factory, marker);
    // a request that was on its way as the engine was killed is written down by now
    thread::sleep(Duration::from_millis(500));
    let asked = read(&factory.path("asked"));
    factory.start_again("factory-executor");
    factory.start_again("factory-engine");
    assert!(!factory.path(MARKER).exists());

    factory
        .note("w3 goes on by itself. w1 and w2 are stopped, and each says why and what it takes.");
    show_work_until(&factory, "w3", consent);
    let reason = "the step was in progress in the restored backup";
    let takes = "takes: retry, end\n";
    let shown = factory.ok(&["work", "show", "w1"]);
    let stopped = format!("status: stopped at wait-for-checks: {reason}\n{takes}");
    assert!(shown.contains(&stopped), "{shown}");
    let shown = factory.ok(&["work", "show", "w2"]);
    let stopped = format!("status: stopped at Build: {reason}\n{takes}");
    assert!(shown.contains(&stopped), "{shown}");
    let lost = "  Build visit 1: a session did not finish: the backup was made during the session; session standard, first, 0 s, tokens unknown\n";
    assert!(shown.contains(lost), "{shown}");
    let json = factory.ok(&["--json", "work", "show", "w2"]);
    let status = format!(
        r#""status":{{"state":"stopped","step":"Build","stop":"restored","reason":"{reason}","commands":["retry","end"]}}"#
    );
    assert!(json.contains(&status), "{json}");
    let pending = factory.ok(&["pending"]);
    for (work, step) in [("w1", "wait-for-checks"), ("w2", "Build")] {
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

    factory.note("The next start of the engine stops nothing again. The hosting was asked for nothing since the restore.");
    let log = |factory: &Factory| read(&factory.path(&format!("{STORE}/events.jsonl")));
    let before = log(&factory);
    factory.kill("factory-engine");
    factory.start_again("factory-engine");
    assert_eq!(log(&factory), before);
    let [restored] = &restores(&factory)[..] else {
        panic!("not one restore in the log");
    };
    let event =
        r#"[{"event":"restored","at":1798365300,"file":"/backups/factory.tar","last_work":4},"#;
    assert!(restored.contains(event), "{restored}");
    assert_eq!(read(&factory.path("asked")), asked);

    factory.note("The owner runs both steps again. The next work is w5: the executor holds the files of a w4 that the backup does not know.");
    let run = factory.exits(10, &["work", "retry", "w2", "--wait"]);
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
    assert_eq!(factory.ok(&filing), "filed w1\n");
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
    restore(&factory, r#"{"at":1798365300,"file":"/backups/1.tar"}"#);
    factory.start_again("factory-engine");
    assert_eq!(factory.ok(&filing), "filed w10\n");
    // a step that waited for the owner in the backup keeps its own stop
    let shown = factory.ok(&["work", "show", "w2"]);
    assert!(shown.contains(stopped), "{shown}");

    factory.note("The files are gone, and the count goes on after a second start too.");
    fs::remove_dir_all(factory.path(works)).unwrap();
    factory.kill("factory-engine");
    factory.start_again("factory-engine");
    assert_eq!(factory.ok(&filing), "filed w11\n");

    factory.note("The marker of a later restore names the highest number of the store it replaced. The executor holds the files of a lower one.");
    fs::create_dir_all(factory.path(&format!("{works}/w12"))).unwrap();
    back_up(&factory);
    factory.kill("factory-engine");
    restore(
        &factory,
        r#"{"at":1798365400,"file":"/backups/2.tar","last_work":20}"#,
    );
    factory.start_again("factory-engine");
    assert_eq!(factory.ok(&filing), "filed w21\n");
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
    restore(&factory, r#"{"at":1798365300,"file":"/backups/1.tar"}"#);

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
    assert_eq!(factory.ok(&filing), "filed w2\n");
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
    let mut started = factory.program("factory-engine").spawn().unwrap();
    // the engine has read the marker once as it opens the lock; it is the child of `timeout`
    let children = format!("/proc/{0}/task/{0}/children", started.id());
    let waits = (0..500).any(|_| {
        thread::sleep(Duration::from_millis(10));
        let engine = fs::read_to_string(&children).unwrap();
        fs::read_dir(format!("/proc/{}/fd", engine.trim())).is_ok_and(|open| {
            open.flatten().any(|file| {
                fs::read_link(file.path()).is_ok_and(|file| file.ends_with("factory.lock"))
            })
        })
    });
    assert!(waits, "the engine never came to the lock of the store");
    restore(&factory, r#"{"at":1798365300,"file":"/backups/1.tar"}"#);
    lock.unlock().unwrap();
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
    let marker = r#"{"at":1798365300,"file":"/backups/1.tar"}"#;
    restore(&factory, marker);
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
    factory.write(MARKER, marker);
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
    factory.write(MARKER, r#"{"at":1798365300,"file":"/backups/1.tar"}"#);
    let again = "; restore the backup again with `factory restore /backups/1.tar`\n";
    let told = refused("has no store beside it; ");
    assert!(told.ends_with(again), "{told}");
    assert!(!factory.path(STORE).exists());
    fs::create_dir(factory.path(STORE)).unwrap();
    refused("has no store beside it; ");
    // fails where something was made in it
    fs::remove_dir(factory.path(STORE)).unwrap();

    factory.note("The marker does not read.");
    for text in ["", "yesterday\n", r#"{"at":1798365300}"#] {
        factory.write(MARKER, text);
        let told = refused("cannot be read: ");
        let again = "; restore the backup again with `factory restore <file>`\n";
        assert!(told.ends_with(again), "{told}");
        assert!(!factory.path(STORE).exists());
    }
    fs::remove_file(factory.path(MARKER)).unwrap();
    factory.spawn("factory-engine", &[], ENGINE_CHANNEL);
}
