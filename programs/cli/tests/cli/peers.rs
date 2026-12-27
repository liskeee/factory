use std::fs::{self, File, Permissions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use contracts::CLIENT;
use serde_json::{Value, json};

use crate::executor::{origin, show_until};
use crate::instances::{ended, refusal};
use crate::session_limit::{filing, set_up};
use crate::support::Factory;

const PROGRAMS: [&str; 2] = ["factory-engine", "factory-executor"];

// the failure that a command of the owner prints for a program
fn refused(factory: &Factory, command: &str) -> Value {
    let told = factory.exits(1, &[command, "--json"]);
    serde_json::from_str::<Value>(&told).unwrap()["refused"].take()
}

fn hangs(peer: &str, channel: &Path, process: i32) -> String {
    format!(
        "the {peer} at {} does not answer: process {process} gave no greeting within 10 s",
        channel.display()
    )
}

#[test]
fn an_engine_that_hangs_is_told_by_its_process_and_keeps_its_socket_from_another_one() {
    let Some(mut factory) = Factory::start_processes("peers-engine-hangs") else {
        return;
    };
    let channel = factory.path("run/factory/engine.sock");

    factory.note("The engine hangs, and a command of the owner says so after 10 seconds.");
    let engine = factory.freeze("factory-engine");
    let asked = Instant::now();
    let stop = factory.begin(&["engine", "stop", "--json"]);
    let told = json!({"code": "engine-unreachable", "description": hangs("engine", &channel, engine),
        "retry_safe": true, "problems": []});
    assert_eq!(refused(&factory, "pending"), told);
    // it is there, so a stop does not say that it is not running
    let stop = stop.finish(&factory);
    assert_eq!(
        serde_json::from_str::<Value>(&stop.stdout).unwrap(),
        json!({"refused": told})
    );
    assert_eq!(stop.status, 1);
    let took = asked.elapsed();
    assert!(took >= Duration::from_secs(10), "given up after {took:?}");

    factory.note("An engine with another store does not start over it.");
    let mut other = factory.program("factory-engine");
    other.env("XDG_DATA_HOME", factory.path("other"));
    let (status, told, _) = ended(&factory, &mut other);
    let serves = format!("process {engine} already serves {}", channel.display());
    assert_eq!(told, refusal("factory-engine", &serves));
    assert_eq!(status, Some(1));

    factory.note("The engine goes on where it stood.");
    factory.thaw("factory-engine");
    assert_eq!(factory.ok(&["pending"]), "nothing waits for the owner\n");
}

#[test]
fn a_work_waits_for_an_executor_that_hangs_and_walks_on_once_it_answers_again() {
    let Some(mut factory) = Factory::start_processes("peers-executor-hangs") else {
        return;
    };
    origin(&factory, "api", "alert.rs");
    set_up(&factory);
    factory.write(
        "scenes/1.sh",
        r#"printf '{"verdict":"passed"}' > "$result""#,
    );

    factory.note("The executor hangs, and the work that needs it waits and says why.");
    let executor = factory.freeze("factory-executor");
    let filed = factory.exits(12, &filing("quick", "stand-in", true));
    let channel = factory.path("run/factory/executor.sock");
    let waits = format!(
        "status: waiting for an executor at Build: {}\nrounds used: ",
        hangs("executor", &channel, executor)
    );
    assert!(filed.contains(&waits), "{filed}");

    factory.note("The list of the harnesses, which shows nothing that the executor knows, does not wait for it.");
    let asked = Instant::now();
    factory.ok(&["harness", "list"]);
    let took = asked.elapsed();
    assert!(took < Duration::from_secs(10), "the list took {took:?}");

    factory.note("The readiness check says the same, and the list in JSON asks the executor once and not for each harness. An executor with another state does not start over it.");
    let control = factory.path("run/factory/executor-control.sock");
    let asked = Instant::now();
    let listing = factory.begin(&["harness", "list", "--json"]);
    let failure = refused(&factory, "check");
    assert_eq!(failure["code"], "executor-unreachable");
    let told = hangs("executor", &control, executor);
    assert_eq!(failure["description"], told);
    let listed = listing.finish(&factory);
    assert_eq!(listed.status, 0, "{}", listed.stderr);
    let took = asked.elapsed();
    assert!(took < Duration::from_secs(20), "the list took {took:?}");
    let mut other = factory.program("factory-executor");
    other.env("XDG_STATE_HOME", factory.path("other"));
    let (status, told, _) = ended(&factory, &mut other);
    let serves = format!("process {executor} already serves {}", control.display());
    assert_eq!(told, refusal("factory-executor", &serves));
    assert_eq!(status, Some(1));

    factory.note("The executor goes on, and so does the work, with no command of the owner.");
    factory.thaw("factory-executor");
    let show = show_until(
        &factory,
        "status: waiting for the owner's consent at Approve\n",
    );
    // no try before it started a session, so this one is no fresh start
    assert!(
        show.contains("  Build visit 1: passed") && show.contains("; session standard, first, "),
        "{show}"
    );
    assert!(!show.contains("a session did not finish"), "{show}");
}

// Whether the engine greets a client. It does not where nobody takes the connection or where it closes with no word, as
// while an engine is killed. Anything else, as a path with no socket, fails the scenario.
fn greeted(channel: &Path) -> bool {
    let own = CLIENT.hello("factory", env!("CARGO_PKG_VERSION"));
    let Err(failure) = contracts::connect(channel, "engine", &CLIENT, &own) else {
        return true;
    };
    let told = &failure.description;
    assert!(
        told.contains(": Connection refused (os") || told.contains(" gave no greeting: "),
        "{failure:?}"
    );
    false
}

#[test]
fn a_client_finds_the_socket_at_its_path_while_the_engine_is_killed_and_starts_again() {
    let Some(mut factory) = Factory::start_processes("peers-engine-restarts") else {
        return;
    };
    let channel = factory.path("run/factory/engine.sock");
    let over = AtomicBool::new(false);
    thread::scope(|scope| {
        let client = scope.spawn(|| {
            // an engine that does not start again fails the scenario, and this thread then ends by itself
            let started = Instant::now();
            while !over.load(Ordering::SeqCst) && started.elapsed() < Duration::from_secs(60) {
                greeted(&channel);
            }
        });
        for _ in 0..10 {
            factory.kill("factory-engine");
            factory.start_again("factory-engine");
        }
        over.store(true, Ordering::SeqCst);
        client.join().unwrap();
    });
    assert!(greeted(&channel), "the last engine does not greet");
}

#[test]
fn no_program_uses_a_channel_directory_that_is_open_to_other_users_nor_changes_it() {
    let Some(mut factory) = Factory::start_processes("peers-open-directory") else {
        return;
    };
    let directory = factory.path("run/factory");
    let open = |mode| fs::set_permissions(&directory, Permissions::from_mode(mode)).unwrap();
    let reason = format!(
        "the channel directory {} is open to other users: its mode is 0755 and not 0700",
        directory.display()
    );

    factory
        .note("The owner opened the channel directory to others, and no command goes through it.");
    open(0o755);
    for command in ["pending", "check"] {
        assert_eq!(
            refused(&factory, command),
            json!({"code": "foreign-peer", "description": reason, "retry_safe": false, "problems": []})
        );
    }

    factory.note("Neither program starts on it.");
    for program in PROGRAMS {
        factory.kill(program);
        let (status, told, _) = ended(&factory, &mut factory.program(program));
        assert_eq!(told, refusal(program, &reason));
        assert_eq!(status, Some(1));
    }
    let mode = fs::metadata(&directory).unwrap().permissions().mode();
    assert_eq!(mode & 0o7777, 0o755);

    factory.note("The owner closes it again.");
    open(0o700);
    for program in PROGRAMS {
        factory.start_again(program);
    }
    factory.ok(&["pending"]);
}

#[test]
fn a_program_that_cannot_use_its_directory_publishes_no_socket() {
    let factory = Factory::without_programs("peers-not-ready");
    // the engine reads the log of its store as the last thing before it is ready, and cannot read this one
    let store = "data/factory/workspace";
    fs::create_dir_all(factory.path(store)).unwrap();
    factory.git(store, &["init", "--quiet", "--initial-branch=main"]);
    factory.write(&format!("{store}/events.jsonl"), "no event\n");
    factory.git(store, &["add", "--all"]);
    factory.git(store, &["commit", "--quiet", "--message", "a record"]);
    // another executor owns the state
    fs::create_dir_all(factory.path("state/factory")).unwrap();
    let owned = File::create(factory.path("state/factory/executor.lock")).unwrap();
    owned.lock().unwrap();
    for program in PROGRAMS {
        let (status, told, _) = ended(&factory, &mut factory.program(program));
        assert_eq!(status, Some(1), "{told}");
        let published = factory.path("run").exists();
        assert!(!published, "{program} published its socket: {told}");
    }
    // the end of every scenario reads the log of its store, and this one is broken on purpose
    fs::remove_dir_all(factory.path(store)).unwrap();
}

// what a program answers to the first line of a connection to one of its sockets
fn answer(factory: &Factory, socket: &str, line: &str) -> Value {
    let channel = factory.path(&format!("run/factory/{socket}.sock"));
    let mut stream = UnixStream::connect(channel).unwrap();
    writeln!(stream, "{line}").unwrap();
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer).unwrap();
    serde_json::from_str(&answer).unwrap_or_else(|_| panic!("{socket} answered {answer:?}"))
}

