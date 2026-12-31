use std::fs::{self, File, Permissions};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use contracts::{CLIENT, Failure, Response};
use serde_json::{Value, json};

use crate::executor::{origin, show_until};
use crate::instances::{ended, refusal};
use crate::receipts::kept;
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
        "retry_safe": true, "problems": [], "identity": null, "state": null});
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

    factory.note("The list of the harnesses does not wait for it, also not in JSON with the location of each program.");
    let asked = Instant::now();
    factory.ok(&["harness", "list"]);
    factory.ok(&["harness", "list", "--json"]);
    let took = asked.elapsed();
    assert!(took < Duration::from_secs(10), "the list took {took:?}");

    factory.note("The readiness check says the same, and an executor with another state does not start over it.");
    let control = factory.path("run/factory/executor-control.sock");
    let failure = refused(&factory, "check");
    assert_eq!(failure["code"], "executor-unreachable");
    let told = hangs("executor", &control, executor);
    assert_eq!(failure["description"], told);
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
            json!({"code": "foreign-peer", "description": reason, "retry_safe": false,
                "problems": [], "identity": null, "state": null})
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
    factory.write(&format!("{store}/format"), "1\n");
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
    answers(factory, socket, &format!("{line}\n")).remove(0)
}

// all that a program answers on a connection to one of its sockets, on which nothing comes after this text
pub fn answers(factory: &Factory, socket: &str, text: &str) -> Vec<Value> {
    let channel = factory.path(&format!("run/factory/{socket}.sock"));
    let mut stream = UnixStream::connect(channel).unwrap();
    let limit = Some(Duration::from_secs(10));
    stream.set_write_timeout(limit).unwrap();
    // a program that refuses a text takes no more of it, and one that neither takes it nor says so runs into the limit
    if let Err(error) = stream.write_all(text.as_bytes()) {
        assert_eq!(error.kind(), ErrorKind::BrokenPipe, "{socket}: {error}");
    }
    stream.shutdown(Shutdown::Write).unwrap();
    // where a part of the text was not taken, the connection ends with an error behind the answers
    let lines = BufReader::new(stream).lines().map_while(Result::ok);
    let answers = lines.map(|line| {
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("{socket} answered {line:?}"))
    });
    answers.collect()
}

#[test]
fn each_socket_greets_the_component_it_expects_and_refuses_any_other_first_line_in_words() {
    let Some(factory) = Factory::start_processes("peers-greetings") else {
        return;
    };
    let version = env!("CARGO_PKG_VERSION");
    let requires = ">=0.4.0 <1.0.0";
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
            "protocol": {"major": major, "min": 1, "max": 1}, "capabilities": []});
        let answered = |field: &str, value: Value| {
            let mut hello = hello.clone();
            hello[field] = value;
            answer(&factory, socket, &hello.to_string())
        };
        let refused = |code: &str, description: String, problems: Value| {
            json!({"refused": {"code": code, "description": description,
                "retry_safe": code != "foreign-peer", "problems": problems,
                "component": own, "version": version,
                "protocol": {"major": major, "min": 1, "max": 1}}})
        };
        let incompatible = |description| refused("protocol-incompatible", description, json!([]));

        assert_eq!(
            answered("capabilities", json!(["one it does not know"])),
            json!({"welcome": {"component": own, "version": version, "requires": requires,
                "protocol": {"major": major, "minor": 1}, "capabilities": []}})
        );
        assert_eq!(
            answered("component", json!("factory-ui")),
            refused(
                "foreign-peer",
                format!("the peer on the local channel is factory-ui and not {peer}"),
                json!([])
            )
        );
        let speaks = format!("{own} {version} speaks the {contract} contract {major}.1..{major}.1");
        assert_eq!(
            answered("protocol", json!({"major": 900, "min": 0, "max": 1})),
            incompatible(format!("{speaks}, {peer} {version} asked for 900.0..900.1"))
        );
        // the factory of stage 3, by its contract and by its package
        assert_eq!(
            answered("protocol", json!({"major": major, "min": 0, "max": 0})),
            incompatible(format!(
                "{speaks}, {peer} {version} asked for {major}.0..{major}.0"
            ))
        );
        assert_eq!(
            answered("version", json!("0.3.0")),
            incompatible(format!(
                "{own} {version} works with {peer} {requires} and not with 0.3.0"
            ))
        );
        assert_eq!(
            answered("requires", json!(">=0.5.0 <1.0.0")),
            incompatible(format!(
                "{peer} {version} works with {own} >=0.5.0 <1.0.0 and not with {version}"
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
                json!([{"code": "invalid-value", "description": fault}])
            )
        );
    }
}

