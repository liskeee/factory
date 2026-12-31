use std::fs::{self, Permissions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use contracts::{CLIENT, Request};
use serde_json::{Value, json};

use crate::executor::{
    LISTENS, hold_session, origin, program, scene_of, show_work_until, wait_for_file,
};
use crate::install::{OTHER, calls, real_build};
use crate::instances::ended;
use crate::on_demand::{assert_refused, called_until, start_of, stop_of};
use crate::session_limit::{filing, set_up};
use crate::support::{Factory, identified, read};

pub const ENGINE: &str = "factory-engine";
pub const EXECUTOR: &str = "factory-executor";
const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PASSED: &str = r#"printf '{"verdict":"passed"}' > "$result""#;
pub const STOPS: &str = "the engine stops when 1 session has ended\n";
const ABSENT: &str = "the engine is not running\n";
pub const AT_APPROVE: &str = "status: waiting for the owner's consent at Approve\n";
pub const INTERRUPT: [&str; 2] = ["engine", "interrupt"];
pub const NO_SESSION: &str = "no session runs\n";
const W1_ENDED: &str = "ended the session of w1 at Build\n";
const INTERRUPTED: &str = "  Build visit 1: a session did not finish: the owner interrupted the session; session standard, ";
pub const DRAINS: &str = "the executor drains: 1 session runs\n";
pub const NO_EXECUTOR: &str = "the executor is not running\n";
pub const RESUMED: &str = "resumed the executor\n";
// what a resume says where no executor runs and none is installed that it could start
const RESUMED_ALONE: &str = "factory: refused (not-installed): the stop of the owner has ended, but the executor is not installed: `factory install --from <directory>` installs the factory from a local build\n";
pub const OWNER_STOPPED: &str = "status: waiting for an executor at Build: the owner stopped the executor of this machine: let it take work again with `factory executor resume`\n";

// a factory with the project and the flows of `set_up` and a repository that a session can work in
pub fn started(name: &str) -> Option<Factory> {
    let factory = Factory::start_processes(name)?;
    origin(&factory, "api", "alert.rs");
    set_up(&factory);
    Some(factory)
}

// a session that runs until `let_go`, or until its input closes
pub fn held() -> String {
    format!(
        "touch \"$scenes/runs\" \"$scenes/$session.runs\"\nwhile [ ! -e \"$scenes/go\" ]; do {LISTENS}; done\n{PASSED}"
    )
}

// files the work, whose session then runs until `let_go`
pub fn file_held(factory: &Factory, work: &str) {
    file_held_in(factory, "quick", work);
}

fn file_held_in(factory: &Factory, flow: &str, work: &str) {
    scene_of(factory, work, 1, &held());
    let filed = factory.ok(&filing(flow, "stand-in", false));
    assert_eq!(identified(&filed).1, format!("filed {work}\n"));
    wait_for_file(factory, &format!("{work}/runs"));
}

pub fn let_go(factory: &Factory, work: &str) {
    factory.write(&format!("scenes/{work}/go"), "");
}

// how many sessions of the work the harness has run
fn sessions(factory: &Factory, work: &str) -> u32 {
    fs::read_to_string(factory.path(&format!("scenes/{work}/sessions")))
        .map_or(0, |count| count.trim().parse().unwrap())
}

// the work walked its Build in one session, however often the engine stopped meanwhile
pub fn assert_built_at_once(factory: &Factory, work: &str) {
    let show = show_work_until(factory, work, AT_APPROVE);
    assert!(
        show.contains("  Build visit 1: passed") && !show.contains("did not finish"),
        "{show}"
    );
    assert_eq!(sessions(factory, work), 1, "{show}");
}

// However often the owner stops the program, it keeps no connection of a command that has ended.
fn assert_holds_no_file_for_a_stop(factory: &mut Factory, name: &str, stop: &[&str], answer: &str) {
    let before = factory.open_files(name);
    for _ in 0..10 {
        assert_eq!(factory.ok(stop), answer);
    }
    // it learns of the end of a command a moment after it
    let closed = (0..500).any(|_| {
        thread::sleep(Duration::from_millis(20));
        factory.open_files(name) <= before
    });
    let after = factory.open_files(name);
    assert!(closed, "{before} files, then {after}");
}

// A hook of the Git of the store. A shell writes it: had this process written it, a program that another scenario starts
// meanwhile would hold it open, and Git could not run it.
pub fn hook_of_the_store(factory: &Factory, name: &str, script: &str) {
    let file = format!(".git/hooks/{name}");
    let written = format!(
        "mkdir -p .git/hooks && cat > {file} << 'end' && chmod +x {file}\n#!/bin/sh\n{script}\nend"
    );
    let mut shell = Command::new("sh");
    let store = factory.path("data/factory/workspace");
    let written = shell.args(["-c", &written]).current_dir(store).status();
    assert!(written.unwrap().success());
}

// a program that wrote down these two lines of its status, SigBlk and SigIgn, ends at the end signal
fn assert_takes_the_end_signal(signals: &str) {
    let masks: Vec<u64> = signals
        .lines()
        .map(|line| u64::from_str_radix(line.split_whitespace().last().unwrap(), 16).unwrap())
        .collect();
    assert_eq!(masks.len(), 2, "{signals}");
    let of_term = 1 << (libc::SIGTERM - 1);
    assert!(masks.iter().all(|mask| mask & of_term == 0), "{signals}");
}

// what `factory executor status` prints, with `<n>` for each duration
pub fn executor_status(factory: &Factory) -> String {
    let status = factory.ok(&["executor", "status"]);
    let lines = status.lines().map(|line| {
        let Some(session) = line.strip_prefix("session ") else {
            return format!("{line}\n");
        };
        let (session, lasted) = session.split_once(", ").unwrap();
        let seconds: u64 = lasted.strip_suffix(" s").unwrap().parse().unwrap();
        assert!(seconds < 60, "{status}");
        format!("session {session}, <n> s\n")
    });
    lines.collect()
}

// the line `executor` of one that runs, with its version after its state
pub fn running(state: &str) -> String {
    let (state, rest) = state.split_at(state.find(',').unwrap_or(state.len()));
    format!("executor: {state}, version {VERSION}{rest}\n")
}

pub fn intent(factory: &Factory) -> bool {
    factory.path("state/factory/stopped").exists()
}

fn done() -> Value {
    json!({"ok": {"reply": "done"}})
}

// what an interrupt that confirmed the end of the sessions of these works at their Build says in JSON
fn interrupted(works: &[&str]) -> Value {
    let sessions = works
        .iter()
        .map(|work| json!({"work": work, "step": "Build", "ended": true}));
    json!({"ok": {"reply": "interrupted", "sessions": sessions.collect::<Vec<_>>()}})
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
    assert_eq!(identified(&filed).1, "filed w3\n");
    let answered = factory.ok(&["answer", "w1", "push"]);
    assert_eq!(identified(&answered).1, "answered w1\n");
    let show = factory.ok(&["work", "show", "w2"]);
    assert!(show.contains("status: running Build\n"), "{show}");

    factory.note("However often he asks, the engine holds no file open for it.");
    assert_holds_no_file_for_a_stop(&mut factory, ENGINE, &["engine", "stop"], STOPS);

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
    hook_of_the_store(
        &factory,
        "pre-commit",
        "grep '^Sig[BI]' /proc/self/status > .git/signals",
    );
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
    let signals = factory.path("data/factory/workspace/.git/signals");
    assert_takes_the_end_signal(&read(&signals));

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
        "problems": [], "identity": null, "state": null});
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
        assert_eq!(factory.ok(&INTERRUPT), ABSENT);
        let told = factory.ok(&["engine", "interrupt", "--json"]);
        assert_eq!(parsed(&told), interrupted(&[]));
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
    // an engine that goes away as it interrupts its sessions has confirmed no end
    for (command, goes) in [("stop", true), ("stop", false), ("interrupt", true)] {
        // an engine that closes the connection of the request with no reply
        let listener = contracts::bind_private(&channel).unwrap();
        let served = channel.clone();
        let engine = thread::spawn(move || {
            let own = CLIENT.hello("factory-engine", env!("CARGO_PKG_VERSION"));
            let (stream, _) = listener.accept().unwrap();
            let opened = contracts::greet(stream, "factory", &CLIENT, &own).unwrap();
            let (mut reader, writer) = opened.unwrap();
            let request = contracts::receive_request(&mut reader).unwrap().request;
            let asked = match command {
                "stop" => matches!(request, Request::StopEngine),
                _ => matches!(request, Request::InterruptSessions),
            };
            assert!(asked, "{request:?}");
            if goes {
                // a program that another scenario starts in this moment may hold the closed listener a little longer
                fs::remove_file(served).unwrap();
            }
            drop((reader, writer));
            listener
        });
        let run = factory.run(&["engine", command]);
        engine.join().unwrap();
        if goes && command == "stop" {
            assert_eq!((run.status, run.stdout.as_str()), (0, ABSENT));
            assert_eq!(run.stderr, "");
        } else {
            assert_eq!((run.status, run.stdout.as_str()), (1, ""));
            let lost = "factory: refused (connection-lost): ";
            assert!(run.stderr.starts_with(lost), "{}", run.stderr);
        }
        if !goes {
            // for the next round, since the closed listener may be held a little longer here too
            fs::remove_file(&channel).unwrap();
        }
    }
}