#[test]
fn each_socket_greets_the_component_it_expects_and_refuses_any_other_first_line_in_words() {
    let Some(factory) = Factory::start_processes("peers-greetings") else {
        return;
    };
    let version = env!("CARGO_PKG_VERSION");
    let requires = ">=0.3.0 <1.0.0";
    for (socket, own, peer, contract, major) in [
        ("engine", "factory-engine", "factory", "client", 23),
        (
            "executor",
            "factory-executor",
            "factory-engine",
            "machine",
            20,
        ),
        (
            "executor-control",
            "factory-executor",
            "factory",
            "client",
            23,
        ),
    ] {
        factory.note(&format!(
            "The socket {socket}: a right hello, and hellos of another component, version and form."
        ));
        let hello = json!({"component": peer, "version": version, "requires": requires,
            "protocol": {"major": major, "min": 0, "max": 0}, "capabilities": []});
        let answered = |field: &str, value: Value| {
            let mut hello = hello.clone();
            hello[field] = value;
            answer(&factory, socket, &hello.to_string())
        };
        let refused = |code: &str, description: String, problems: Value| {
            json!({"refused": {"code": code, "description": description,
                "retry_safe": code != "foreign-peer", "problems": problems,
                "component": own, "version": version,
                "protocol": {"major": major, "min": 0, "max": 0}}})
        };
        let incompatible = |description| refused("protocol-incompatible", description, json!([]));

        assert_eq!(
            answered("capabilities", json!(["one it does not know"])),
            json!({"welcome": {"component": own, "version": version, "requires": requires,
                "protocol": {"major": major, "minor": 0}, "capabilities": []}})
        );
        assert_eq!(
            answered("component", json!("factory-ui")),
            refused(
                "foreign-peer",
                format!("the peer on the local channel is factory-ui and not {peer}"),
                json!([])
            )
        );
        let speaks = format!("{own} {version} speaks the {contract} contract {major}.0..{major}.0");
        assert_eq!(
            answered("protocol", json!({"major": 900, "min": 0, "max": 1})),
            incompatible(format!("{speaks}, {peer} {version} asked for 900.0..900.1"))
        );
        assert_eq!(
            answered("version", json!("0.2.9")),
            incompatible(format!(
                "{own} {version} works with {peer} {requires} and not with 0.2.9"
            ))
        );
        assert_eq!(
            answered("requires", json!(">=0.4.0 <1.0.0")),
            incompatible(format!(
                "{peer} {version} works with {own} >=0.4.0 <1.0.0 and not with {version}"
            ))
        );

        // the hello of a build of stage 2, and a line that is no hello
        let unread = format!("{speaks} and cannot read the hello of its peer: invalid message: ");
        let old = r#"{"component":"factory","version":"0.2.0","protocol":{"min":22,"max":22}}"#;
        let missing = |field: &str| json!({"code": "missing-field", "field": field, "description": "the field is required"});
        assert_eq!(
            answer(&factory, socket, old),
            refused(
                "protocol-incompatible",
                format!(
                    "{unread}`requires`: the field is required; `capabilities`: the field is required; `protocol/major`: the field is required"
                ),
                json!([
                    missing("requires"),
                    missing("capabilities"),
                    missing("protocol/major")
                ])
            )
        );
        let fault = "expected ident at line 1 column 2";
        assert_eq!(
            answer(&factory, socket, "no hello"),
            refused(
                "protocol-incompatible",
                format!("{unread}{fault}"),
                json!([{"code": "invalid-value", "field": null, "description": fault}])
            )
        );
    }
}
