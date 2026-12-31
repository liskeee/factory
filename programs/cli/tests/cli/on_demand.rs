use std::fs::{self, File};
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use contracts::CLIENT;
use serde_json::{Value, json};

use crate::backup::status_until;
use crate::executor::{origin, program, scene_of, show_work_until, wait_for_file};
use crate::install::calls;
use crate::lifecycle::{
    AT_APPROVE, DRAINS, ENGINE, EXECUTOR, INTERRUPT, NO_EXECUTOR, NO_SESSION, OWNER_STOPPED,
    PASSED, RESUMED, STOPS, executor_status, file_held, held, intent, let_go, running,
};
use crate::session_limit::{filing, set_up};
use crate::store::aside;
use crate::support::Factory;

const ADD: [&str; 7] = [
    "project",
    "add",
    "bookshop",
    "--repository",
    "api=github:owner/api",
    "--base",
    "main",
];
const ONE: &str = "9f2c4e0b7a6d4c1e8f3a5b2d7c9e0f1a";
const LEFT: &str =
    "cleanup left: the files of the work stayed on the executor, which is asked again: ";

// the call that starts the service of the program
pub fn start_of(program: &str) -> String {
    format!("--user start --no-block {program}.service\n")
}

// the call that ends the service of the `engine` or of the `executor`, or gives up the start that is due
pub fn stop_of(program: &str) -> String {
    format!("--user stop --no-block factory-{program}.service\n")
}

fn asks_failed(program: &str) -> String {
    format!("--user is-failed {program}.service\n")
}

fn failed(program: &str) -> String {
    format!(
        "the service factory-{program}.service has failed: `journalctl --user -u factory-{program}.service` tells why, and `factory {program} start` starts it again"
    )
}

fn not_installed(program: &str) -> String {
    format!(
        "the {program} is not installed: `factory install --from <directory>` installs the factory from a local build"
    )
}

// waits until the call stands in the log of the stand-in this many times, and gives the log
pub fn called_until(factory: &Factory, call: &str, times: usize) -> String {
    let asked = Instant::now();
    loop {
        let called = fs::read_to_string(factory.path("systemctl.log")).unwrap_or_default();
        if called.matches(call).count() >= times {
            return called;
        }
        let took = asked.elapsed();
        assert!(took < Duration::from_secs(40), "after {took:?}: {called}");
        thread::sleep(Duration::from_millis(20));
    }
}

// puts the service into the state, in one step, since the stand-in may look at any moment
fn put(factory: &Factory, program: &str, state: &str) -> PathBuf {
    let place = factory.path(&format!("services/{}.state", factory.unit(program)));
    let new = place.with_added_extension("new");
    fs::write(&new, format!("{state}\n")).unwrap();
    fs::rename(&new, &place).unwrap();
    place
}

// asserts that the command is refused with these words alone
pub fn assert_refused(factory: &Factory, words: &[&str], code: &str, told: &str) {
    let run = factory.run(words);
    let refused = format!("factory: refused ({code}): {told}\n");
    assert_eq!((run.status, run.stderr.as_str()), (1, refused.as_str()));
    assert_eq!(run.stdout, "");
}

// a factory whose programs have services, and run once something starts those; its project and flows are those of `set_up`
fn installed(name: &str) -> Option<Factory> {
    let factory = Factory::for_sessions(name)?;
    factory.serve(ENGINE, &[]);
    factory.serve(EXECUTOR, &[]);
    origin(&factory, "api", "alert.rs");
    set_up(&factory);
    calls(&factory);
    Some(factory)
}

