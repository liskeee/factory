use std::fs;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use contracts::{CLIENT, Request};
use serde_json::{Value, json};

use crate::executor::{origin, scene_of, show_work_until, wait_for_file};
use crate::instances::ended;
use crate::session_limit::{filing, set_up};
use crate::support::{Factory, read};

const ENGINE: &str = "factory-engine";
const PASSED: &str = r#"printf '{"verdict":"passed"}' > "$result""#;
const STOPS: &str = "the engine stops when 1 session has ended\n";
const ABSENT: &str = "the engine is not running\n";
const AT_APPROVE: &str = "status: waiting for the owner's consent at Approve\n";

// a factory with the project and the flows of `set_up` and a repository that a session can work in
fn started(name: &str) -> Option<Factory> {
    let factory = Factory::start_processes(name)?;
    origin(&factory, "api", "alert.rs");
    set_up(&factory);
    Some(factory)
}

// files the work, whose session then runs until `let_go`
fn file_held(factory: &Factory, work: &str) {
    let held = "touch \"$scenes/runs\"\nwhile [ ! -e \"$scenes/go\" ]; do sleep 0.05; done\n";
    scene_of(factory, work, 1, &format!("{held}{PASSED}"));
    let filed = factory.ok(&filing("quick", "stand-in", false));
    assert_eq!(filed, format!("filed {work}\n"));
    wait_for_file(factory, &format!("{work}/runs"));
}

fn let_go(factory: &Factory, work: &str) {
    factory.write(&format!("scenes/{work}/go"), "");
}

// how many sessions of the work the harness has run
fn sessions(factory: &Factory, work: &str) -> u32 {
    fs::read_to_string(factory.path(&format!("scenes/{work}/sessions")))
        .map_or(0, |count| count.trim().parse().unwrap())
}

// the work walked its Build in one session, however often the engine stopped meanwhile
fn assert_built_at_once(factory: &Factory, work: &str) {
    let show = show_work_until(factory, work, AT_APPROVE);
    assert!(
        show.contains("  Build visit 1: passed") && !show.contains("did not finish"),
        "{show}"
    );
    assert_eq!(sessions(factory, work), 1, "{show}");
}

fn done() -> Value {
    json!({"ok": {"reply": "done"}})
}

fn parsed(printed: &str) -> Value {
    serde_json::from_str(printed).unwrap()
}

#[test]
fn an_engine_that_stops_waits_for_its_session_starts_no_step_and_takes_every_command_meanwhile() {
    let Some(mut factory) = started("stop-engine") else {
        return;
    };
    scene_of(
        &factory,
        "w1",
        1,
        r#"printf '{"verdict":"question","questions":[{"question":"Email or push?"}]}' > "$result""#,
    );
    scene_of(&factory, "w1", 2, PASSED);
    scene_of(&factory, "w3", 1, PASSED);
    factory.exits(10, &filing("quick", "stand-in", true));
    file_held(&factory, "w2");

    factory.note("The owner stops the engine while the session of w2 runs, and it starts nothing that he makes ready then.");
    assert_eq!(factory.ok(&["engine", "stop"]), STOPS);
    let filed = factory.ok(&filing("quick", "stand-in", false));
    assert_eq!(filed, "filed w3\n");
    assert_eq!(factory.ok(&["answer", "w1", "push"]), "answered w1\n");
    let show = factory.ok(&["work", "show", "w2"]);
    assert!(show.contains("status: running Build\n"), "{show}");

    factory.note("However often he asks, the engine holds no file open for it.");
    let before = factory.open_files(ENGINE);
    for _ in 0..10 {
        assert_eq!(factory.ok(&["engine", "stop"]), STOPS);
    }
    // the engine learns of the end of a command a moment after it
    let closed = (0..500).any(|_| {
        thread::sleep(Duration::from_millis(20));
        factory.open_files(ENGINE) <= before
    });
    assert!(
        closed,
        "{before} files, then {}",
        factory.open_files(ENGINE)
    );

    factory.note("The session ends, and the engine with it.");
    let_go(&factory, "w2");
    assert_eq!(factory.ended(ENGINE), Some(0));
    assert_eq!(factory.ok(&["engine", "stop"]), ABSENT);
    assert_eq!((sessions(&factory, "w1"), sessions(&factory, "w3")), (1, 0));

    factory.note("The next engine goes on from there.");
    factory.start_again(ENGINE);
    assert_built_at_once(&factory, "w2");
    assert_built_at_once(&factory, "w3");
    let show = show_work_until(&factory, "w1", AT_APPROVE);
    assert!(!show.contains("did not finish"), "{show}");
    assert_eq!(sessions(&factory, "w1"), 2);
}