#[test]
fn an_executor_that_the_owner_stops_ends_its_session_and_takes_no_new_work_until_he_resumes_it() {
    let Some(mut factory) = started("stop-executor") else {
        return;
    };
    factory.note("The Build of w1 is killed and leaves a file, and the session of w2 runs.");
    scene_of(
        &factory,
        "w1",
        1,
        "echo half > \"$folder/steps/half.md\"\nkill -KILL $$\n",
    );
    factory.exits(11, &filing("quick", "stand-in", true));
    file_held(&factory, "w2");
    scene_of(&factory, "w3", 1, PASSED);
    scene_of(&factory, "w4", 1, PASSED);

    factory.note("The owner stops the executor, which ends the session it runs and starts none.");
    let mut waits = factory.begin(&["executor", "stop", "--wait"]);
    assert_eq!(waits.accepted(), DRAINS);
    assert_holds_no_file_for_a_stop(&mut factory, EXECUTOR, &["executor", "stop"], DRAINS);
    let show = factory.exits(12, &filing("quick", "stand-in", true));
    assert!(show.contains(OWNER_STOPPED), "{show}");
    let show = factory.ok(&["work", "show", "w2"]);
    assert!(show.contains("status: running Build\n"), "{show}");

    factory
        .note("He still reads the files of the unfinished step and ends its work, whose files go.");
    let read_half = ["work", "read", "w1", "steps/half.md", "--unfinished"];
    assert_eq!(factory.ok(&read_half), "half\n");
    let ended = factory.ok(&["work", "end", "w1", "--wait"]);
    assert!(!ended.contains("cleanup left"), "{ended}");
    assert!(!factory.path("state/factory/works/w1").exists());
    let check = factory.ok(&["check"]);
    assert!(check.ends_with("ready\n"), "{check}");

    factory.note("The session ends, its result is recorded, and the executor ends with it.");
    let_go(&factory, "w2");
    let run = waits.finish(&factory);
    assert_eq!(run.stdout, format!("{DRAINS}stopped the executor\n"));
    assert_eq!((run.status, run.stderr.as_str()), (0, ""));
    assert_eq!(factory.ended(EXECUTOR), Some(0));
    assert_built_at_once(&factory, "w2");

    factory.note("Neither its end nor a start by hand ends the word of the owner.");
    show_work_until(&factory, "w3", OWNER_STOPPED);
    factory.start_again(EXECUTOR);
    assert_eq!(
        executor_status(&factory),
        running("running, stopped by the owner")
    );
    let show = factory.exits(12, &filing("quick", "stand-in", true));
    assert!(show.contains(OWNER_STOPPED), "{show}");
    assert_eq!(sessions(&factory, "w3"), 0);

    factory.note("He resumes it, and the work that waited walks on.");
    assert_eq!(factory.ok(&["executor", "resume"]), RESUMED);
    assert_built_at_once(&factory, "w3");
    assert_built_at_once(&factory, "w4");
}

#[test]
fn the_stop_of_the_owner_outlives_a_killed_executor_and_a_resume_during_a_drain_keeps_it() {
    let Some(mut factory) = started("stop-executor-resume") else {
        return;
    };
    file_held(&factory, "w1");

    factory.note(
        "The owner stops the executor and resumes it before its session has ended, so it goes on.",
    );
    let stop = ["executor", "stop", "--wait"];
    let mut waits = factory.begin(&stop);
    let waits_in_json = factory.begin(&["executor", "stop", "--wait", "--json"]);
    let mut given_up = factory.begin(&stop);
    assert_eq!(waits.accepted(), DRAINS);
    assert_eq!(given_up.accepted(), DRAINS);
    waits_in_json.takes_ctrl_c();
    given_up.interrupt();
    let run = given_up.finish(&factory);
    assert_eq!(
        run.stderr,
        "factory: refused (wait-interrupted): stopped waiting; the command was accepted and the executor stops once its sessions have ended\n"
    );
    assert_eq!((run.status, run.stdout.as_str()), (130, DRAINS));
    assert!(intent(&factory));
    assert_eq!(factory.ok(&["executor", "resume"]), RESUMED);
    let run = waits.finish(&factory);
    let told =
        "the executor was resumed before its sessions had ended, so it goes on and takes work";
    assert_eq!(
        run.stderr,
        format!("factory: refused (executor-resumed): {told}\n")
    );
    assert_eq!((run.status, run.stdout.as_str()), (1, DRAINS));
    let run = waits_in_json.finish(&factory);
    let failure = json!({"code": "executor-resumed", "description": told, "retry_safe": true,
        "problems": [], "identity": null, "state": null});
    assert_eq!(
        (run.status, parsed(&run.stdout)),
        (1, json!({"refused": failure}))
    );
    assert!(!intent(&factory));
    let_go(&factory, "w1");
    assert_built_at_once(&factory, "w1");
    file_held(&factory, "w2");

    factory.note(
        "He stops it again, it is killed, and the next one takes no order until he resumes it.",
    );
    let in_json = factory.ok(&["executor", "stop", "--json"]);
    assert_eq!(parsed(&in_json), done());
    factory.kill(EXECUTOR);
    show_work_until(
        &factory,
        "w2",
        "a session did not finish: the executor stopped",
    );
    factory.start_again(EXECUTOR);
    scene_of(&factory, "w2", 2, PASSED);
    scene_of(&factory, "w3", 1, PASSED);
    // the order of a new work reaches the executor at once, and w2 waits for its next try
    let show = factory.exits(12, &filing("quick", "stand-in", true));
    assert!(show.contains(OWNER_STOPPED), "{show}");
    show_work_until(&factory, "w2", OWNER_STOPPED);
    let check = factory.ok(&["check"]);
    assert!(check.ends_with("ready\n"), "{check}");
    assert_eq!([sessions(&factory, "w2"), sessions(&factory, "w3")], [1, 0]);
    assert_eq!(
        parsed(&factory.ok(&["executor", "resume", "--json"])),
        done()
    );
    show_work_until(&factory, "w2", AT_APPROVE);
    assert_eq!(sessions(&factory, "w2"), 2);
    assert_built_at_once(&factory, "w3");
}