#[test]
fn a_request_that_cannot_be_read_is_refused_with_all_its_faults_at_both_sockets_that_take_one() {
    let Some(factory) = Factory::start_processes("peers-requests") else {
        return;
    };
    set_up(&factory);
    let hello = CLIENT.hello("factory", env!("CARGO_PKG_VERSION"));
    let hello = serde_json::to_string(&hello).unwrap();
    // the refusal of the lines of a request, with its faults in the order of the alphabet
    let refused = |socket: &str, lines: &str| {
        let mut answers = answers(&factory, socket, &format!("{hello}\n{lines}"));
        assert_eq!(answers.len(), 2, "{answers:?}");
        let mut failure = answers[1]["refused"].take();
        assert_eq!(failure["code"], "invalid-request", "{failure}");
        assert_eq!(failure["retry_safe"], true);
        let problems = failure["problems"].as_array_mut().unwrap();
        problems.sort_by_key(|problem| problem["code"].to_string());
        failure
    };
    let problem = |code: &str, field: Option<&str>, told: &str| match field {
        Some(field) => json!({"code": code, "field": field, "description": told}),
        None => json!({"code": code, "description": told}),
    };
    for socket in ["engine", "executor-control"] {
        factory.note(&format!(
            "The socket {socket}: a request with three faults, one of no kind and lines that are none."
        ));
        let three = r#"{"request":{"command":"name-harness-program","harness":5,"force":true}}"#;
        assert_eq!(
            refused(socket, &format!("{three}\n"))["problems"],
            json!([
                problem(
                    "invalid-value",
                    Some("request/harness"),
                    r#"the value is not of type "string""#
                ),
                problem(
                    "missing-field",
                    Some("request/path"),
                    "the field is required"
                ),
                problem(
                    "unknown-field",
                    Some("request/force"),
                    "there is no such field"
                ),
            ])
        );
        let kind = "it names no kind of this message";
        for (lines, fault) in [
            (
                "{\"request\":{\"command\":\"delete-work\"}}\n",
                problem("invalid-value", Some("request/command"), kind),
            ),
            (
                "no request\n",
                problem("invalid-value", None, "expected ident at line 1 column 2"),
            ),
        ] {
            let failure = refused(socket, lines);
            assert_eq!(failure["problems"], json!([fault]));
        }
        let failure = refused(socket, "{\"request\":{\"command\":\"check-readiness\"}}");
        assert_eq!(failure["description"], "the peer closed the channel");
        assert_eq!(failure["problems"], json!([]));

        factory.note("A refusal and a content that are both larger than what the socket holds.");
        let files = vec![json!({}); 1000];
        let request = json!({"command": "add-skill", "skill": "review", "files": files});
        let request = json!({"request": request});
        let content = json!({"content": "A".repeat(4_000_000)});
        let failure = refused(socket, &format!("{request}\n{content}\n"));
        assert_eq!(failure["problems"].as_array().unwrap().len(), 2000);
    }

    factory.note("A filing whose files do not come as it says is refused as a whole.");
    let filing = |first: usize| {
        let files = json!([{"path": "a.txt", "bytes": first}, {"path": "b.txt", "bytes": 2}]);
        let request = json!({"command": "file-work", "project": "bookshop", "flow": "quick",
            "harness": "stand-in", "repositories": [], "request": "Draw it.", "attachments": files});
        let request = json!({"identity": "9f2c4e0b7a6d4c1e8f3a5b2d7c9e0f1a",
            "sent_at": "2026-12-01T10:15:00Z", "request": request});
        format!("{request}\n{{\"content\":\"YQ==\"}}\n")
    };
    let second = "{\"content\":\"YmI=\"}\n";
    for (lines, at, told) in [
        (
            filing(2) + second,
            0,
            "the content of `a.txt`: its length in bytes is 1 and not 2",
        ),
        (
            filing(1),
            1,
            "the content of `b.txt`: the peer closed the channel",
        ),
    ] {
        let place = format!("request/attachments/{at}");
        assert_eq!(
            refused("engine", &lines)["problems"],
            json!([problem("invalid-value", Some(&place), told)])
        );
    }
    assert_eq!(factory.ok(&["work", "list", "--all"]), "");
    let filed = answers(
        &factory,
        "engine",
        &format!("{hello}\n{}{second}", filing(1)),
    );
    assert_eq!(filed[1]["ok"]["reply"], "work-filed", "{filed:?}");
    let read = |name: &str| {
        let path = format!("factory/attachments/request/{name}");
        factory.ok(&["work", "read", "w1", &path])
    };
    assert_eq!([read("a.txt"), read("b.txt")], ["a", "bb"]);
}