#[test]
fn a_command_that_needs_the_engine_starts_its_service_once_and_every_other_starts_nothing() {
    let factory = Factory::without_programs("demand-engine");
    factory.serve(ENGINE, &[]);
    factory.note("No engine runs, and the owner adds a project.");
    assert_eq!(factory.ok(&ADD), "added project bookshop\n");
    let called = calls(&factory);
    let starts = asks_failed(ENGINE) + &start_of(ENGINE);
    assert!(
        called.starts_with(&starts) && !called.contains("reset-failed"),
        "{called}"
    );
    assert_eq!(factory.starts(ENGINE), 1);
    factory.ok(&["project", "show", "bookshop"]);
    assert_eq!(calls(&factory), "");

    factory.note("The engine is gone, and two commands need it at once.");
    factory.kill_service(ENGINE);
    let both =
        [&["project", "show", "bookshop"][..], &["pending"]].map(|words| factory.begin(words));
    for command in both {
        let run = command.finish(&factory);
        assert_eq!(run.status, 0, "{}", run.stderr);
    }
    assert_eq!(factory.starts(ENGINE), 2);

    factory.note("These commands need no engine, and leave it where it is.");
    calls(&factory);
    // a program that is gone may have crashed, after which the service manager would start it again
    factory.ok(&["engine", "stop", "--wait"]);
    factory.service_ended(ENGINE);
    assert_eq!(calls(&factory), stop_of("engine"));
    factory.ok(&["engine", "stop"]);
    assert_eq!(calls(&factory), stop_of("engine"));
    for words in [
        &["status"][..],
        &["engine", "status"],
        &INTERRUPT,
        &["executor", "status"],
        &["executor", "stop"],
        &["receipt", "list"],
    ] {
        factory.ok(words);
        assert_eq!(calls(&factory), "", "{words:?}");
    }
    let control = factory.path("run/factory/executor-control.sock");
    let absent = format!(
        "no executor at {}: No such file or directory (os error 2)",
        control.display()
    );
    for (installs, told) in [
        (false, not_installed("executor")),
        (true, "`factory executor start` starts it".into()),
    ] {
        if installs {
            factory.write_unit(EXECUTOR);
        }
        for words in [
            &["check"][..],
            &["harness", "program", "codex", "/opt/codex"],
        ] {
            assert_refused(
                &factory,
                words,
                "executor-unreachable",
                &format!("{absent}; {told}"),
            );
            assert_eq!(calls(&factory), "", "{words:?}");
        }
    }
    assert_eq!(factory.starts(ENGINE), 2);

    factory.note(
        "A command that lost its reply has a file, and only the engine knows what became of it.",
    );
    fs::create_dir_all(factory.path("state/factory/client")).unwrap();
    factory.write(&format!("state/factory/client/{ONE}.json"), "{}");
    let list = factory.ok(&["receipt", "list"]);
    assert!(list.contains("state: never accepted\n"), "{list}");
    assert_eq!(factory.starts(ENGINE), 3);
}