#[test]
fn the_exit_of_a_drained_executor_cuts_no_answer_to_a_command() {
    let Some(mut factory) = crate::check::start("stop-executor-answers") else {
        return;
    };
    let mise = r#"PATH=/usr/bin:/bin
touch scenes/asked
for i in $(seq 600); do [ -e scenes/go ] && break; sleep 0.05; done
echo 2026.11.4"#;
    program(&factory, "mise", mise);

    factory.note("The owner stops the executor while a check of the machine waits for mise.");
    let drains = "the executor drains: 0 sessions run\n";
    let stopped = format!("{drains}stopped the executor\n");
    let check = factory.begin(&["check"]);
    wait_for_file(&factory, "asked");
    let mut waits = factory.begin(&["executor", "stop", "--wait"]);
    assert_eq!(waits.accepted(), drains);
    factory.write("scenes/go", "");
    let run = check.finish(&factory);
    assert_eq!((run.status, run.stderr.as_str()), (0, ""));
    assert!(run.stdout.contains("mise: 2026.11.4\n"), "{}", run.stdout);
    assert_eq!(waits.finish(&factory).stdout, stopped);
    assert_eq!(factory.ended(EXECUTOR), Some(0));

    factory.note("He stops one that has nothing in hand.");
    factory.start_again(EXECUTOR);
    assert_eq!(factory.ok(&["executor", "stop", "--wait"]), stopped);
    assert_eq!(factory.ended(EXECUTOR), Some(0));
}

#[test]
fn a_command_that_meets_the_exit_of_the_executor_finds_it_gone() {
    let factory = Factory::without_programs("stop-executor-exits");
    let channel = factory.path("run/factory/executor-control.sock");
    let gone = [
        ("stop", (0, NO_EXECUTOR, ""), true),
        ("resume", (1, "", RESUMED_ALONE), false),
    ];
    for (command, told, kept) in gone {
        // the system closes the connections of a program that exits, and a moment later the socket on which it listens
        let listener = contracts::bind_private(&channel).unwrap();
        let asks = factory.begin(&["executor", command]);
        let (stream, _) = listener.accept().unwrap();
        let own = CLIENT.hello(EXECUTOR, env!("CARGO_PKG_VERSION"));
        drop(contracts::greet(stream, "factory", &CLIENT, &own).unwrap());
        thread::sleep(Duration::from_millis(200));
        drop(listener);
        let run = asks.finish(&factory);
        let said = (run.status, run.stdout.as_str(), run.stderr.as_str());
        assert_eq!((said, intent(&factory)), (told, kept));
        // the next round binds it again, and a program that another scenario starts in this moment may hold the closed
        // listener a little longer
        fs::remove_file(&channel).unwrap();
    }
}

#[test]
fn a_stop_with_no_executor_keeps_the_word_of_the_owner_and_the_end_signal_leaves_none() {
    let Some(mut factory) = started("stop-no-executor") else {
        return;
    };
    scene_of(&factory, "w1", 1, PASSED);
    factory.kill(EXECUTOR);
    let show = factory.exits(12, &filing("quick", "stand-in", true));
    assert!(show.contains("Build: no executor at "), "{show}");
    let missing = "; the executor is not installed: `factory install --from <directory>` installs the factory from a local build\n";
    assert!(show.contains(missing), "{show}");

    factory.note(
        "No executor runs, and the owner stops it: the work waits for his word and for no start.",
    );
    assert_eq!(factory.ok(&["executor", "stop", "--wait"]), NO_EXECUTOR);
    assert!(intent(&factory));
    let in_json = factory.ok(&["executor", "stop", "--json"]);
    assert_eq!(parsed(&in_json), done());
    show_work_until(&factory, "w1", OWNER_STOPPED);
    for _ in 0..2 {
        let run = factory.run(&["executor", "resume"]);
        assert_eq!((run.status, run.stderr.as_str()), (1, RESUMED_ALONE));
        assert!(!intent(&factory));
        show_work_until(&factory, "w1", "Build: no executor at ");
    }
    factory.start_again(EXECUTOR);
    assert_built_at_once(&factory, "w1");

    factory.note("The service manager ends the executor twice while a session runs, which it brings to its end.");
    let signals = "grep '^Sig[BI]' /proc/self/status > \"$scenes/signals\"\n";
    let held = "touch \"$scenes/runs\"\nwhile [ ! -e \"$scenes/go\" ]; do sleep 0.05; done\n";
    scene_of(&factory, "w2", 1, &format!("{signals}{held}{PASSED}"));
    scene_of(&factory, "w3", 1, PASSED);
    factory.ok(&filing("quick", "stand-in", false));
    wait_for_file(&factory, "w2/runs");
    factory.terminate(EXECUTOR);
    factory.terminate(EXECUTOR);
    let show = factory.exits(12, &filing("quick", "stand-in", true));
    let drains = "status: waiting for an executor at Build: the executor of this machine drains: it ends once the work it took has ended, and takes no new work\n";
    assert!(show.contains(drains), "{show}");
    let draining = running("draining, 1 session") + "session w2 Build, <n> s\n";
    assert_eq!(executor_status(&factory), draining);
    let told = "the executor ends once its sessions have ended: `factory engine interrupt` ends them at once, and `factory executor start` starts it again after that";
    let start = ["executor", "start"];
    assert_refused(&factory, &start, "executor-draining", told);

    factory.note("A resume ends the word of the owner alone, and the executor still ends.");
    let mut waits = factory.begin(&["executor", "stop", "--wait"]);
    assert_eq!(waits.accepted(), DRAINS);
    assert!(intent(&factory));
    assert_eq!(factory.ok(&["executor", "resume"]), RESUMED);
    assert_eq!(executor_status(&factory), draining);
    let_go(&factory, "w2");
    let run = waits.finish(&factory);
    assert_eq!(run.stdout, format!("{DRAINS}stopped the executor\n"));
    assert_eq!(factory.ended(EXECUTOR), Some(0));
    assert_built_at_once(&factory, "w2");
    assert_takes_the_end_signal(&read(&factory.path("scenes/w2/signals")));
    assert!(!intent(&factory));
    factory.start_again(EXECUTOR);
    assert_built_at_once(&factory, "w3");
}