#[test]
fn the_end_signal_stops_the_engine_in_its_ordinary_way_and_reaches_every_program_it_starts() {
    let Some(mut factory) = started("stop-engine-signal") else {
        return;
    };
    // a shell writes the hook: had this process written it, a program that another scenario starts meanwhile would hold
    // it open, and Git could not run it
    let hook = "mkdir -p .git/hooks && cat > .git/hooks/pre-commit << 'end' && chmod +x .git/hooks/pre-commit
#!/bin/sh
grep '^Sig[BI]' /proc/self/status > .git/signals
end";
    let store = factory.path("data/factory/workspace");
    let mut shell = Command::new("sh");
    let written = shell.args(["-c", hook]).current_dir(&store).status();
    assert!(written.unwrap().success());
    file_held(&factory, "w1");

    factory.note("The service manager ends the engine twice while a session runs.");
    for _ in 0..2 {
        factory.terminate(ENGINE);
        let show = factory.ok(&["work", "show", "w1"]);
        assert!(show.contains("status: running Build\n"), "{show}");
    }
    let_go(&factory, "w1");
    assert_eq!(factory.ended(ENGINE), Some(0));

    factory.note("A Git of the engine neither blocks nor ignores the signal.");
    let signals = read(&store.join(".git/signals"));
    let masks: Vec<u64> = signals
        .lines()
        .map(|line| u64::from_str_radix(line.split_whitespace().last().unwrap(), 16).unwrap())
        .collect();
    assert_eq!(masks.len(), 2, "{signals}");
    let of_term = 1 << (libc::SIGTERM - 1);
    assert!(masks.iter().all(|mask| mask & of_term == 0), "{signals}");

    factory.note("The next engine goes on, and with no session it ends at once.");
    factory.start_again(ENGINE);
    assert_built_at_once(&factory, "w1");
    factory.terminate(ENGINE);
    assert_eq!(factory.ended(ENGINE), Some(0));
    factory.start_again(ENGINE);
    let stopped = factory.ok(&["engine", "stop", "--wait"]);
    let none = "the engine stops when 0 sessions have ended\nstopped the engine\n";
    assert_eq!(stopped, none);
    assert_eq!(factory.ended(ENGINE), Some(0));
}

#[test]
fn an_engine_that_gets_the_end_signal_as_it_starts_begins_nothing() {
    let Some(mut factory) = started("stop-engine-early") else {
        return;
    };
    scene_of(&factory, "w2", 1, PASSED);
    file_held(&factory, "w1");
    factory.note("The engine stops with w2 ready for its session and with the cleanup of w3 owed.");
    factory.ok(&["engine", "stop"]);
    factory.ok(&filing("quick", "stand-in", false));
    factory.ok(&filing("quick", "stand-in", false));
    factory.ok(&["work", "end", "w3"]);
    let_go(&factory, "w1");
    assert_eq!(factory.ended(ENGINE), Some(0));
    let log = factory.path("data/factory/workspace/events.jsonl");
    let before = read(&log);

    factory.note("The service manager ends the next one while it still waits for the store.");
    // a shell holds the lock of the store until the engine handles the signal and has got it
    let start = r#"exec 9< data/factory/workspace/.git/factory.lock && flock 9
(until grep -q '^SigCgt:.*[4-7c-f]...$' /proc/$$/status; do sleep 0.01; done; kill -TERM $$) &
exec "$@" 9<&-"#;
    let engine = factory.program(ENGINE);
    let mut held = Command::new("timeout");
    factory.apart(&mut held);
    held.args(["10", "sh", "-c", start, "sh"]);
    held.args(engine.get_args().skip(1));
    let (status, told, _) = ended(&factory, &mut held);
    assert_eq!((status, told.as_str()), (Some(0), ""));
    assert_eq!(read(&log), before, "the engine began a task");

    factory.note("The next engine goes on.");
    factory.start_again(ENGINE);
    assert_built_at_once(&factory, "w2");
}

#[test]
fn a_command_that_waits_for_the_stop_returns_with_the_end_of_the_engine_and_ctrl_c_ends_the_waiting_alone()
 {
    let Some(mut factory) = started("stop-engine-wait") else {
        return;
    };
    file_held(&factory, "w1");

    factory.note("The owner stops the engine and waits, in three terminals. Ctrl-C ends the waiting in two of them.");
    let stop = ["engine", "stop", "--wait"];
    let in_json = ["engine", "stop", "--wait", "--json"];
    let mut waits = factory.begin(&stop);
    let waits_in_json = factory.begin(&in_json);
    let mut given_up = factory.begin(&stop);
    let given_up_in_json = factory.begin(&in_json);
    assert_eq!(waits.accepted(), STOPS);
    assert_eq!(given_up.accepted(), STOPS);
    given_up.interrupt();
    let run = given_up.finish(&factory);
    let told = "stopped waiting; the command was accepted and the engine stops once its sessions have ended";
    assert_eq!(
        run.stderr,
        format!("factory: refused (wait-interrupted): {told}\n")
    );
    assert_eq!((run.status, run.stdout.as_str()), (130, STOPS));
    given_up_in_json.takes_ctrl_c();
    given_up_in_json.interrupt();
    let run = given_up_in_json.finish(&factory);
    assert_eq!((run.status, run.stderr.as_str()), (130, ""));
    let failure = json!({"code": "wait-interrupted", "description": told, "retry_safe": false,
        "problems": []});
    assert_eq!(parsed(&run.stdout), json!({"refused": failure}));
    assert_eq!(
        parsed(&factory.ok(&["engine", "stop", "--json"])),
        done(),
        "a stop that does not wait"
    );

    factory.note("The engine ends, and the next one has the store at once.");
    let_go(&factory, "w1");
    let run = waits.finish(&factory);
    assert_eq!(run.stdout, format!("{STOPS}stopped the engine\n"));
    assert_eq!((run.status, run.stderr.as_str()), (0, ""));
    let run = waits_in_json.finish(&factory);
    assert_eq!((run.status, parsed(&run.stdout)), (0, done()));
    factory.start_again(ENGINE);
    assert_built_at_once(&factory, "w1");
}