#[test]
fn an_engine_that_cannot_come_up_is_told_within_seconds_and_in_words() {
    let factory = Factory::without_programs("demand-refused");
    let refused = |told: &str| assert_refused(&factory, &["pending"], "engine-unreachable", told);
    let soon = |asked: Instant| {
        let took = asked.elapsed();
        assert!(took < Duration::from_secs(10), "told after {took:?}");
    };

    factory.note("No engine is installed.");
    let absent = format!(
        "no engine at {}: No such file or directory (os error 2)",
        factory.path("run/factory/engine.sock").display()
    );
    refused(&format!("{absent}; {}", not_installed("engine")));
    assert_eq!(calls(&factory), "");

    factory.note("The engine refuses its setting.");
    factory.serve(ENGINE, &[("FACTORY_POLL_SECONDS", "x")]);
    let asked = Instant::now();
    refused(&failed("engine"));
    soon(asked);
    let told = factory.exits(1, &["suspend", "--json"]);
    let failure = json!({"code": "engine-unreachable", "description": failed("engine"),
        "retry_safe": true, "problems": [], "identity": null, "state": null});
    let told: Value = serde_json::from_str(&told).unwrap();
    assert_eq!(told, json!({ "refused": failure }));
    assert!(!factory.path("state/factory/client").exists());

    factory.note("The owner mends it, and starts the service that stays down until then.");
    factory.serve(ENGINE, &[]);
    refused(&failed("engine"));
    assert!(!calls(&factory).contains("reset-failed"));
    assert_eq!(factory.ok(&["engine", "start"]), "started the engine\n");
    assert_eq!(factory.ok(&["pending"]), "nothing waits for the owner\n");

    factory.note("Another program holds the store.");
    factory.kill_service(ENGINE);
    let lock = File::open(factory.path("data/factory/workspace/.git/factory.lock")).unwrap();
    lock.lock().unwrap();
    let asked = Instant::now();
    refused(&failed("engine"));
    soon(asked);
    drop(lock);

    factory.note(
        "The store is of a later format. The journal says so, with the command that the owner gives.",
    );
    let store = "data/factory/workspace";
    factory.write(&format!("{store}/format"), "3\n");
    factory.git(store, &["add", "--all"]);
    factory.git(store, &["commit", "--quiet", "--message", "a record"]);
    let start = ["engine", "start"];
    assert_refused(&factory, &start, "engine-unreachable", &failed("engine"));
    let journal = fs::read_to_string(factory.path("factory-engine.log")).unwrap();
    let later = "its format is 3, and this engine reads 1 and 2: ";
    assert!(journal.contains(later), "{journal}");
    let end = format!("{}\n", aside(&factory, store, "old"));
    assert!(journal.ends_with(&end), "{journal}");
    let command = end.split('`').nth(1).unwrap();
    let moved = Command::new("sh").args(["-c", command]).status().unwrap();
    assert!(moved.success());
    assert_eq!(factory.ok(&start), "started the engine\n");
    factory.kill_service(ENGINE);
    calls(&factory);

    factory.note("The service manager of the user cannot be asked.");
    let cannot = |said: &str| format!("the engine does not run and cannot be started: {said}");
    factory.write("systemctl.says", "Failed to connect to bus: no medium\n");
    refused(&cannot(
        "`systemctl --user start --no-block factory-engine.service` ended with exit status: 1 and said: Failed to connect to bus: no medium",
    ));
    let told = "the engine does not run, but its service may start it again: `systemctl --user stop --no-block factory-engine.service` ended with exit status: 1 and said: Failed to connect to bus: no medium";
    assert_refused(&factory, &["engine", "stop"], "client-failed", told);
    let mut lost = Command::new(env!("CARGO_BIN_EXE_factory"));
    factory.apart(&mut lost);
    let lost = lost.arg("pending").env("PATH", factory.path("nowhere"));
    let lost = String::from_utf8(lost.output().unwrap().stderr).unwrap();
    let missing = cannot("`systemctl` cannot be started: No such file or directory (os error 2)");
    assert_eq!(
        lost,
        format!("factory: refused (engine-unreachable): {missing}\n")
    );
}

#[test]
fn a_command_starts_an_engine_whose_service_failed_long_ago() {
    let factory = Factory::without_programs("demand-failed");
    factory.serve(ENGINE, &[]);
    // systemd takes a start again once the time of its limit is over
    put(&factory, ENGINE, "failed");
    assert_eq!(factory.ok(&["pending"]), "nothing waits for the owner\n");
    let called = calls(&factory);
    let starts = asks_failed(ENGINE) + &start_of(ENGINE);
    assert!(
        called.starts_with(&starts) && !called.contains("reset-failed"),
        "{called}"
    );
    assert_eq!(factory.starts(ENGINE), 1);
}

#[test]
fn a_service_manager_that_hangs_ends_the_command_within_its_limit() {
    let factory = Factory::without_programs("demand-hangs");
    factory.serve(ENGINE, &[]);
    // it opens a pipe that nobody writes into
    let says = factory.path("systemctl.says");
    let made = Command::new("mkfifo").arg(says).status().unwrap();
    assert!(made.success());
    let hangs = "the engine does not run and cannot be started: `systemctl --user is-failed factory-engine.service` gave no answer within 30 s";
    assert_refused(&factory, &["pending"], "engine-unreachable", hangs);
}

#[test]
fn a_program_that_never_answers_is_given_up_after_60_seconds() {
    let factory = Factory::without_programs("demand-silent");
    factory.serve_with(ENGINE, "exec sleep 1000\n");
    // not by `run`, which ends a command after the same 60 s
    let mut command = Command::new(env!("CARGO_BIN_EXE_factory"));
    factory.apart(&mut command);
    let asked = Instant::now();
    let output = command.arg("pending").output().unwrap();
    let took = asked.elapsed().as_secs();
    assert!((60..75).contains(&took), "given up after {took} s");
    let told = format!(
        "factory: refused (engine-unreachable): the engine did not become ready within 60 s (no engine at {}: No such file or directory (os error 2)): `journalctl --user -u factory-engine.service` tells what its service does, and `factory engine start` waits for it again\n",
        factory.path("run/factory/engine.sock").display()
    );
    assert_eq!(String::from_utf8(output.stderr).unwrap(), told);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(factory.starts(ENGINE), 1);
}