#[test]
fn the_status_of_the_executor_tells_its_state_its_sessions_and_the_word_of_the_owner() {
    let mut factory = Factory::without_programs("executor-status");
    let in_json = |factory: &Factory, state: &str, stopped_by_owner: bool, works: &[&str]| {
        let mut status = parsed(&factory.ok(&["executor", "status", "--json"]));
        let sessions = status["ok"]["executor"]["sessions"].as_array_mut();
        for session in sessions.unwrap() {
            assert!(session["seconds"].take().as_u64().unwrap() < 60);
        }
        let sessions = works
            .iter()
            .map(|work| json!({"work": work, "step": "Build", "seconds": null}));
        let version = (state != "stopped").then_some(env!("CARGO_PKG_VERSION"));
        let executor = json!({"state": state, "version": version,
            "stopped_by_owner": stopped_by_owner, "sessions": sessions.collect::<Vec<_>>()});
        let expected = json!({"reply": "status", "engine": null, "executor": executor,
            "suspended": null, "store_bytes": null, "last_backup": null, "findings": null});
        assert_eq!(status, json!({ "ok": expected }));
    };
    assert_eq!(executor_status(&factory), "executor: stopped\n");
    in_json(&factory, "stopped", false, &[]);
    assert!(!factory.path("state").exists());
    assert_eq!(factory.ok(&["executor", "stop"]), NO_EXECUTOR);
    let stopped = "executor: stopped, stopped by the owner\n";
    assert_eq!(executor_status(&factory), stopped);
    in_json(&factory, "stopped", true, &[]);
    drop(factory);

    let Some(started) = started("executor-status-running") else {
        return;
    };
    factory = started;
    assert_eq!(executor_status(&factory), running("running"));
    in_json(&factory, "running", false, &[]);
    file_held(&factory, "w1");
    file_held(&factory, "w2");
    let sessions = "session w1 Build, <n> s\nsession w2 Build, <n> s\n";
    assert_eq!(
        executor_status(&factory),
        running("running, 2 sessions") + sessions
    );
    in_json(&factory, "running", false, &["w1", "w2"]);
    assert_eq!(
        factory.ok(&["executor", "stop"]),
        "the executor drains: 2 sessions run\n"
    );
    assert_eq!(
        executor_status(&factory),
        running("draining, 2 sessions, stopped by the owner") + sessions
    );
    in_json(&factory, "draining", true, &["w1", "w2"]);
    let_go(&factory, "w1");
    let_go(&factory, "w2");
    assert_eq!(factory.ended(EXECUTOR), Some(0));
    assert_eq!(executor_status(&factory), stopped);
}