#[test]
fn a_command_tells_why_it_was_refused_also_where_its_files_were_still_on_their_way() {
    let factory = Factory::without_programs("peers-early-refusal");
    let large = File::create(factory.path("large.bin")).unwrap();
    large.set_len(contracts::FILE_LIMIT).unwrap();
    let channel = factory.path("run/factory/engine.sock");
    let listener = contracts::bind_private(&channel).unwrap();
    let own = CLIENT.hello("factory-engine", env!("CARGO_PKG_VERSION"));
    // an engine that reads the first line of a request, and then closes the connection with an answer or with none
    let told = |answer: Option<Response>| {
        thread::scope(|scope| {
            scope.spawn(|| {
                loop {
                    let (stream, _) = listener.accept().unwrap();
                    let opened = contracts::greet(stream, "factory", &CLIENT, &own);
                    let Ok(Some((mut reader, mut writer))) = opened else {
                        return;
                    };
                    reader.read_line(&mut String::new()).unwrap();
                    if let Some(answer) = &answer {
                        contracts::write_message(&mut writer, answer).unwrap();
                    }
                }
            });
            let remark = ["work", "remark", "w1", "See it.", "--attach", "large.bin"];
            let run = factory.run(&remark);
            // a connection with no hello ends the engine, also where the command never came to it
            let _ = UnixStream::connect(&channel);
            assert_eq!(run.status, 1);
            run.stderr
        })
    };
    factory.note("The engine refuses the first line while 27 MB are on their way.");
    let failure = Failure {
        code: "invalid-request".into(),
        description: "one fault".into(),
        retry_safe: true,
        problems: Vec::new(),
    };
    let refusal = told(Some(Response::Refused(failure.into())));
    assert_eq!(refusal, "factory: refused (invalid-request): one fault\n");
    assert_eq!(kept(&factory), [""; 0]);
    factory.note("It goes with no word, and without the rest it carried nothing out.");
    let lost = told(None);
    assert!(
        lost.starts_with("factory: refused (connection-lost): the content of `large.bin`: ")
            && lost.ends_with("; the request did not go out whole, so nothing was carried out\n"),
        "{lost}"
    );
    assert_eq!(kept(&factory), [""; 0]);
}