#[test]
fn a_service_that_systemd_starts_or_ends_itself_gets_no_start() {
    let Some(factory) = installed("demand-busy") else {
        return;
    };
    scene_of(&factory, "w1", 1, PASSED);
    // the program looks twice while the service is in this state
    let looked = |program: &str, state: &str| {
        let holds = put(&factory, program, state);
        calls(&factory);
        let asks = asks_failed(program);
        let called = called_until(&factory, &asks, 2);
        assert_eq!(called.replace(&asks, ""), "", "{state}");
        holds
    };

    factory.note("The engine crashed, and systemd starts it again within a second.");
    factory.kill_service(ENGINE);
    put(&factory, ENGINE, "activating");
    let pending = factory.begin(&["pending"]);
    looked(ENGINE, "activating");
    // the program runs and does not answer yet, or not any more: a start that comes once it has ended counts too
    fs::remove_file(looked(ENGINE, "active")).unwrap();
    let run = pending.finish(&factory);
    assert_eq!(run.status, 0, "{}", run.stderr);

    factory.note("The same with the executor, whose service then ends and has failed.");
    put(&factory, EXECUTOR, "activating");
    factory.ok(&filing("quick", "stand-in", false));
    for state in ["activating", "active", "deactivating"] {
        looked(EXECUTOR, state);
    }
    let state = put(&factory, EXECUTOR, "failed");
    show_work_until(&factory, "w1", &failed("executor"));
    assert_eq!(factory.starts(EXECUTOR), 0);
    fs::remove_file(state).unwrap();
    show_work_until(&factory, "w1", AT_APPROVE);
    assert_eq!(factory.starts(EXECUTOR), 1);
}

#[test]
fn a_program_that_serves_no_more_is_started_again_once_it_has_ended() {
    let factory = Factory::without_programs("demand-again");
    factory.serve(ENGINE, &[]);
    factory.note("The old engine serves no more, and its service still counts as active.");
    let mut old = Command::new("sleep");
    let mut old = old.arg("1000").current_dir(&factory.root).spawn().unwrap();
    let pid = format!("services/{}.pid", factory.unit(ENGINE));
    factory.write(&pid, &format!("{}\n", old.id()));
    let starts = factory.begin(&["engine", "start"]);
    let called = called_until(&factory, &asks_failed(ENGINE), 2);
    assert!(!called.contains(&start_of(ENGINE)), "{called}");
    old.kill().unwrap();
    old.wait().unwrap();
    let run = starts.finish(&factory);
    let told = (run.status, run.stdout.as_str());
    assert_eq!(told, (0, "started the engine\n"), "{}", run.stderr);
    assert_eq!(factory.starts(ENGINE), 1);
}

#[test]
fn a_command_that_meets_the_start_of_the_next_program_connects_again() {
    let factory = Factory::without_programs("demand-next");
    let channel = factory.path("run/factory/executor-control.sock");
    let listener = contracts::bind_private(&channel).unwrap();
    thread::spawn(move || {
        let own = CLIENT.hello(EXECUTOR, env!("CARGO_PKG_VERSION"));
        // the first connection of each command ends with a program that is killed, and the next program takes the rest
        let mut killed = true;
        for stream in listener.incoming() {
            if std::mem::take(&mut killed) {
                continue;
            }
            // a look at the socket says nothing
            let opened = contracts::greet(stream.unwrap(), "factory", &CLIENT, &own);
            let Ok(Some((mut reader, mut writer))) = opened else {
                continue;
            };
            contracts::receive_request(&mut reader).unwrap();
            contracts::write_message(&mut writer, &json!({"ok": {"reply": "done"}})).unwrap();
            killed = true;
        }
    });
    assert_eq!(factory.ok(&["executor", "resume"]), RESUMED);
    let names = ["harness", "program", "codex", "/opt/codex"];
    let named = "set the program of codex to /opt/codex\n";
    assert_eq!(factory.ok(&names), named);
}