#[test]
fn suspended_factory_work_lets_a_session_end_and_starts_nothing_until_the_owner_resumes_it() {
    let Some(mut factory) = started("suspend") else {
        return;
    };
    factory.write(
        "twice.flow",
        "flow twice\nrounds 1\nsession Build class=standard\nsession Polish class=standard\nconsent Approve back=Build\n",
    );
    factory.ok(&["flow", "add", "twice.flow"]);
    for (work, session) in [("w1", 2), ("w2", 1), ("w3", 1)] {
        scene_of(&factory, work, session, PASSED);
    }
    file_held_in(&factory, "twice", "w1");

    factory.note("The owner suspends factory work while the session of w1 runs.");
    assert_eq!(
        factory.ok(&["suspend"]),
        "suspended factory work: 1 session finishes its step\n"
    );
    let show = factory.ok(&["work", "show", "w1"]);
    assert!(show.contains("status: running Build\n"), "{show}");
    let assert_waits = |factory: &Factory, work: &str| {
        let filed = factory.exits(12, &filing("quick", "stand-in", true));
        let status = "status: suspended at Build: factory work is suspended\n";
        assert!(
            filed.starts_with(&format!("filed {work}\n")) && filed.contains(status),
            "{filed}"
        );
    };
    assert_waits(&factory, "w2");

    factory.note("The session ends, and the next step waits.");
    let_go(&factory, "w1");
    let status = "suspended at Polish: factory work is suspended";
    let show = show_work_until(&factory, "w1", &format!("status: {status}\n"));
    assert!(show.contains("  Build visit 1: passed"), "{show}");
    let list = factory.ok(&["work", "list"]);
    assert!(list.contains(status), "{list}");
    let show = parsed(&factory.ok(&["work", "show", "w1", "--json"]));
    assert_eq!(
        show["ok"]["status"],
        json!({"state": "suspended", "step": "Polish"})
    );
    assert_eq!(factory.ok(&["pending"]), "nothing waits for the owner\n");

    factory.note("The suspension outlives the engine, and another one changes nothing.");
    factory.kill(ENGINE);
    factory.start_again(ENGINE);
    assert_waits(&factory, "w3");
    assert_eq!(
        factory.ok(&["suspend"]),
        "suspended factory work: 0 sessions finish their steps\n"
    );
    let mut told = parsed(&factory.ok(&["suspend", "--json"]));
    assert!(told["ok"]["identity"].take().is_string());
    assert_eq!(told, json!({"ok": {"reply": "done", "identity": null}}));
    thread::sleep(Duration::from_millis(500));
    let ran = ["w1", "w2", "w3"].map(|work| sessions(&factory, work));
    assert_eq!(ran, [1, 0, 0]);
    let recorded = |factory: &Factory, event: &str| factory.changes().matches(event).count();
    assert_eq!(recorded(&factory, "factory-suspended"), 1);
    let log = read(&factory.path("data/factory/workspace/events.jsonl"));
    assert_eq!(log.matches(r#""command":"suspend""#).count(), 3, "{log}");

    factory.note("He resumes it, twice, and each work walks on.");
    for _ in 0..2 {
        assert_eq!(factory.ok(&["resume"]), "resumed factory work\n");
    }
    assert_eq!(recorded(&factory, "factory-resumed"), 1);
    for work in ["w1", "w2", "w3"] {
        let show = show_work_until(&factory, work, AT_APPROVE);
        assert!(!show.contains("did not finish"), "{show}");
    }
    assert_eq!(sessions(&factory, "w1"), 2);
}

// the sum of the lengths of the files of the store
fn stored(factory: &Factory) -> u64 {
    let store = factory.path("data/factory/workspace");
    let mut find = Command::new("find");
    let found = find.arg(store).args(["-type", "f", "-printf", "%s\n"]);
    let lengths = String::from_utf8(found.output().unwrap().stdout).unwrap();
    lengths
        .lines()
        .map(|length| length.parse::<u64>().unwrap())
        .sum()
}

// the object that a status command writes, with null for all but the state of the programs
fn told_alone(engine: Value, executor: Value) -> Value {
    json!({"ok": {"reply": "status", "engine": engine, "executor": executor, "suspended": null,
        "store_bytes": null, "last_backup": null, "findings": null}})
}

#[test]
fn a_status_of_programs_that_do_not_run_starts_none_and_makes_nothing() {
    let factory = Factory::without_programs("status-absent");
    let engine = json!({"state": "stopped", "version": null});
    let executor =
        json!({"state": "stopped", "version": null, "stopped_by_owner": false, "sessions": []});
    for (command, lines, object) in [
        (
            &["status"][..],
            "engine: stopped\nexecutor: stopped\n",
            told_alone(engine.clone(), executor),
        ),
        (
            &["engine", "status"],
            "engine: stopped\n",
            told_alone(engine, Value::Null),
        ),
    ] {
        assert_eq!(factory.ok(command), lines);
        let written = factory.ok(&[command, &["--json"]].concat());
        assert_eq!(parsed(&written), object);
    }
    for made in ["data", "state", "run"] {
        assert!(!factory.path(made).exists(), "{made}");
    }
}

#[test]
fn a_program_of_another_version_is_told_with_that_version_and_nothing_else() {
    let factory = Factory::without_programs("status-versions");
    // the engine refuses the client, and the executor welcomes it and is refused by it
    let listens = |socket: &str| {
        let channel = factory.path(&format!("run/factory/{socket}.sock"));
        contracts::bind_private(&channel).unwrap()
    };
    let (engine, executor) = (listens("engine"), listens("executor-control"));
    thread::spawn(move || {
        let refuses = |stream| {
            // that of stage 3
            let mut own = CLIENT.hello("factory-engine", "0.3.0");
            own.requires = ">=0.3.0 <1.0.0".into();
            (own.protocol.min, own.protocol.max) = (0, 0);
            contracts::greet(stream, "factory", &CLIENT, &own).map(|_| ())
        };
        contracts::serve_each(&engine, refuses, |_| ())
    });
    thread::spawn(move || {
        let welcomes = |mut stream: UnixStream| {
            BufReader::new(&stream).read_line(&mut String::new())?;
            let welcome = json!({"welcome": {"component": "factory-executor", "version": "1.0.0",
                "requires": ">=0.4.0 <2.0.0", "protocol": {"major": 23, "minor": 1},
                "capabilities": []}});
            writeln!(stream, "{welcome}")
        };
        contracts::serve_each(&executor, welcomes, |_| ())
    });

    let [engine, executor] = [
        "engine: running, version 0.3.0\n",
        "executor: running, version 1.0.0\n",
    ];
    assert_eq!(factory.ok(&["status"]), format!("{engine}{executor}"));
    assert_eq!(factory.ok(&["engine", "status"]), engine);
    assert_eq!(factory.ok(&["executor", "status"]), executor);
    let told = told_alone(
        json!({"state": "running", "version": "0.3.0"}),
        json!({"state": "running", "version": "1.0.0", "stopped_by_owner": false,
            "sessions": null}),
    );
    assert_eq!(parsed(&factory.ok(&["status", "--json"])), told);
    contracts::keep_stop_intent(&factory.path("state/factory")).unwrap();
    assert_eq!(
        factory.ok(&["executor", "status"]),
        "executor: running, version 1.0.0, stopped by the owner\n"
    );
    let told = format!(
        "factory {VERSION} works with factory-engine >=0.4.0 <1.0.0 and not with 0.3.0; `factory engine stop --wait` stops it in another version too"
    );
    assert_refused(&factory, &["pending"], "protocol-incompatible", &told);

    factory.note("Nobody started them as services, so only a signal of the owner stops them.");
    contracts::end_stop_intent(&factory.path("state/factory")).unwrap();
    for program in ["engine", "executor"] {
        let told = format!(
            "the {program} that runs is of another version, and its service factory-{program}.service did not start it: `kill {}` stops it in its ordinary way",
            std::process::id()
        );
        assert_refused(&factory, &[program, "stop"], "protocol-incompatible", &told);
        assert_eq!(calls(&factory), asks_process(program));
    }
    assert!(!intent(&factory));

    factory.note("They are services, and the service manager fails at the stop.");
    let script = format!(
        "[ \"$2\" = show ] && echo {} && exit\necho no medium >&2\nexit 1",
        std::process::id()
    );
    program(&factory, "systemctl", &script);
    let fails = |call: &str| {
        format!("`systemctl --user stop {call}` ended with exit status: 1 and said: no medium")
    };
    let told = format!(
        "the stop of the owner holds, but the executor runs on: {}",
        fails("--no-block factory-executor.service")
    );
    assert_refused(&factory, &["executor", "stop"], "client-failed", &told);
    assert!(intent(&factory));
    // and says before that of no stop that nobody has
    let told = fails("--no-block factory-engine.service");
    let stop = ["engine", "stop", "--wait"];
    assert_refused(&factory, &stop, "client-failed", &told);
}

// the call that asks for the process of the service
fn asks_process(program: &str) -> String {
    format!("--user show --property MainPID --value factory-{program}.service\n")
}

#[test]
fn a_program_of_another_version_is_stopped_through_its_service_as_every_other_command_says() {
    let Some(mut factory) = Factory::for_sessions("stop-versions") else {
        return;
    };
    real_build(&factory, "other", true);
    for name in [ENGINE, EXECUTOR] {
        let place = factory.path(&format!("other/{name}"));
        factory.serve_program(name, &place, &[]);
    }
    let other = factory.path("other/factory");
    let own = std::mem::replace(&mut factory.cli, other);
    origin(&factory, "api", "alert.rs");
    set_up(&factory);
    file_held(&factory, "w1");
    factory.cli = own;
    calls(&factory);

    factory.note("The owner updated the CLI alone, and it does not work with either program.");
    let requires = CLIENT.hello("factory", VERSION).requires;
    for (command, program) in [("pending", "engine"), ("check", "executor")] {
        let told = format!(
            "factory {VERSION} works with factory-{program} {requires} and not with {OTHER}; `factory {program} stop --wait` stops it in another version too"
        );
        assert_refused(&factory, &[command], "protocol-incompatible", &told);
    }
    assert_eq!(calls(&factory), "");

    factory
        .note("Its service ends each program in its ordinary way, so both wait for the session.");
    let ends = |program: &str| format!("--user stop factory-{program}.service\n");
    let not_waited = |program: &str| asks_process(program) + &stop_of(program);
    let engine_stops = "the engine stops when its sessions have ended\n";
    let executor_drains = "the executor drains: it stops when its sessions have ended\n";
    assert_eq!(factory.ok(&["engine", "stop"]), engine_stops);
    assert_eq!(calls(&factory), not_waited("engine"));
    assert!(!intent(&factory));
    assert_eq!(factory.ok(&["executor", "stop"]), executor_drains);
    assert_eq!(calls(&factory), not_waited("executor"));
    // without it the engine would start the next one
    assert!(intent(&factory));

    let mut waits = factory.begin(&["engine", "stop", "--wait"]);
    assert_eq!(waits.accepted(), engine_stops);
    // the service manager has the stop before the command says so and takes Ctrl-C
    let called = calls(&factory);
    assert!(called.starts_with(&not_waited("engine")), "{called}");
    waits.interrupt();
    let run = waits.finish(&factory);
    let interrupted = "factory: refused (wait-interrupted): stopped waiting; the command was accepted and the engine stops once its sessions have ended\n";
    assert_eq!((run.status, run.stderr.as_str()), (130, interrupted));
    assert_eq!(run.stdout, engine_stops);
    calls(&factory);

    let engine = factory.begin(&["engine", "stop", "--wait"]);
    let executor = factory.begin(&["executor", "stop", "--wait", "--json"]);
    for program in ["engine", "executor"] {
        called_until(&factory, &ends(program), 1);
    }
    thread::sleep(Duration::from_millis(300));
    for name in [ENGINE, EXECUTOR] {
        assert!(factory.served(name).is_some(), "{name} left its session");
    }
    let_go(&factory, "w1");
    let run = engine.finish(&factory);
    let stopped = format!("{engine_stops}stopped the engine\n");
    assert_eq!((run.status, run.stdout), (0, stopped), "{}", run.stderr);
    assert!(factory.served(ENGINE).is_none());
    let run = executor.finish(&factory);
    assert_eq!(
        (run.status, parsed(&run.stdout)),
        (0, done()),
        "{}",
        run.stderr
    );
    assert!(factory.served(EXECUTOR).is_none());

    factory
        .note("The next engine has the end of the session, and leaves the executor to the owner.");
    factory.serve(ENGINE, &[]);
    factory.serve(EXECUTOR, &[]);
    assert_built_at_once(&factory, "w1");
    scene_of(&factory, "w2", 1, PASSED);
    let show = factory.exits(12, &filing("quick", "stand-in", true));
    assert!(show.contains(OWNER_STOPPED), "{show}");
    let called = calls(&factory);
    assert!(!called.contains(&start_of(EXECUTOR)), "{called}");
    assert_eq!(factory.ok(&["executor", "resume"]), RESUMED);
    show_work_until(&factory, "w2", AT_APPROVE);
}

#[test]
fn two_instances_run_beside_each_other_and_one_works_on_while_the_other_is_stopped() {
    let Some(mut factory) = Factory::for_sessions("instances-two") else {
        return;
    };
    let instances = [(None, "main"), (Some("dev".to_string()), "dev")];
    for (instance, name) in &instances {
        factory.instance = instance.clone();
        let scenes = factory.path(&format!("scenes/{name}"));
        let scenes = [("FACTORY_STAND_IN_SCENES", scenes.to_str().unwrap())];
        factory.serve(ENGINE, &[]);
        factory.serve(EXECUTOR, &scenes);
        origin(&factory, "api", "alert.rs");
        set_up(&factory);
        scene_of(&factory, &format!("{name}/w1"), 1, &held());
        let filed = factory.ok(&filing("quick", "stand-in", false));
        assert_eq!(identified(&filed).1, "filed w1\n");
        wait_for_file(&factory, &format!("{name}/w1/runs"));
    }

    factory.note(
        "Each has its own w1, its own store and state, its own sockets and its own services.",
    );
    let mut processes = Vec::new();
    for (instance, name) in &instances {
        factory.instance = instance.clone();
        let own = factory.directory();
        for place in [
            format!("data/{own}/workspace/.git"),
            format!("state/{own}/works/w1"),
            format!("run/{own}/engine.sock"),
            format!("run/{own}/executor.sock"),
            format!("run/{own}/executor-control.sock"),
        ] {
            assert!(factory.path(&place).exists(), "{place}");
        }
        let clone = format!("state/{own}/works/w1/repositories/api");
        let branch = factory.git(&clone, &["rev-parse", "--abbrev-ref", "HEAD"]);
        assert_eq!(branch, format!("factory/{name}/w1\n"));
        for name in [ENGINE, EXECUTOR] {
            assert_eq!(factory.starts(name), 1);
            processes.extend(factory.served(name));
        }
    }
    processes.sort();
    processes.dedup();
    assert_eq!(processes.len(), 4);

    factory.note("The owner stops the default instance, and the other one works on.");
    factory.instance = None;
    let_go(&factory, "main/w1");
    show_work_until(&factory, "w1", AT_APPROVE);
    for program in ["engine", "executor"] {
        factory.ok(&[program, "stop", "--wait"]);
    }
    assert!(intent(&factory));
    assert_eq!(
        factory.ok(&["status"]),
        "engine: stopped\nexecutor: stopped, stopped by the owner\n"
    );
    factory.instance = Some("dev".into());
    assert!(!factory.path("state/factory-dev/stopped").exists());
    assert_eq!(
        executor_status(&factory),
        running("running, 1 session") + "session w1 Build, <n> s\n"
    );
    let_go(&factory, "dev/w1");
    let show = show_work_until(&factory, "w1", AT_APPROVE);
    assert!(!show.contains("did not finish"), "{show}");
}

#[test]
fn the_status_of_the_factory_tells_both_programs_the_suspension_and_the_size_of_the_store() {
    let Some(mut factory) = started("status") else {
        return;
    };
    let rest = |factory: &Factory, work: &str| {
        let bytes = stored(factory);
        assert!(bytes > 0);
        format!("factory work: {work}\nstore: {bytes} bytes\nlast backup: none\n")
    };
    let engine = |state: &str| format!("engine: {state}, version {VERSION}\n");
    let whole = engine("running") + &running("running") + &rest(&factory, "not suspended");
    assert_eq!(factory.ok(&["status"]), whole);
    assert_eq!(factory.ok(&["engine", "status"]), engine("running"));
    let mut told = json!({"reply": "status", "engine": {"state": "running", "version": VERSION},
        "executor": {"state": "running", "version": VERSION, "stopped_by_owner": false,
            "sessions": []},
        "suspended": false, "store_bytes": stored(&factory), "last_backup": null, "findings": []});
    let status = parsed(&factory.ok(&["status", "--json"]));
    assert_eq!(status["ok"], told);
    let status = parsed(&factory.ok(&["engine", "status", "--json"]));
    told["executor"] = Value::Null;
    assert_eq!(status["ok"], told);
    // a directory of the store that the engine cannot read
    let closed = factory.path("data/factory/workspace/.git/closed");
    fs::create_dir(&closed).unwrap();
    fs::set_permissions(&closed, Permissions::from_mode(0o000)).unwrap();
    let failed = factory.exits(1, &["status", "--json"]);
    assert!(failed.contains("store-failed"), "{failed}");
    fs::remove_dir(closed).unwrap();

    factory.note("Both programs wait for the session of w1, and factory work is suspended.");
    file_held(&factory, "w1");
    factory.ok(&["suspend"]);
    assert_eq!(factory.ok(&["executor", "stop"]), DRAINS);
    assert_eq!(factory.ok(&["engine", "stop"]), STOPS);
    let drains = running("draining, 1 session, stopped by the owner");
    let whole = engine("stopping") + &drains + &rest(&factory, "suspended");
    assert_eq!(factory.ok(&["status"]), whole);
    assert_eq!(factory.ok(&["engine", "status"]), engine("stopping"));
    let_go(&factory, "w1");
    assert_eq!(factory.ended(ENGINE), Some(0));
    assert_eq!(factory.ended(EXECUTOR), Some(0));
    assert_eq!(
        factory.ok(&["status"]),
        "engine: stopped\nexecutor: stopped, stopped by the owner\n"
    );

    factory.note("A program that hangs is told as one that does not answer, after 10 seconds.");
    factory.start_again(ENGINE);
    factory.start_again(EXECUTOR);
    let assert_hangs = |factory: &Factory, peer: &str, process: i32, commands: &[&[&str]]| {
        let asked = commands.iter().map(|command| factory.begin(command));
        for asked in asked.collect::<Vec<_>>() {
            let run = asked.finish(factory);
            let code = format!("factory: refused ({peer}-unreachable): the {peer} at ");
            let hangs =
                format!(" does not answer: process {process} gave no greeting within 10 s\n");
            assert!(
                run.stderr.starts_with(&code) && run.stderr.ends_with(&hangs),
                "{}",
                run.stderr
            );
            assert_eq!((run.status, run.stdout.as_str()), (1, ""));
        }
    };
    let process = factory.freeze(ENGINE);
    assert_hangs(
        &factory,
        "engine",
        process,
        &[&["status"], &["engine", "status"]],
    );
    factory.thaw(ENGINE);
    let process = factory.freeze(EXECUTOR);
    assert_hangs(&factory, "executor", process, &[&["status"]]);
    assert_eq!(factory.ok(&["engine", "status"]), engine("running"));
    factory.thaw(EXECUTOR);
}

#[test]
fn a_drain_that_begins_between_a_preparation_and_its_order_costs_no_fresh_start() {
    let Some(mut factory) = started("stop-executor-between") else {
        return;
    };
    scene_of(&factory, "w1", 1, PASSED);
    hook_of_the_store(
        &factory,
        "commit-msg",
        "grep -q 'session started' \"$1\" || exit 0\ntouch .git/held\nwhile [ ! -e .git/go ]; do sleep 0.05; done",
    );
    factory.ok(&filing("quick", "stand-in", false));
    let held = factory.path("data/factory/workspace/.git/held");
    for _ in 0..500 {
        if held.exists() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(held.exists(), "no session was started");

    factory.note("The engine records the start of a session that the executor was asked for, and the owner stops the executor.");
    assert_eq!(
        factory.ok(&["executor", "stop"]),
        "the executor drains: 0 sessions run\n"
    );
    assert_eq!(
        executor_status(&factory),
        running("draining, stopped by the owner")
    );
    factory.write("data/factory/workspace/.git/go", "");
    assert_built_at_once(&factory, "w1");
    assert_eq!(factory.ended(EXECUTOR), Some(0));
}

#[test]
fn an_end_that_cannot_be_confirmed_ends_a_draining_executor_with_its_own_status() {
    let Some(mut factory) = started("stop-executor-unconfirmed") else {
        return;
    };
    file_held(&factory, "w1");
    if !hold_session(&factory, "w1") {
        return;
    }
    assert_eq!(factory.ok(&["executor", "stop"]), DRAINS);
    factory.ok(&["work", "end", "w1"]);
    assert_eq!(factory.ended(EXECUTOR), Some(10));
    assert!(intent(&factory));
}

// how many interrupted sessions the history of a work has, and not its consent, which repeats them
fn interruptions(show: &str) -> usize {
    show.matches(&format!("\n{INTERRUPTED}")).count()
}

#[test]
fn an_interrupt_ends_every_session_at_once_and_each_step_starts_fresh_twice_and_no_more() {
    let Some(factory) = started("interrupt") else {
        return;
    };
    assert_eq!(factory.ok(&INTERRUPT), NO_SESSION);
    let in_json = ["engine", "interrupt", "--json"];
    assert_eq!(parsed(&factory.ok(&in_json)), interrupted(&[]));

    factory.note("The sessions of two works run, and the owner ends both at once.");
    scene_of(&factory, "w1", 2, &held());
    scene_of(&factory, "w1", 3, &held());
    scene_of(&factory, "w2", 2, PASSED);
    file_held(&factory, "w1");
    // it writes with no pause, and ends as its input closes
    let writes =
        "touch \"$scenes/runs\"\nuntil read -r -t 0 _; do echo 'tokens 1' >&3; done\nexit 0\n";
    scene_of(&factory, "w2", 1, writes);
    factory.ok(&filing("quick", "stand-in", false));
    wait_for_file(&factory, "w2/runs");
    let begun = Instant::now();
    assert_eq!(
        factory.ok(&INTERRUPT),
        format!("{W1_ENDED}ended the session of w2 at Build\n")
    );
    // each harness ends as it is asked
    assert!(begun.elapsed() < Duration::from_secs(8), "ended by force");
    let show = show_work_until(&factory, "w2", AT_APPROVE);
    assert!(show.contains(&format!("{INTERRUPTED}first, ")), "{show}");
    assert_eq!(sessions(&factory, "w2"), 2);
    let message = read(&factory.path("scenes/w2/2.message"));
    let told = "This step was interrupted: the owner interrupted the session.";
    assert!(message.contains(told), "{message}");

    factory.note("He ends the two fresh sessions of w1 as well, and the step has no third one.");
    wait_for_file(&factory, "w1/2.runs");
    assert_eq!(parsed(&factory.ok(&in_json)), interrupted(&["w1"]));
    wait_for_file(&factory, "w1/3.runs");
    assert_eq!(factory.ok(&INTERRUPT), W1_ENDED);
    let show = show_work_until(&factory, "w1", "status: stopped at Build");
    let stop = "the step did not finish after 2 fresh starts: the owner interrupted the session";
    assert!(show.contains(stop), "{show}");
    assert_eq!(interruptions(&show), 3, "{show}");
    assert_eq!(sessions(&factory, "w1"), 3);
}

#[test]
fn an_interrupted_harness_that_does_not_listen_is_forced_and_only_what_was_handed_over_counts() {
    let Some(factory) = started("interrupt-forced") else {
        return;
    };
    for work in ["w1", "w2"] {
        scene_of(&factory, work, 2, PASSED);
    }
    scene_of(&factory, "w1", 1, "touch \"$scenes/runs\"\nsleep 60\n");
    let wrote_early = format!("{PASSED}\n{}", held());
    scene_of(&factory, "w2", 1, &wrote_early);
    // its input closes only once what it hands over is checked
    let ends_slowly = format!(
        "{PASSED}\necho turn-ended >&3\ntouch \"$scenes/runs\"\nread -r _ || touch \"$scenes/asked\"\nsleep 60\n"
    );
    scene_of(&factory, "w3", 1, &ends_slowly);
    for work in ["w1", "w2", "w3"] {
        factory.ok(&filing("quick", "stand-in", false));
        wait_for_file(&factory, &format!("{work}/runs"));
    }
    wait_for_file(&factory, "w3/asked");

    factory.note(
        "w1 does not listen, w2 has a result and works on, and w3 has ended its turn with one.",
    );
    let begun = Instant::now();
    let told = factory.ok(&INTERRUPT);
    let took = begun.elapsed();
    let ended = ["w1", "w2", "w3"].map(|work| format!("ended the session of {work} at Build\n"));
    assert_eq!(told, ended.concat());
    let forced = Duration::from_secs(9)..Duration::from_secs(20);
    assert!(forced.contains(&took), "it took {took:?}");
    for work in ["w1", "w2"] {
        let show = show_work_until(&factory, work, AT_APPROVE);
        assert!(show.contains(&format!("{INTERRUPTED}first, ")), "{show}");
        assert_eq!(sessions(&factory, work), 2, "{show}");
    }
    assert_built_at_once(&factory, "w3");
}

#[test]
fn a_stop_while_git_checks_what_a_session_hands_over_gives_the_check_up_and_asks_the_harness() {
    let Some(factory) = started("interrupt-check") else {
        return;
    };
    // Git waits at its configuration, a pipe, which opens once a Git reads it
    let checked = format!(
        r#"cd "$(repository api)"
mv .git/config .git/kept
mkfifo .git/config
{PASSED}
echo turn-ended >&3
exec 4> .git/config
touch "$scenes/checked"
read -r _ || mv .git/kept .git/config
touch "$scenes/asked"
exit 0
"#
    );
    scene_of(&factory, "w1", 2, PASSED);
    for work in ["w1", "w2"] {
        scene_of(&factory, work, 1, &checked);
        factory.ok(&filing("quick", "stand-in", false));
        wait_for_file(&factory, &format!("{work}/checked"));
    }

    factory.note("The turns of both sessions ended with a result, and Git waits for good as it checks what they hand over. The owner ends w2 and interrupts w1.");
    let begun = Instant::now();
    let ends = factory.begin(&["work", "end", "--wait", "w2"]);
    // before the wait for the command, which lasts as long as a check that is not given up
    wait_for_file(&factory, "w2/asked");
    assert_eq!(ends.finish(&factory).status, 0);
    assert_eq!(factory.ok(&INTERRUPT), W1_ENDED);
    let took = begun.elapsed();
    assert!(took < Duration::from_secs(10), "it took {took:?}");
    let asked = factory.path("scenes/w1/asked");
    assert!(asked.exists(), "the harness of w1 was not asked");
    let show = show_work_until(&factory, "w1", AT_APPROVE);
    assert!(show.contains(&format!("{INTERRUPTED}first, ")), "{show}");
}

#[test]
fn an_interrupt_names_each_session_whose_end_it_could_not_confirm_and_fails() {
    let Some(mut factory) = started("interrupt-unconfirmed") else {
        return;
    };
    scene_of(&factory, "w1", 2, PASSED);
    file_held(&factory, "w1");
    if !hold_session(&factory, "w1") {
        return;
    }

    factory
        .note("A process of the session cannot go away. The owner interrupts it in two terminals.");
    let shown = factory.begin(&INTERRUPT);
    let in_json = factory.begin(&["engine", "interrupt", "--json"]);
    let unconfirmed = "could not confirm the end of the session of w1 at Build";
    let told = "the end of 1 session could not be confirmed";
    let run = shown.finish(&factory);
    assert_eq!(run.stdout, format!("{unconfirmed}\n"));
    assert_eq!(
        run.stderr,
        format!(
            "factory: refused (end-unconfirmed): {told}\n  -: {unconfirmed} (end-unconfirmed)\n"
        )
    );
    assert_eq!(run.status, 1);
    let run = in_json.finish(&factory);
    let problem = json!({"code": "end-unconfirmed", "field": null, "description": unconfirmed});
    let failure = json!({"code": "end-unconfirmed", "description": told, "retry_safe": false,
        "problems": [problem], "identity": null, "state": null});
    assert_eq!(
        (run.status, run.stderr.as_str(), parsed(&run.stdout)),
        (1, "", json!({"refused": failure}))
    );
    assert_eq!(factory.ended(EXECUTOR), Some(10));

    factory.note("The next executor hangs with a session: that is no confirmed end either.");
    factory.start_again(EXECUTOR);
    show_work_until(&factory, "w1", AT_APPROVE);
    scene_of(&factory, "w2", 2, PASSED);
    file_held(&factory, "w2");
    factory.freeze(EXECUTOR);
    let begun = Instant::now();
    let told = factory.exits(1, &INTERRUPT);
    assert!(told.starts_with(&unconfirmed.replace("w1", "w2")), "{told}");
    let waited = begun.elapsed();
    let limit = Duration::from_secs(20)..Duration::from_secs(30);
    assert!(limit.contains(&waited), "it waited {waited:?}");
    let show = factory.ok(&["work", "show", "w2"]);
    assert!(show.contains("status: running Build\n"), "{show}");
    factory.thaw(EXECUTOR);
    let show = show_work_until(&factory, "w2", AT_APPROVE);
    assert!(show.contains(&format!("{INTERRUPTED}first, ")), "{show}");
}

#[test]
fn an_interrupt_lets_the_stop_of_either_program_return_and_nothing_starts_again_under_it() {
    let Some(mut factory) = started("interrupt-stop") else {
        return;
    };
    scene_of(&factory, "w1", 2, &held());
    scene_of(&factory, "w1", 3, PASSED);
    file_held(&factory, "w1");

    factory.note("The engine stops and waits for its session, and the owner ends that at once.");
    let mut waits = factory.begin(&["engine", "stop", "--wait"]);
    assert_eq!(waits.accepted(), STOPS);
    assert_eq!(factory.ok(&INTERRUPT), W1_ENDED);
    let run = waits.finish(&factory);
    assert_eq!(run.stdout, format!("{STOPS}stopped the engine\n"));
    assert_eq!(factory.ended(ENGINE), Some(0));
    assert_eq!(sessions(&factory, "w1"), 1);

    factory.note("The next engine starts the step fresh. The same with the executor.");
    factory.start_again(ENGINE);
    wait_for_file(&factory, "w1/2.runs");
    let mut waits = factory.begin(&["executor", "stop", "--wait"]);
    assert_eq!(waits.accepted(), DRAINS);
    assert_eq!(factory.ok(&INTERRUPT), W1_ENDED);
    let run = waits.finish(&factory);
    assert_eq!(run.stdout, format!("{DRAINS}stopped the executor\n"));
    assert_eq!(factory.ended(EXECUTOR), Some(0));
    show_work_until(&factory, "w1", OWNER_STOPPED);
    assert_eq!(sessions(&factory, "w1"), 2);
    factory.start_again(EXECUTOR);
    factory.ok(&["executor", "resume"]);
    let show = show_work_until(&factory, "w1", AT_APPROVE);
    assert_eq!(interruptions(&show), 2, "{show}");
}

#[test]
fn an_interrupt_under_a_suspension_ends_the_session_and_its_step_waits_until_the_owner_resumes() {
    let Some(factory) = started("interrupt-suspended") else {
        return;
    };
    scene_of(&factory, "w1", 2, PASSED);
    file_held(&factory, "w1");
    factory.ok(&["suspend"]);
    assert_eq!(factory.ok(&INTERRUPT), W1_ENDED);
    let waits = "status: suspended at Build: factory work is suspended\n";
    let show = show_work_until(&factory, "w1", waits);
    assert_eq!(interruptions(&show), 1, "{show}");
    thread::sleep(Duration::from_millis(500));
    assert_eq!(sessions(&factory, "w1"), 1);

    factory.ok(&["resume"]);
    show_work_until(&factory, "w1", AT_APPROVE);
    assert_eq!(sessions(&factory, "w1"), 2);
}

#[test]
fn an_interrupt_gives_up_a_step_that_is_being_prepared_which_costs_no_fresh_start() {
    let name = "interrupt-install";
    let root = std::env::temp_dir().join(format!("factory-{name}-{}", std::process::id()));
    let path = format!("{}:/usr/bin:/bin", root.join("bin").display());
    let Some(mut factory) = Factory::start_processes_with(name, &[("PATH", path)], &[]) else {
        return;
    };
    origin(&factory, "api", "alert.rs");
    set_up(&factory);
    // the first two installs do not end by themselves
    program(
        &factory,
        "mise",
        r#"mkdir scenes/first 2> /dev/null || mkdir scenes/second 2> /dev/null && sleep 300
mkdir -p "$MISE_DATA_DIR/installs/fake/1.0/bin""#,
    );
    factory.ok(&["project", "toolchains", "bookshop", "fake@1.0"]);
    scene_of(&factory, "w1", 1, PASSED);

    factory.note("The engine stops while the machine installs a toolchain for a work, and waits for that. The owner ends it at once.");
    factory.ok(&filing("quick", "stand-in", false));
    wait_for_file(&factory, "first");
    let mut waits = factory.begin(&["engine", "stop", "--wait"]);
    let none = "the engine stops when 0 sessions have ended\n";
    assert_eq!(waits.accepted(), none);
    assert_eq!(factory.ok(&INTERRUPT), NO_SESSION);
    let run = waits.finish(&factory);
    assert_eq!(run.stdout, format!("{none}stopped the engine\n"));

    factory.note("The next engine prepares the step again. With no stop it comes back at once.");
    factory.start_again(ENGINE);
    wait_for_file(&factory, "second");
    assert_eq!(factory.ok(&INTERRUPT), NO_SESSION);
    assert_built_at_once(&factory, "w1");
    let ran = read(&factory.path("ran"));
    assert_eq!(ran.matches("mise install --yes fake@1.0\n").count(), 3);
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