#[test]
fn a_reply_that_breaks_the_document_is_a_lost_connection_and_a_view_may_be_asked_for_again() {
    let factory = Factory::without_programs("peers-broken-reply");
    let engine = ("factory-engine", "engine");
    let executor = ("factory-executor", "executor-control");
    // the failure of a command whose program, played here, takes the request and answers with these lines
    let told = |(program, socket): (&str, &str), command: &[&str], lines: &str| {
        let channel = factory.path(&format!("run/factory/{socket}.sock"));
        let listener = contracts::bind_private(&channel).unwrap();
        let own = CLIENT.hello(program, env!("CARGO_PKG_VERSION"));
        let run = thread::scope(|scope| {
            scope.spawn(|| {
                let (stream, _) = listener.accept().unwrap();
                let opened = contracts::greet(stream, "factory", &CLIENT, &own);
                let Ok(Some((mut reader, mut writer))) = opened else {
                    return;
                };
                contracts::receive_request(&mut reader).unwrap();
                writer.write_all(lines.as_bytes()).unwrap();
            });
            let run = factory.run(&[command, &["--json"]].concat());
            // a connection with no hello ends the program, also where the command never came to it
            let _ = UnixStream::connect(&channel);
            run
        });
        // a program that another scenario starts in this moment may hold the closed listener a little longer
        fs::remove_file(&channel).unwrap();
        assert_eq!(run.status, 1, "{command:?}: {}{}", run.stdout, run.stderr);
        serde_json::from_str::<Value>(&run.stdout).unwrap()["refused"].take()
    };
    let lost = |description: &str, retry_safe: bool| {
        json!({"code": "connection-lost", "description": description, "retry_safe": retry_safe,
            "problems": [], "identity": null, "state": null})
    };
    let status = json!({"state": "stopped", "step": "Build", "stop": "tired", "commands": []});
    let line = json!({"work": "w1", "project": "bookshop", "flow": "one", "harness": "stand-in",
        "status": status});
    let works = format!("{}\n", json!({"ok": {"reply": "works", "works": [line]}}));
    let failure = told(engine, &["work", "list"], &works);
    let place = "`ok/works/0/status/reason`";
    let faults = failure["description"].as_str().unwrap();
    assert_eq!(failure, lost(faults, true));
    let mut faults: Vec<_> = faults
        .strip_prefix("invalid message: ")
        .unwrap()
        .split("; ")
        .collect();
    faults.sort();
    assert_eq!(faults[0], format!("{place}: the field is required"));
    let word = "`ok/works/0/status/stop`: the value is not one of \"round-limit\", ";
    assert!(
        faults[1].starts_with(word) && !faults[1].contains("tired"),
        "{faults:?}"
    );

    assert_eq!(
        told(engine, &["pending"], ""),
        lost("the peer closed the channel", true)
    );
    factory.note("Of a command that changes something nobody knows whether it was applied.");
    let kind = "invalid message: `ok/reply`: it names no kind of this message";
    let unknown = "{\"ok\":{\"reply\":\"ended\"}}\n";
    let mut failure = told(engine, &["work", "end", "w1"], unknown);
    let identity = failure["identity"].take();
    let identity = identity.as_str().unwrap();
    let either_way = format!(
        "{kind}; the command {identity} may or may not have been applied: see factory receipt show {identity}"
    );
    let mut told_of_it = lost(&either_way, false);
    told_of_it["state"] = json!("uncertain");
    assert_eq!(failure, told_of_it);

    factory.note("A second answer to a stop that waits is no end of the executor.");
    let stopping = json!({"ok": {"reply": "stopping", "sessions": 1}});
    let resumed = json!({"refused": {"code": "executor-resumed", "description": "it goes on",
        "retry_safe": true}});
    let missing = "invalid message: `refused/problems`: the field is required";
    let either = "the command may or may not have been applied";
    assert_eq!(
        told(
            executor,
            &["executor", "stop", "--wait"],
            &format!("{stopping}\n{resumed}\n")
        ),
        lost(&format!("{missing}; {either}"), false)
    );

    factory.note("A file of an export that is not the one announced is written nowhere.");
    let files = json!([{"path": "a.txt", "bytes": 1}, {"path": "b.txt", "bytes": 2}]);
    let reply = json!({"ok": {"reply": "export", "files": files}});
    let content = "{\"content\":\"YQ==\"}\n";
    let wrong = "the content of `b.txt`: its length in bytes is 1 and not 2";
    assert_eq!(
        told(
            engine,
            &["work", "export", "w1", "out"],
            &format!("{reply}\n{content}{content}")
        ),
        lost(&format!("invalid message: `ok/files/1`: {wrong}"), true)
    );
    assert!(!factory.path("out").exists());
}