#[test]
fn the_owner_starts_either_program_by_hand_also_one_that_failed() {
    let factory = Factory::without_programs("demand-by-hand");
    factory.note("Nothing is installed.");
    assert_eq!(factory.ok(&["executor", "stop"]), NO_EXECUTOR);
    for program in ["engine", "executor"] {
        let told = not_installed(program);
        assert_refused(&factory, &[program, "start"], "not-installed", &told);
    }
    assert!(intent(&factory));
    let told = format!(
        "the stop of the owner has ended, but {}",
        not_installed("executor")
    );
    assert_refused(&factory, &["executor", "resume"], "not-installed", &told);
    assert!(!intent(&factory));
    assert_eq!(calls(&factory), "");

    for (name, program) in [(ENGINE, "engine"), (EXECUTOR, "executor")] {
        factory.serve(name, &[]);
        let started = format!("started the {program}\n");
        assert_eq!(factory.ok(&[program, "start"]), started);
        let called = calls(&factory);
        let reset = format!("--user reset-failed {name}.service\n");
        let starts = reset + &asks_failed(name) + &start_of(name);
        assert!(called.starts_with(&starts), "{called}");
        let again = factory.ok(&[program, "start"]);
        assert_eq!(again, format!("the {program} already runs\n"));
        let again: Value =
            serde_json::from_str(&factory.ok(&[program, "start", "--json"])).unwrap();
        assert_eq!(again, json!({"ok": {"reply": "done"}}));
        assert_eq!(calls(&factory), "");

        factory.note("Its service has failed, and the owner starts it again.");
        factory.kill_service(name);
        let failed = format!("services/{}.failed", factory.unit(name));
        factory.write(&failed, "10\n");
        assert_eq!(factory.ok(&[program, "start"]), started);
        assert_eq!(factory.starts(name), 2);
        calls(&factory);
    }

    factory.note(
        "A start leaves the word of the owner, and a resume ends it and starts the executor.",
    );
    let stop = ["executor", "stop", "--wait"];
    factory.ok(&stop);
    factory.service_ended(EXECUTOR);
    assert_eq!(factory.ok(&["executor", "start"]), "started the executor\n");
    assert!(intent(&factory));
    let stopped = running("running, stopped by the owner");
    assert_eq!(executor_status(&factory), stopped);
    factory.ok(&stop);
    factory.service_ended(EXECUTOR);
    assert_eq!(factory.ok(&["executor", "resume"]), RESUMED);
    assert_eq!(executor_status(&factory), running("running"));
    assert_eq!(factory.starts(EXECUTOR), 4);
    for name in [ENGINE, EXECUTOR] {
        // the log to which the owner is sent where a start fails
        let log = fs::read_to_string(factory.path(&format!("{name}.log"))).unwrap();
        assert!(!log.contains("connection"), "{log}");
    }
}