#[test]
fn a_stop_with_no_engine_says_so_and_starts_none() {
    let mut factory = Factory::without_programs("stop-no-engine");
    let says_so = |factory: &Factory| {
        for wait in [&[][..], &["--wait"]] {
            let stop = [&["engine", "stop"], wait].concat();
            assert_eq!(factory.ok(&stop), ABSENT);
            let told = factory.ok(&[&stop[..], &["--json"]].concat());
            assert_eq!(parsed(&told), done());
        }
    };
    says_so(&factory);
    assert!(!factory.path("run").exists());

    factory.note("An engine that was killed leaves its socket.");
    factory.spawn(ENGINE, &[], "run/factory/engine.sock");
    factory.kill(ENGINE);
    says_so(&factory);
}

#[test]
fn a_stop_whose_engine_goes_away_before_its_reply_says_so_and_one_that_stays_has_failed() {
    let factory = Factory::without_programs("stop-engine-goes");
    let channel = factory.path("run/factory/engine.sock");
    for goes in [true, false] {
        // an engine that closes the connection of the request with no reply
        let listener = contracts::bind_private(&channel).unwrap();
        let served = channel.clone();
        let engine = thread::spawn(move || {
            let own = CLIENT.hello("factory-engine", env!("CARGO_PKG_VERSION"));
            let (stream, _) = listener.accept().unwrap();
            let opened = contracts::greet(stream, "factory", &CLIENT, &own).unwrap();
            let (mut reader, writer) = opened.unwrap();
            let request = contracts::read_message::<Request>(&mut reader).unwrap();
            assert!(matches!(request, Request::StopEngine), "{request:?}");
            if goes {
                // a program that another scenario starts in this moment may hold the closed listener a little longer
                fs::remove_file(served).unwrap();
            }
            drop((reader, writer));
            listener
        });
        let run = factory.run(&["engine", "stop"]);
        engine.join().unwrap();
        if goes {
            assert_eq!((run.status, run.stdout.as_str()), (0, ABSENT));
            assert_eq!(run.stderr, "");
        } else {
            assert_eq!((run.status, run.stdout.as_str()), (1, ""));
            let lost = "factory: refused (connection-lost): ";
            assert!(run.stderr.starts_with(lost), "{}", run.stderr);
        }
    }
}

#[test]
fn a_program_that_may_open_no_more_files_says_so_in_a_few_lines_and_serves_again_after_it() {
    let Some(mut factory) = Factory::start_processes("stop-files") else {
        return;
    };
    let clients = 60;
    for (peer, socket) in [("engine", "engine"), ("executor", "executor-control")] {
        let program = &format!("factory-{peer}");
        let channel = factory.path(&format!("run/factory/{socket}.sock"));
        let log = factory.path(&format!("{program}.log"));
        let lines = || read(&log).lines().count();
        // a connection takes two files, so one of the two limits leaves none to take another one with
        for files in ["--nofile=40", "--nofile=41"] {
            factory.kill(program);
            factory.start_again_behind(program, &["prlimit", files]);
            let before = lines();

            factory.note(&format!(
                "{clients} clients of {program} connect and say nothing."
            ));
            let connect = |_| UnixStream::connect(&channel).unwrap();
            let idle: Vec<_> = (0..clients).map(connect).collect();
            // a second comes in which it writes nothing and, as its tries have a pause, does next to nothing
            let mut told = 0;
            let quiet = (0..15).any(|_| {
                let worked = factory.processor_time(program);
                thread::sleep(Duration::from_secs(1));
                let worked = factory.processor_time(program) - worked;
                let before_it = told;
                told = lines() - before;
                told == before_it && worked < 10
            });
            assert!(quiet, "{program} goes on under {files}: {told} lines");
            // each connection may end with a line, and so may the next try to take one
            assert!(
                (1..=2 * clients).contains(&told),
                "{program} wrote {told} lines under {files}"
            );

            factory.note("They go, and it greets the next one.");
            drop(idle);
            assert_greets(peer, &channel);
        }
    }
}

// the program at the client contract greets a client within 10 s
fn assert_greets(peer: &str, channel: &Path) {
    let own = CLIENT.hello("factory", env!("CARGO_PKG_VERSION"));
    let asked = Instant::now();
    while let Err(refused) = contracts::connect(channel, peer, &CLIENT, &own) {
        assert!(asked.elapsed() < Duration::from_secs(10), "{refused:?}");
        thread::sleep(Duration::from_millis(20));
    }
}
