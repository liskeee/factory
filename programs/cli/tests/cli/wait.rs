use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;

use crate::executor::show_until;
use crate::hold::{cut, no_login, seconds_ahead};
use crate::session_limit::SOLO;
use crate::support::{Factory, file, not_passed, passed, question};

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
        run.stdout.starts_with("filed w2\nwork w2 ")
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
        run.stdout.starts_with("filed w1\nwork w1 ")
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