#[test]
fn a_program_that_is_about_to_end_is_not_started_and_a_waiting_command_starts_none() {
    let Some(factory) = installed("demand-wait-lost") else {
        return;
    };
    let twice = "flow twice\nrounds 1\nsession Build class=standard\nsession Review class=strong\n";
    factory.write("twice.flow", twice);
    factory.ok(&["flow", "add", "twice.flow"]);
    scene_of(&factory, "w1", 1, &held());
    let waits = factory.begin(&filing("twice", "stand-in", true));
    wait_for_file(&factory, "w1/runs");
    calls(&factory);

    assert_eq!(factory.ok(&["executor", "stop"]), DRAINS);
    let start = ["executor", "start"];
    let told = "the executor ends once its sessions have ended, since the owner stopped it: `factory executor resume` takes that stop back and ends no session";
    assert_refused(&factory, &start, "executor-draining", told);
    assert_eq!(factory.ok(&["executor", "resume"]), RESUMED);
    assert_eq!(calls(&factory), "");

    factory.note("The engine stops under a command that waits, and its service is told at once.");
    let stop = ["engine", "stop"];
    factory.write("systemctl.says", "Failed to connect to bus: no medium\n");
    let told = "the engine stops once its sessions have ended, but its service may start it again: `systemctl --user stop --no-block factory-engine.service` ended with exit status: 1 and said: Failed to connect to bus: no medium";
    assert_refused(&factory, &stop, "client-failed", told);
    fs::remove_file(factory.path("systemctl.says")).unwrap();
    calls(&factory);
    assert_eq!(factory.ok(&stop), STOPS);
    assert_eq!(calls(&factory), stop_of("engine"));
    let start = ["engine", "start"];
    let told = "the engine ends once its sessions have ended: `factory engine interrupt` ends them at once, and `factory engine start` starts it again after that";
    assert_refused(&factory, &start, "engine-stopping", told);
    let_go(&factory, "w1");
    let run = waits.finish(&factory);
    assert_eq!(run.status, 1, "{}{}", run.stdout, run.stderr);
    let lost = "factory: refused (wait-lost): lost the engine while waiting (";
    assert!(run.stderr.starts_with(lost), "{}", run.stderr);
    factory.service_ended(ENGINE);
    assert_eq!(calls(&factory), "");
    assert_eq!(factory.starts(ENGINE), 1);
}

#[test]
fn ctrl_c_while_the_service_is_told_of_the_stop_ends_the_waiting_alone() {
    let Some(factory) = installed("demand-ctrl-c") else {
        return;
    };
    file_held(&factory, "w1");
    factory.note("The service manager has much to do, and Ctrl-C comes before it answers.");
    let busy = File::create(factory.path("busy")).unwrap();
    busy.lock().unwrap();
    // `exec`, since the real one keeps the signals blocked that it inherits, and a shell that runs a program does not
    let answers = "echo \"$*\" >> systemctl.log\nexec flock busy true";
    program(&factory, "systemctl", answers);
    let forms = [
        (&["engine", "stop", "--wait"][..], 130, "wait-interrupted"),
        (
            &["engine", "stop", "--wait", "--json"],
            130,
            "wait-interrupted",
        ),
        (&["engine", "stop"], 0, STOPS),
    ];
    let stops = forms.map(|(words, status, says)| (factory.begin(words), status, says));
    called_until(&factory, &stop_of("engine"), stops.len());
    for (stop, _, _) in &stops {
        stop.takes_ctrl_c();
        stop.interrupt();
    }
    busy.unlock().unwrap();
    for (stop, status, says) in stops {
        let run = stop.finish(&factory);
        let told = run.stdout + &run.stderr;
        assert_eq!(run.status, status, "{told}");
        assert!(told.contains(says), "{told}");
    }
}

#[test]
fn a_work_with_no_executor_starts_it_once_and_never_shows_that_it_waits_for_one() {
    let Some(factory) = installed("demand-executor") else {
        return;
    };
    scene_of(&factory, "w1", 1, PASSED);
    scene_of(&factory, "w2", 1, PASSED);
    factory.note("No executor runs, and two works need one at once.");
    // the program comes up only once both works wait for it
    let service = format!("services/{}", factory.unit(EXECUTOR));
    let program = fs::read_to_string(factory.path(&service)).unwrap();
    let held = "until [ -e go ]; do sleep 0.02; done\nexec ";
    factory.write(&service, &program.replacen("exec ", held, 1));
    let both = [(); 2].map(|()| factory.begin(&filing("quick", "stand-in", true)));
    for work in ["w1", "w2"] {
        show_work_until(&factory, work, "status: running Build\n");
    }
    // the one that starts it asks each second, so the other has met the absent executor for a second at least
    let asks = asks_failed(EXECUTOR);
    let before = called_until(&factory, &asks, 0).matches(&asks).count();
    called_until(&factory, &asks, before + 2);
    factory.write("go", "");
    for work in both {
        // one that waited for an executor would have ended the command with 12
        let run = work.finish(&factory);
        assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    }
    assert_eq!(factory.starts(EXECUTOR), 1);
    let called = calls(&factory);
    assert!(called.starts_with(&asks_failed(EXECUTOR)), "{called}");
    assert_eq!(called.matches(&start_of(EXECUTOR)).count(), 1, "{called}");
    assert!(!called.contains("reset-failed"), "{called}");
}

