use std::fs::{self, Permissions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::thread;
use std::time::Duration;

use contracts::{CLIENT, Request};
use serde_json::{Value, json};

use crate::executor::{show_until, show_work_until};
use crate::hold::{cut, no_login, seconds_ahead};
use crate::receipts::kept;
use crate::session_limit::SOLO;
use crate::support::{Factory, Run, file, identified, listed, not_passed, passed, question};

const QUICK_FLOW: &str = "flow quick
rounds 3
session Build class=standard skill=executing-plans
consent Approve back=Build
";

fn set_up(factory: &Factory) {
    factory.write("quick.flow", QUICK_FLOW);
    factory.ok(&[
        "project",
        "add",
        "bookshop",
        "--repository",
        "api=github:owner/api",
        "--base",
        "main",
    ]);
    factory.add_skills(&["executing-plans"]);
    factory.ok(&["flow", "add", "quick.flow"]);
}

fn file_quick(request: &str) -> [&str; 9] {
    file_quick_on("stand-in", request)
}

fn file_quick_on<'a>(harness: &'a str, request: &'a str) -> [&'a str; 9] {
    [
        "work",
        "file",
        "bookshop",
        "--flow",
        "quick",
        "--harness",
        harness,
        "--wait",
        request,
    ]
}

#[test]
fn a_waiting_command_returns_with_the_status_of_the_state_the_work_reaches() {
    let factory = Factory::start("wait-statuses");
    set_up(&factory);
    let stand_in = &factory.stand_in;

    factory.note("A question gives 10.");
    stand_in.then("Build", question("Which price?", "the lowest"));
    let filed = factory.exits(10, &file_quick("Add price alerts."));
    assert!(filed.starts_with("filed w1\n"), "{filed}");
    assert!(
        filed.contains("waiting for the owner's answer at Build"),
        "{filed}"
    );

    factory.note("A consent gives 10, and with --json the one object is the view of the work.");
    stand_in.then("Build", passed(vec![file("plan.md", "# Plan\n")]));
    let answered = factory.exits(10, &["--json", "answer", "--wait", "w1", "The lowest."]);
    assert_eq!(answered.lines().count(), 1, "{answered}");
    assert!(answered.contains(r#""reply":"work","#), "{answered}");
    assert!(
        answered.contains(r#""state":"waiting-consent""#),
        "{answered}"
    );

    factory.note("A stop gives 11.");
    stand_in.then(
        "Build",
        not_passed("build.md", vec![file("build.md", "It does not build.\n")]),
    );
    let stopped = factory.exits(
        11,
        &["consent", "--remark", "Build it.", "--wait", "w1", "fail"],
    );
    assert!(stopped.contains("status: stopped at Build"), "{stopped}");

    factory.note("The owner's own end --wait gives 0.");
    let ended = factory.exits(0, &["work", "end", "--wait", "w1"]);
    assert!(ended.starts_with("ended w1\n"), "{ended}");
    assert!(ended.contains("status: ended by the owner\n"), "{ended}");

    factory
        .note("A work the owner ends while another command waits for it gives 13 to that command.");
    stand_in.hold();
    stand_in.then("Build", passed(Vec::new()));
    let mut waiting = factory.begin(&file_quick("Add stock alerts."));
    assert_eq!(waiting.accepted(), "filed w2\n");
    factory.ok(&["work", "end", "w2"]);
    let run = waiting.finish(&factory);
    stand_in.release();
    assert_eq!(run.status, 13, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout.contains("status: ended by the owner\n"),
        "{}",
        run.stdout
    );

    factory.note("A walked flow gives 0.");
    stand_in
        .then("Build", passed(Vec::new()))
        .then("Build", passed(Vec::new()));
    factory.exits(10, &file_quick("Add a wish list."));
    let walked = factory.exits(0, &["consent", "--wait", "w3", "pass"]);
    assert!(walked.contains("status: ended\n"), "{walked}");

    factory.note("A harness held for its login gives 12, and at once to a work filed on it later.");
    stand_in.of("w4").then_end("Build", no_login());
    for (work, request) in [("w4", "Add a gift card."), ("w5", "Add a newsletter.")] {
        let held = factory.exits(12, &file_quick(request));
        assert!(held.starts_with(&format!("filed {work}\n")), "{held}");
        assert!(
            held.contains("status: waiting for stand-in to be resumed at Build: "),
            "{held}"
        );
    }

    factory.note("Suspended factory work gives 12 at once, whatever else the work waits for.");
    assert_eq!(
        factory.ok(&["suspend"]),
        "suspended factory work: 0 sessions finish their steps\n"
    );
    let suspended = "status: suspended at Build: factory work is suspended\n";
    let filed = factory.exits(12, &file_quick("Add a voucher."));
    assert!(
        filed.starts_with("filed w6\n") && filed.contains(suspended),
        "{filed}"
    );
    let shown = factory.ok(&["work", "show", "w4"]);
    assert!(shown.contains(suspended), "{shown}");

    factory.note("The resume of factory work resumes no harness.");
    assert_eq!(factory.ok(&["resume"]), "resumed factory work\n");
    let shown = factory.ok(&["work", "show", "w4"]);
    let held = "status: waiting for stand-in to be resumed at Build: ";
    assert!(shown.contains(held), "{shown}");
}

#[test]
fn a_waiting_command_waits_on_in_silence_while_its_work_waits_for_a_free_place() {
    let factory = Factory::start("wait-place");
    set_up(&factory);
    factory.write("solo.json", SOLO);
    factory.ok(&["harness", "add", "solo.json"]);
    let stand_in = &factory.stand_in;
    let (first, second) = (stand_in.of("w1"), stand_in.of("w2"));
    first.then("Build", passed(Vec::new()));
    second.then(
        "Build",
        not_passed("build.md", vec![file("build.md", "It does not build.\n")]),
    );
    first.hold();

    factory.note("Two commands wait for works on solo, which runs one session at a time.");
    let mut running = factory.begin(&file_quick_on("solo", "Add price alerts."));
    assert_eq!(running.accepted(), "filed w1\n");
    first.wait_running("Build");
    let mut waiting = factory.begin(&file_quick_on("solo", "Add stock alerts."));
    assert_eq!(waiting.accepted(), "filed w2\n");
    let shown = factory.ok(&["work", "show", "w2"]);
    assert!(
        shown.contains("status: waiting for a free place on solo at Build\n"),
        "{shown}"
    );

    factory
        .note("The session of w1 ends, and each command returns with the status of its own work.");
    first.release();
    let run = running.finish(&factory);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    let run = waiting.finish(&factory);
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    assert!(
        identified(&run.stdout).1.starts_with("filed w2\nwork w2 ")
            && run.stdout.matches("status: ").count() == 1
            && run.stdout.contains("status: stopped at Build: ")
            && run.stderr.is_empty(),
        "{}{}",
        run.stdout,
        run.stderr
    );
}

#[test]
fn a_waiting_command_waits_on_in_silence_until_the_limit_of_its_harness_passes() {
    let factory = Factory::start("wait-limit");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in.hold();
    let mut waiting = factory.begin(&file_quick("Add price alerts."));
    assert_eq!(waiting.accepted(), "filed w1\n");
    stand_in.wait_running("Build");

    factory.note("The limit of the harness cuts the session of w1 and passes 5 seconds later. The command returns once the session after it has ended.");
    stand_in
        .then_end("Build", cut(Some(seconds_ahead(5))))
        .then("Build", passed(Vec::new()));
    stand_in.release();
    show_until(
        &factory,
        "status: waiting for the limit of stand-in to pass at Build, resets ",
    );
    let run = waiting.finish(&factory);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    assert!(
        identified(&run.stdout).1.starts_with("filed w1\nwork w1 ")
            && run.stdout.matches("status: ").count() == 1
            && run
                .stdout
                .contains("status: waiting for the owner's consent at Approve\n")
            && run.stderr.is_empty(),
        "{}{}",
        run.stdout,
        run.stderr
    );
}

#[test]
fn each_command_that_moves_a_work_prints_its_identity_as_a_second_line_and_no_other_does() {
    let factory = Factory::start("wait-identities");
    set_up(&factory);
    let checked = "flow checked
rounds 1
session Build class=standard
session Review class=strong back=Build
";
    factory.write("checked.flow", checked);
    factory.ok(&["flow", "add", "checked.flow"]);
    let stand_in = &factory.stand_in;
    let fails = || not_passed("build.md", vec![file("build.md", "It does not build.\n")]);
    let passes = || passed(Vec::new());
    stand_in
        .then("Build", question("Which price?", "the lowest"))
        .then("Build", fails())
        .then("Build", fails())
        .then("Build", passes())
        .then("Build", passes())
        .then("Build", passes())
        .then("Review", fails())
        .then("Build", passes())
        .then("Review", fails());
    let consents = "waiting for the owner's consent at Approve";
    let mut met = Vec::new();
    // each waits for the next state of the work
    for (words, sentence, command, status, state) in [
        (
            "work file bookshop --flow quick --harness stand-in Alerts.",
            "filed w1",
            "file-work",
            10,
            "waiting for the owner's answer at Build",
        ),
        (
            "answer w1 Lowest.",
            "answered w1",
            "answer",
            11,
            "stopped at Build: ",
        ),
        (
            "work retry w1",
            "retried w1",
            "retry",
            11,
            "stopped at Build: ",
        ),
        (
            "work back w1 --to Build --remark Again.",
            "sent w1 back to Build",
            "back",
            10,
            consents,
        ),
        (
            "consent w1 fail --remark Again.",
            "did not pass the consent of w1",
            "consent",
            10,
            consents,
        ),
        (
            "work flow w1 checked --at Build",
            "changed the flow of w1 to checked",
            "change-flow",
            11,
            "stopped at Review: ",
        ),
        (
            "work pass w1",
            "passed the stopped step of w1",
            "pass",
            0,
            "ended\n",
        ),
    ] {
        let words: Vec<_> = words.split(' ').chain(["--wait"]).collect();
        let (identity, rest) = identified(&factory.exits(status, &words));
        let view = format!("{sentence}\nwork w1 ");
        assert!(rest.starts_with(&view), "{rest}");
        assert!(rest.contains(&format!("\nstatus: {state}")), "{rest}");
        assert!(!rest.contains(&identity), "{rest}");
        let shown = factory.ok(&["receipt", "show", &identity]);
        let first = format!("command {identity}: {command} w1\nstate: completed\n");
        assert!(shown.starts_with(&first), "{shown}");
        met.push(identity);
    }
    met.sort();
    met.dedup();
    assert_eq!(met.len(), 7, "each has an identity of its own");

    factory.note("With --json the last view of a waiting command carries the identity.");
    stand_in.then("Build", passed(Vec::new()));
    let filing = [&["--json"], &file_quick("Add a wish list.")[..]].concat();
    let filed: Value = serde_json::from_str(&factory.exits(10, &filing)).unwrap();
    assert_eq!(filed["ok"]["reply"], "work");
    let identity = filed["ok"]["identity"].as_str().unwrap();
    let shown = factory.ok(&["receipt", "show", identity]);
    assert!(shown.contains(": file-work w2\n"), "{shown}");

    factory.note("One that does not wait prints the two lines alone, and any other command one.");
    let remark = factory.ok(&["work", "remark", "w2", "Mind the prices."]);
    assert_eq!(remark, "added a remark to w2\n");
    let changed = factory.ok(&["work", "harness", "w2", "claude-code"]);
    assert_eq!(changed, "changed the harness of w2 to claude-code\n");
    let (identity, rest) = identified(&factory.ok(&["work", "end", "w2"]));
    assert_eq!(rest, "ended w2\n");
    let shown = factory.ok(&["receipt", "show", &identity]);
    assert!(shown.contains(": end w2\n"), "{shown}");
}

// the failure of a waiting command with `--json` and with its identity taken out, whose receipt is looked up
fn failed(factory: &Factory, run: &Run) -> Value {
    assert_eq!((run.stdout.lines().count(), run.stderr.as_str()), (1, ""));
    let mut failure = serde_json::from_str::<Value>(&run.stdout).unwrap()["refused"].take();
    let identity = failure.as_object_mut().unwrap().remove("identity");
    let file = format!(
        "state/factory/client/{}.json",
        identity.unwrap().as_str().unwrap()
    );
    assert!(!factory.path(&file).exists(), "its reply had arrived");
    failure
}

#[test]
fn a_wait_that_ends_early_says_with_json_that_the_command_was_carried_out() {
    let factory = Factory::start("wait-json");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in.hold();
    let begin = |request, work| {
        let waiting = factory.begin(&[&["--json"], &file_quick(request)[..]].concat());
        stand_in.of(work).wait_running("Build");
        waiting
    };
    let waiting = begin("Add price alerts.", "w1");
    waiting.takes_ctrl_c();
    assert_eq!(kept(&factory), [""; 0], "the reply has arrived");
    waiting.interrupt();
    let run = waiting.finish(&factory);
    assert_eq!(run.status, 130);
    let told = "stopped waiting; the command was accepted and w1 goes on: see factory work show w1";
    assert_eq!(
        failed(&factory, &run),
        json!({"code": "wait-interrupted", "description": told, "retry_safe": false,
            "problems": [], "state": "completed"})
    );

    factory
        .note("An engine of another version of the contract takes the place of the one that runs.");
    let waiting = begin("Add stock alerts.", "w2");
    let channel = factory.path("run/factory/engine.sock");
    let other = factory.path("run/factory/other.sock");
    let listener = UnixListener::bind(&other).unwrap();
    let mut own = CLIENT.hello("factory-engine", env!("CARGO_PKG_VERSION"));
    own.protocol.major += 1;
    let run = thread::scope(|scope| {
        scope.spawn(|| {
            let (stream, _) = listener.accept().unwrap();
            assert!(
                contracts::greet(stream, "factory", &CLIENT, &own)
                    .unwrap()
                    .is_none()
            );
        });
        fs::rename(&other, &channel).unwrap();
        waiting.finish(&factory)
    });
    assert_eq!(run.status, 1);
    let mut failure = failed(&factory, &run);
    let told = failure["description"].take();
    let told = told.as_str().unwrap();
    assert!(
        told.starts_with("lost the engine while waiting (")
            && told.ends_with("); the command was accepted: see factory work show w2"),
        "{told}"
    );
    assert_eq!(
        failure,
        json!({"code": "wait-lost", "description": null, "retry_safe": false, "problems": [],
            "state": "completed"})
    );
    stand_in.release();
}

#[test]
fn ctrl_c_ends_only_the_waiting_and_a_lost_engine_ends_it_with_wait_lost() {
    let factory = Factory::start("wait-interrupted");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in.hold();
    for _ in 0..3 {
        stand_in.then("Build", passed(Vec::new()));
    }

    factory.note("The owner presses Ctrl-C on a waiting command while the session runs.");
    let mut waiting = factory.begin(&file_quick("Add price alerts."));
    assert_eq!(waiting.accepted(), "filed w1\n");
    waiting.interrupt();
    let run = waiting.finish(&factory);
    assert_eq!(run.status, 130, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stderr
            .starts_with("factory: refused (wait-interrupted): "),
        "{}",
        run.stderr
    );
    let shown = factory.ok(&["work", "show", "w1"]);
    assert!(shown.contains("status: running Build\n"), "{shown}");

    let directory = factory.path("run/factory");
    let open = |mode| fs::set_permissions(&directory, Permissions::from_mode(mode)).unwrap();
    let lost = |work: &str, lose: &dyn Fn()| {
        let mut waiting = factory.begin(&file_quick("Add stock alerts."));
        assert_eq!(waiting.accepted(), format!("filed {work}\n"));
        // the command has had its first look at the work by then, so it meets the loss at the start of another one
        stand_in.of(work).wait_running("Build");
        lose();
        let run = waiting.finish(&factory);
        assert_eq!(run.status, 1, "{}{}", run.stdout, run.stderr);
        assert!(
            run.stderr.starts_with("factory: refused (wait-lost): ")
                && run.stderr.contains(&format!("factory work show {work}")),
            "{}",
            run.stderr
        );
    };
    factory.note("The directory of the channel is opened to others while a command waits for its work, and no command goes through it.");
    lost("w2", &|| open(0o755));
    open(0o700);
    factory.note("The engine goes away while a command waits for its work.");
    lost("w3", &|| {
        fs::remove_file(directory.join("engine.sock")).unwrap()
    });
    stand_in.release();
}

#[test]
fn ctrl_c_ends_the_waiting_while_the_engine_holds_an_answer_and_a_late_answer_is_taken() {
    let factory = Factory::without_programs("wait-held");
    let channel = factory.path("run/factory/engine.sock");
    let listener = contracts::bind_private(&channel).unwrap();
    let own = CLIENT.hello("factory-engine", env!("CARGO_PKG_VERSION"));
    // an engine, played here, that has taken a request and holds its answer, as it does while Git maintains the store
    let taken = || {
        let (stream, _) = listener.accept().unwrap();
        let opened = contracts::greet(stream, "factory", &CLIENT, &own);
        let (mut reader, writer) = opened.unwrap().unwrap();
        let sent = contracts::receive_request(&mut reader).unwrap();
        (sent.request, writer)
    };
    let looks = || {
        let mut waiting = factory.begin(&file_quick("Add price alerts."));
        let filed = json!({"ok": {"reply": "work-filed", "work": "w1"}});
        contracts::write_message(&mut taken().1, &filed).unwrap();
        assert_eq!(waiting.accepted(), "filed w1\n");
        let (asked, holds) = taken();
        assert_eq!(asked, Request::ShowWork { work: "w1".into() });
        (waiting, holds)
    };
    let (waiting, _holds) = looks();
    waiting.interrupt();
    let run = waiting.finish(&factory);
    let told = "factory: refused (wait-interrupted): stopped waiting; the command was accepted and w1 goes on: see factory work show w1\n";
    assert_eq!((run.status, run.stderr.as_str()), (130, told));

    let (waiting, mut holds) = looks();
    thread::sleep(Duration::from_millis(200));
    let at_consent =
        include_str!("../../../../crates/contracts/examples/client/23.0/valid/Response.work.json");
    holds.write_all(at_consent.as_bytes()).unwrap();
    let run = waiting.finish(&factory);
    assert_eq!((run.status, run.stderr.as_str()), (10, ""));
}

#[test]
fn ending_a_running_work_stops_its_session_and_end_wait_returns_after_the_cleanup() {
    let factory = Factory::start("end-running");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in.hold();
    stand_in.leave("the branch factory/main/w1 of api stayed: the hosting answered 403");

    factory.note(
        "The owner ends a work while its session runs; the hosting refuses to delete its branch.",
    );
    let mut filing = factory.begin(&file_quick("Add price alerts."));
    assert_eq!(filing.accepted(), "filed w1\n");
    stand_in.wait_running("Build");
    let ended = factory.exits(0, &["work", "end", "--wait", "w1"]);
    assert!(stand_in.stopped("w1"), "the running session is stopped");
    assert!(
        ended.contains(
            "status: ended by the owner\ncleanup left: the branch factory/main/w1 of api stayed: the hosting answered 403\n"
        ),
        "end --wait returns once the cleanup is recorded: {ended}"
    );
    let run = filing.finish(&factory);
    assert_eq!(run.status, 13, "{}{}", run.stdout, run.stderr);
    let shown = factory.ok(&["--json", "work", "show", "w1"]);
    assert!(
        shown.contains(
            r#""cleanup_left":["the branch factory/main/w1 of api stayed: the hosting answered 403"]"#
        ),
        "{shown}"
    );
    // the session ended without a report of its usage
    let shown = factory.ok(&["work", "show", "w1"]);
    assert!(
        shown.contains("tokens: at least 0 (1 session unknown), repeated sessions 0\n")
            && shown.contains(
                "\nhistory:\n  owner: end at Build\n  Build visit 1: a session did not finish: the owner ended the work; session standard, first, "
            )
            && shown.ends_with(" s, tokens unknown\n"),
        "{shown}"
    );
}

#[test]
fn the_waiting_end_of_a_parent_returns_behind_the_cleanup_of_every_child_work() {
    let factory = Factory::start("wait-end-of-parent");
    set_up(&factory);
    for (name, step) in [
        ("mend", "session Build class=standard"),
        ("listing", "session Audit class=strong children=mend"),
    ] {
        factory.write(name, &format!("flow {name}\nrounds 1\n{step}\n"));
        factory.ok(&["flow", "add", name]);
    }
    let stand_in = &factory.stand_in;
    let requests = ["Fix the list.", "Fix the page."];
    stand_in
        .of("w1")
        .then("Audit", listed(&requests, Vec::new()));
    let [first, second] = ["w2", "w3"].map(|work| stand_in.of(work));
    first.then("Build", question("Which list?", "the long one"));
    second.hold();
    let filing = ["work", "file", "bookshop", "--flow", "listing"];
    factory.ok(&[&filing[..], &["--harness", "stand-in", "Audit it."]].concat());
    let asks = "status: waiting for the owner's answer at Build\n";
    show_work_until(&factory, "w2", asks);
    first.hold();
    let mut answers = factory.begin(&["answer", "w2", "The long one.", "--wait"]);
    answers.accepted();
    show_work_until(&factory, "w2", "status: running Build");
    show_work_until(&factory, "w3", "status: running Build");

    factory.note("The owner ends the parent while both of its child works run, and waits until all is cleaned up.");
    stand_in.hold_cleanups(true);
    let mut ends = factory.begin(&["work", "end", "w1", "--wait"]);
    assert_eq!(ends.accepted(), "ended w1\n");
    let run = answers.finish(&factory);
    assert_eq!(run.status, 13, "{}{}", run.stdout, run.stderr);
    for work in ["w2", "w3"] {
        assert_eq!(stand_in.cancelled(work), Some(true), "{work}");
        assert!(stand_in.stopped(work), "{work}");
    }
    // the cleanups of both run, and the parent has had none
    let shown = factory.ok(&["work", "show", "w1"]);
    assert!(shown.contains("status: ended by the owner"), "{shown}");
    assert_eq!(stand_in.cleaned_up().len(), 2);
    stand_in.hold_cleanups(false);
    let run = ends.finish(&factory);
    assert_eq!(run.status, 0, "{}{}", run.stdout, run.stderr);
    let cleaned = stand_in.cleaned_up();
    assert_eq!(cleaned[2..], ["w1"], "its own is the last");
    assert_eq!(stand_in.faults(), [""; 0]);
}