#[test]
fn a_look_at_unfinished_files_and_a_cleanup_start_an_executor_that_is_gone_too() {
    let Some(factory) = installed("demand-orders") else {
        return;
    };
    let half = "echo half > \"$folder/steps/half.md\"\nkill -KILL $$\n";
    scene_of(&factory, "w1", 1, half);
    // by hand, since an engine that started it itself does so again only after 30 seconds
    factory.ok(&["executor", "start"]);
    factory.exits(11, &filing("quick", "stand-in", true));

    factory.kill_service(EXECUTOR);
    let read_half = ["work", "read", "w1", "steps/half.md", "--unfinished"];
    assert_eq!(factory.ok(&read_half), "half\n");
    assert_eq!(factory.starts(EXECUTOR), 2);

    factory.note("The next engine has started no executor yet.");
    factory.ok(&["engine", "stop", "--wait"]);
    factory.service_ended(ENGINE);
    factory.kill_service(EXECUTOR);
    let ended = factory.ok(&["work", "end", "--wait", "w1"]);
    assert!(!ended.contains("cleanup left"), "{ended}");
    assert_eq!(factory.starts(EXECUTOR), 3);
    assert!(!factory.path("state/factory/works/w1").exists());
}

#[test]
fn the_look_for_what_is_newer_after_a_restore_starts_the_executor_unless_the_owner_stopped_it() {
    let Some(factory) = installed("demand-newer") else {
        return;
    };
    let ended = |program: &str| {
        factory.ok(&[program, "stop", "--wait"]);
        factory.service_ended(&format!("factory-{program}"));
    };
    // the look asks the hosting too, which this machine has no login of
    program(&factory, "gh", "exit 1");
    factory.ok(&["backup", "copy.tar"]);
    scene_of(&factory, "w1", 1, PASSED);
    factory.exits(10, &filing("quick", "stand-in", true));

    factory.note("Both programs are gone, and the owner restores the backup, which holds no work that needs an executor.");
    ended("engine");
    factory.kill_service(EXECUTOR);
    factory.ok(&["restore", "copy.tar"]);
    factory.ok(&["pending"]);
    let holds =
        "finding: the executor holds files of w1, a work the restored store does not know\n";
    status_until(&factory, |status| status.contains(holds));
    assert_eq!(factory.starts(EXECUTOR), 2);

    factory.note("The owner stops both, and the next engine looks again.");
    ended("engine");
    ended("executor");
    factory.ok(&["pending"]);
    let stopped = contracts::no_new_work(contracts::EXECUTOR_STOPPED).description;
    let unknown = format!("finding: what the executor holds is not known: {stopped}\n");
    status_until(&factory, |status| status.contains(&unknown));
    assert_eq!(factory.starts(EXECUTOR), 2);
}

#[test]
fn an_executor_that_the_owner_stopped_or_that_failed_is_not_started_and_the_work_says_why() {
    let Some(factory) = installed("demand-blocked") else {
        return;
    };
    scene_of(&factory, "w1", 1, PASSED);
    factory.note("The owner stopped the executor.");
    assert_eq!(factory.ok(&["executor", "stop"]), NO_EXECUTOR);
    let show = factory.exits(12, &filing("quick", "stand-in", true));
    assert!(show.contains(OWNER_STOPPED), "{show}");
    assert_eq!(calls(&factory), stop_of("executor"));

    factory.note("The word of the owner has ended, and the service has failed with the status 10.");
    let failure = format!("services/{}.failed", factory.unit(EXECUTOR));
    factory.write(&failure, "10\n");
    contracts::end_stop_intent(&factory.path("state/factory")).unwrap();
    let waits = format!(
        "status: waiting for an executor at Build: {}\n",
        failed("executor")
    );
    show_work_until(&factory, "w1", &waits);
    let called = calls(&factory);
    let asked = called.replace(&asks_failed(EXECUTOR), "");
    assert!(called != asked && asked.is_empty(), "{called}");
    assert_eq!(factory.starts(EXECUTOR), 0);

    factory.note("The owner starts it, and the work walks on by itself.");
    assert_eq!(factory.ok(&["executor", "start"]), "started the executor\n");
    show_work_until(&factory, "w1", AT_APPROVE);
}

#[test]
fn an_executor_that_never_comes_up_is_started_every_30_seconds_and_holds_no_stop_and_no_interrupt()
{
    let Some(factory) = installed("demand-never") else {
        return;
    };
    let start = start_of(EXECUTOR);
    let started_again = |times: usize| {
        called_until(&factory, &start, times);
        Instant::now()
    };
    let soon = |asked: Instant| {
        let took = asked.elapsed();
        assert!(took < Duration::from_secs(5), "returned after {took:?}");
    };
    // the first one ends at once, and the second one runs and answers nobody
    let program = "[ -e ended ] && exec sleep 1000\ntouch ended\n";
    factory.serve_with(EXECUTOR, program);
    factory.ok(&filing("quick", "stand-in", false));
    let first = started_again(1);
    let runs = "status: running Build\n";
    show_work_until(&factory, "w1", runs);

    factory.note(
        "The owner interrupts the step while it waits, which comes back and starts nothing again.",
    );
    let asked = Instant::now();
    assert_eq!(factory.ok(&INTERRUPT), NO_SESSION);
    soon(asked);
    show_work_until(&factory, "w1", runs);
    let apart = started_again(2) - first;
    assert!(apart > Duration::from_secs(29), "again after {apart:?}");

    factory.note("The engine stops while the step waits, and starts no executor any more.");
    let asked = Instant::now();
    factory.ok(&["engine", "stop", "--wait"]);
    soon(asked);
    factory.service_ended(ENGINE);
    assert_eq!(calls(&factory).matches(&start).count(), 2);
    assert_eq!(factory.starts(EXECUTOR), 2);

    factory.note("The owner stops the executor too, which answers nobody yet.");
    assert!(factory.served(EXECUTOR).is_some());
    let stop = ["executor", "stop", "--wait"];
    assert_eq!(factory.ok(&stop), NO_EXECUTOR);
    assert!(factory.served(EXECUTOR).is_none());
}

#[test]
fn the_files_of_a_work_that_ended_without_an_executor_go_once_one_runs() {
    let Some(factory) = installed("demand-cleanup") else {
        return;
    };
    scene_of(&factory, "w1", 1, PASSED);
    factory.exits(10, &filing("quick", "stand-in", true));
    let files = factory.path("state/factory/works/w1");
    assert!(files.exists());

    factory.note("The owner stops the executor and ends the work.");
    factory.ok(&["executor", "stop", "--wait"]);
    factory.service_ended(EXECUTOR);
    calls(&factory);
    let ended = factory.ok(&["work", "end", "--wait", "w1"]);
    let stopped = contracts::no_new_work(contracts::EXECUTOR_STOPPED).description;
    assert!(ended.contains(&format!("{LEFT}{stopped}\n")), "{ended}");
    assert!(files.exists());

    factory.note("The next engine knows of them too, and starts no executor for them alone.");
    factory.ok(&["engine", "stop", "--wait"]);
    factory.service_ended(ENGINE);
    contracts::end_stop_intent(&factory.path("state/factory")).unwrap();
    let show = factory.ok(&["work", "show", "w1"]);
    assert!(show.contains(LEFT), "{show}");
    thread::sleep(Duration::from_millis(1500));
    let called = calls(&factory);
    assert!(!called.contains(EXECUTOR), "{called}");

    factory.note("The owner starts the executor.");
    factory.ok(&["executor", "start"]);
    let gone = (0..500).any(|_| {
        thread::sleep(Duration::from_millis(20));
        !factory.ok(&["work", "show", "w1"]).contains("cleanup left")
    });
    assert!(gone, "{}", factory.ok(&["work", "show", "w1"]));
    assert!(!files.exists());
    let recorded = factory.changes();
    let cleanups = recorded
        .lines()
        .filter(|line| line.contains("work-cleaned-up"));
    assert_eq!(cleanups.count(), 2, "{recorded}");
}
