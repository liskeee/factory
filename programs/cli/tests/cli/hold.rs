use std::process::Command;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use domain::{Cause, StartReason};
use workflow::{Start, StepEnd};

use crate::executor::{show_until, show_work_until};
use crate::session_limit::{SOLO, filing, set_up, set_up_checking};
use crate::support::{Factory, StandIn, file, identified, not_passed, passed, proposal, question};

const SPENT: &str = "the usage limit is reached";
const NO_LOGIN: &str = "its login does not work on this machine: log in with the harness itself";

// the end of a session that its harness ended for the cause
fn caused(reason: &str, cause: Cause) -> StepEnd {
    StepEnd::Unfinished {
        reason: reason.into(),
        known: true,
        usage: None,
        stop: None,
        cause: Some(cause),
    }
}

// that of one the limit of its harness cut, with the reset the harness named
pub fn cut(resets_at: Option<u64>) -> StepEnd {
    caused(SPENT, Cause::Limit { resets_at })
}

// that of one whose harness has no working login
pub fn no_login() -> StepEnd {
    caused(NO_LOGIN, Cause::Login)
}

// the state of a work that waits at the step for the owner to resume the harness
fn held(harness: &str, step: &str) -> String {
    format!("waiting for {harness} to be resumed at {step}: {NO_LOGIN}\n")
}

// each order of the stand-in in turn: its work, and for which reason and with which start its session begins
fn starts(stand_in: &StandIn) -> Vec<(String, StartReason, Start)> {
    let seen = stand_in.seen().into_iter();
    seen.map(|seen| (seen.work, seen.start_reason, seen.start))
        .collect()
}

// the time this many seconds from now, in seconds since the Unix epoch; a reset that a scenario waits out takes 5, as
// it must still be ahead when the engine records the end, also on a machine under load
pub fn seconds_ahead(seconds: u64) -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    now.as_secs() + seconds
}

// a time in seconds since the Unix epoch as the owner reads it
pub fn utc(seconds: u64) -> String {
    let date = Command::new("date")
        .args(["--utc", &format!("--date=@{seconds}"), "+%FT%TZ"])
        .output()
        .unwrap();
    String::from_utf8(date.stdout).unwrap().trim_end().into()
}

#[test]
fn every_session_on_a_limited_harness_waits_for_its_reset_and_nothing_else_does() {
    let factory = Factory::start("hold-limit");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let [limited, waiting, other, operating] =
        ["w1", "w2", "w3", "w4"].map(|work| stand_in.of(work));
    let resets_at = seconds_ahead(3 * 86_400);
    limited.then_end("Build", cut(Some(resets_at)));
    other.then("Build", passed(Vec::new()));
    operating.then("wait-for-checks", passed(Vec::new()));
    // the stand-in sees no order it has no result for: these would let it see a session that starts within the limit
    limited.then("Build", passed(Vec::new()));
    waiting.then("Build", passed(Vec::new()));

    factory.note("The limit of the stand-in harness cuts the session of w1. The work waits for the reset the harness named, and uses no round.");
    factory.ok(&filing("quick", "stand-in", false));
    let waits = format!(
        "waiting for the limit of stand-in to pass at Build, resets {}\n",
        utc(resets_at)
    );
    let show = show_until(&factory, &format!("status: {waits}rounds used: 0 of 1\n"));
    assert!(
        show.contains(&format!(
            "  Build visit 1: a session did not finish: {SPENT}; session standard, first, "
        )),
        "{show}"
    );
    let shown = factory.ok(&["--json", "work", "show", "w1"]);
    assert!(
        shown.contains(&format!(
            r#""status":{{"harness":"stand-in","resets_at":"{}","state":"waiting-for-limit","step":"Build"}}"#,
            utc(resets_at)
        )),
        "{shown}"
    );
    let list = factory.ok(&["harness", "list"]);
    assert!(list.contains("stand-in     ready  0 of 3  "), "{list}");
    assert_eq!(factory.ok(&["pending"]), "nothing waits for the owner\n");

    factory.note("w2 is filed on the same harness and waits too. The session of w3 on solo and the operation of w4 on the limited harness go on.");
    factory.ok(&filing("quick", "stand-in", false));
    factory.exits(10, &filing("quick", "solo", true));
    factory.exits(0, &filing("checked", "stand-in", true));
    let list = factory.ok(&["work", "list"]);
    assert!(
        list.starts_with(&format!(
            "w1  bookshop  quick  stand-in  {waits}w2  bookshop  quick  stand-in  {waits}w3  "
        )),
        "{list}"
    );
    assert!(waiting.seen().is_empty(), "a step of w2 ran");
    assert_eq!(limited.seen().len(), 1, "w1 started again");
    assert!(stand_in.faults().is_empty());
}

#[test]
fn once_a_limit_passes_the_works_that_wait_for_it_start_by_themselves_in_their_order() {
    let factory = Factory::start("hold-limit-passes");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let (limited, waiting) = (stand_in.of("w1"), stand_in.of("w2"));
    limited.hold();
    factory.ok(&filing("quick", "solo", false));
    limited.wait_running("Build");
    factory.ok(&filing("quick", "solo", false));

    factory.note("The limit of solo cuts the session of w1 and passes 5 seconds later. The owner sends no command.");
    let resets_at = seconds_ahead(5);
    limited
        .then_end("Build", cut(Some(resets_at)))
        .then("Build", passed(Vec::new()));
    waiting.then("Build", passed(Vec::new()));
    limited.release();
    loop {
        let started = stand_in.seen().len();
        if seconds_ahead(0) > resets_at {
            break;
        }
        assert_eq!(started, 1, "a step started within the limit");
        thread::sleep(Duration::from_millis(10));
    }
    waiting.wait_running("Build");
    let interrupted = SPENT.to_string();
    assert_eq!(
        starts(stand_in),
        [
            ("w1".into(), StartReason::FirstRun, Start::First),
            (
                "w1".into(),
                StartReason::AfterLimit,
                Start::Fresh { interrupted }
            ),
            ("w2".into(), StartReason::FirstRun, Start::First),
        ]
    );

    factory.note("The session of w1 after the limit is no fresh start.");
    let show = show_until(
        &factory,
        "status: waiting for the owner's consent at Approve\n",
    );
    assert!(
        show.contains("  Build visit 1: passed; session standard, after limit, "),
        "{show}"
    );
    assert!(!show.contains("fresh start"), "{show}");
    assert!(stand_in.script_is_spent());
    assert!(stand_in.faults().is_empty());
}

#[test]
fn a_work_waits_for_a_limit_whose_reset_is_unknown_until_the_owner_ends_it() {
    let factory = Factory::start("hold-limit-unknown");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in.then_end("Build", cut(None));

    factory.note(
        "The limit of the stand-in harness cuts the session of w1, and the harness names no reset.",
    );
    factory.ok(&filing("quick", "stand-in", false));
    show_until(
        &factory,
        "status: waiting for the limit of stand-in to pass at Build\n",
    );
    let shown = factory.ok(&["--json", "work", "show", "w1"]);
    assert!(
        shown.contains(
            r#""status":{"harness":"stand-in","resets_at":null,"state":"waiting-for-limit","step":"Build"}"#
        ),
        "{shown}"
    );

    factory.note("The owner ends the work while it waits.");
    let ended = factory.exits(0, &["work", "end", "--wait", "w1"]);
    assert!(ended.contains("status: ended by the owner\n"), "{ended}");
    assert_eq!(stand_in.cancelled("w1"), Some(true));
    assert!(stand_in.script_is_spent());
    assert!(stand_in.faults().is_empty());
}

#[test]
fn a_harness_with_no_working_login_starts_no_session_and_nothing_else_waits_for_it() {
    let factory = Factory::start("hold-login");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let [running, ended, waiting, other, operating] =
        ["w1", "w2", "w3", "w4", "w5"].map(|work| stand_in.of(work));
    ended.then_end("Build", no_login());
    // the stand-in sees no order it has no result for: these would let it see a session that starts on the held harness
    for work in [&running, &ended, &waiting, &other] {
        work.then("Build", passed(Vec::new()));
    }
    operating.then("wait-for-checks", passed(Vec::new()));

    factory.note("The session of w1 runs. That of w2 meets a login that does not work: the factory holds the stand-in harness, and the command that waits for w2 returns.");
    running.hold();
    factory.ok(&filing("quick", "stand-in", false));
    running.wait_running("Build");
    let waits = held("stand-in", "Build");
    let show = factory.exits(12, &filing("quick", "stand-in", true));
    let (_, show) = identified(&show);
    assert!(show.starts_with("filed w2\nwork w2 "), "{show}");
    for wanted in [
        format!("status: {waits}rounds used: 0 of 1\n"),
        format!("  Build visit 1: a session did not finish: {NO_LOGIN}; session standard, first, "),
    ] {
        assert!(show.contains(&wanted), "{wanted}{show}");
    }
    let shown = factory.ok(&["--json", "work", "show", "w2"]);
    assert!(
        shown.contains(&format!(
            r#""status":{{"harness":"stand-in","reason":"{NO_LOGIN}","state":"waiting-for-harness","step":"Build"}}"#
        )),
        "{shown}"
    );

    factory.note("w3 is filed on the held harness, and its command returns at once. The session of w4 on solo and the operation of w5 on the held harness go on.");
    factory.exits(12, &filing("quick", "stand-in", true));
    factory.exits(10, &filing("quick", "solo", true));
    factory.exits(0, &filing("checked", "stand-in", true));
    let both_wait = format!(
        "\nw2  bookshop  quick  stand-in  {waits}w3  bookshop  quick  stand-in  {waits}w4  "
    );
    let list = factory.ok(&["work", "list"]);
    assert!(
        list.starts_with(&format!(
            "w1  bookshop  quick  stand-in  running Build{both_wait}"
        )),
        "{list}"
    );

    factory.note("The session of w1 on the held harness is left to end, and its step passes. That ends no hold.");
    running.release();
    show_until(
        &factory,
        "status: waiting for the owner's consent at Approve\n",
    );
    let list = factory.ok(&["work", "list"]);
    assert!(list.contains(&both_wait), "{list}");
    assert_eq!(ended.seen().len(), 1, "w2 started again");
    assert!(waiting.seen().is_empty(), "a step of w3 ran");
    assert!(stand_in.faults().is_empty());
}

#[test]
fn the_owner_reads_which_harness_to_log_in_to_whatever_the_project() {
    let factory = Factory::start("hold-pending");
    set_up(&factory);
    let adding = ["project", "add", "cinema", "--repository"];
    factory.ok(&[&adding[..], &["web=github:owner/web", "--base", "main"]].concat());
    let stand_in = &factory.stand_in;
    let asking = question("Which alert?", "the price alert");
    stand_in.of("w1").then("Build", asking);
    let logged_out = stand_in.of("w2");
    logged_out
        .then_end("Build", no_login())
        .then("Build", passed(Vec::new()));
    factory.exits(10, &filing("quick", "solo", true));
    factory.exits(12, &filing("quick", "stand-in", true));

    factory.note("w1 asks the owner. The held harness of w2 stands after it, and also where the owner asks for another project.");
    let hold = format!("harness stand-in: held: {NO_LOGIN}\n    factory harness resume stand-in\n");
    assert_eq!(
        factory.ok(&["pending"]),
        format!(
            "bookshop w1: Build asks: Which alert? (recommended: the price alert)\n    factory answer w1 <answer>\n{hold}"
        )
    );
    let of_cinema = ["pending", "--project", "cinema"];
    assert_eq!(factory.ok(&of_cinema), hold);
    assert_eq!(
        factory.ok(&[&["--json"], &of_cinema[..]].concat()),
        format!(
            r#"{{"ok":{{"decisions":[],"harnesses":[{{"commands":["factory harness resume stand-in"],"description":"held: {NO_LOGIN}","harness":"stand-in"}}],"reply":"pending"}}}}"#
        ) + "\n"
    );
    let list = factory.ok(&["harness", "list"]);
    assert!(list.contains("\nstand-in     held   0 of 3  "), "{list}");
    assert_eq!(list.matches("held").count(), 1, "{list}");
    let show = factory.ok(&["harness", "show", "stand-in"]);
    assert!(
        show.contains(&format!("\nstate: held: {NO_LOGIN}\n")),
        "{show}"
    );
    let shown = factory.ok(&["--json", "harness", "show", "stand-in"]);
    assert!(
        shown.contains(r#""state":"held","#)
            && shown.contains(&format!(r#""reason":"{NO_LOGIN}","#)),
        "{shown}"
    );

    factory.note("The login of solo does not work either: the owner reads both harnesses.");
    stand_in
        .of("w3")
        .then_end("Build", no_login())
        .then("Build", passed(Vec::new()));
    factory.exits(12, &filing("quick", "solo", true));
    let both = hold.replace("stand-in", "solo") + &hold;
    assert_eq!(factory.ok(&of_cinema), both);

    factory.note("The owner logs in to both and resumes them.");
    assert_eq!(
        factory.ok(&["harness", "resume", "stand-in"]),
        "resumed stand-in\n"
    );
    factory.ok(&["harness", "resume", "solo"]);
    assert_eq!(factory.ok(&of_cinema), "nothing waits for the owner\n");
    let show = factory.ok(&["harness", "show", "stand-in"]);
    assert!(show.contains("\nstate: ready\n"), "{show}");
    for work in ["w2", "w3"] {
        show_work_until(
            &factory,
            work,
            "status: waiting for the owner's consent at Approve\n",
        );
    }
    assert!(stand_in.script_is_spent());
    assert!(stand_in.faults().is_empty());
}

#[test]
fn the_works_of_a_resumed_harness_start_in_their_order_with_no_fresh_start_and_no_round() {
    let factory = Factory::start("hold-resume");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let (ended, waiting) = (stand_in.of("w1"), stand_in.of("w2"));
    ended
        .then_end("Build", no_login())
        .then_end("Build", no_login())
        .then("Build", passed(Vec::new()));
    waiting.then("Build", passed(Vec::new()));
    let both_wait = || {
        for work in ["w1", "w2"] {
            let status = format!("status: {}rounds used: 0 of 1\n", held("solo", "Build"));
            show_work_until(&factory, work, &status);
        }
    };
    ended.hold();
    factory.ok(&filing("quick", "solo", false));
    ended.wait_running("Build");
    factory.ok(&filing("quick", "solo", false));
    ended.release();
    both_wait();

    factory.note("The owner resumes solo without logging in: the session of w1 meets the same login, and solo is held again.");
    factory.ok(&["harness", "resume", "solo"]);
    both_wait();

    factory.note(
        "The owner logs in and resumes solo, which runs one session at a time: w1 starts first.",
    );
    ended.hold();
    factory.ok(&["harness", "resume", "solo"]);
    let show = factory.ok(&["work", "show", "w2"]);
    assert!(
        show.contains("status: waiting for a free place on solo at Build\n"),
        "{show}"
    );
    ended.release();
    waiting.wait_running("Build");
    let first = |work: &str, start| (work.to_string(), StartReason::FirstRun, start);
    let interrupted = Start::Fresh {
        interrupted: NO_LOGIN.into(),
    };
    assert_eq!(
        starts(stand_in),
        [
            first("w1", Start::First),
            first("w1", interrupted.clone()),
            first("w1", interrupted),
            first("w2", Start::First),
        ]
    );
    let show = show_until(
        &factory,
        "status: waiting for the owner's consent at Approve\nrounds used: 0 of 1\n",
    );
    assert!(
        show.contains("  Build visit 1: passed; session standard, first, "),
        "{show}"
    );
    assert!(!show.contains("fresh start"), "{show}");
    assert!(stand_in.script_is_spent());
    assert!(stand_in.faults().is_empty());
}

#[test]
fn a_harness_with_no_login_before_a_session_starts_is_held_with_no_session_of_the_work() {
    let factory = Factory::start("hold-before-start");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in
        .then_unstarted("Build", no_login())
        .then("Build", passed(Vec::new()));
    let show = factory.exits(12, &filing("quick", "stand-in", true));
    let status = format!("status: {}", held("stand-in", "Build"));
    assert!(show.contains(&status), "{show}");
    assert!(!show.contains("Build visit"), "{show}");
    let harness = factory.ok(&["harness", "show", "stand-in"]);
    assert!(harness.contains("\nsessions: 0 of 3\n"), "{harness}");

    factory.note("The owner logs in and resumes the harness, and the first session of w1 starts.");
    factory.ok(&["harness", "resume", "stand-in"]);
    let show = show_until(
        &factory,
        "status: waiting for the owner's consent at Approve\n",
    );
    assert!(
        show.contains("  Build visit 1: passed; session standard, first, "),
        "{show}"
    );
    assert!(!show.contains("did not finish"), "{show}");
    let first = || ("w1".to_string(), StartReason::FirstRun, Start::First);
    assert_eq!(starts(stand_in), [first(), first()]);
    assert!(stand_in.script_is_spent());
    assert!(stand_in.faults().is_empty());
}

#[test]
fn a_held_checking_harness_holds_the_checking_steps_alone() {
    let factory = Factory::start("hold-checking");
    set_up_checking(&factory);
    let stand_in = &factory.stand_in;
    let (checked, building) = (stand_in.of("w1"), stand_in.of("w2"));
    checked
        .then("Build", passed(Vec::new()))
        .then_end("Review", no_login())
        .then("Review", passed(Vec::new()));
    building.then("Build", passed(Vec::new()));
    factory.exits(10, &filing("reviewed", "solo", true));

    factory.note("The Review of w1, a work on solo, runs on kilo, whose login does not work. The Build of w2 on solo goes on.");
    let show = factory.exits(12, &["consent", "--wait", "w1", "pass"]);
    let status = format!("status: {}", held("kilo", "Review"));
    assert!(show.contains(&status), "{show}");
    factory.exits(10, &filing("quick", "solo", true));
    let harness = factory.ok(&["harness", "show", "solo"]);
    assert!(harness.contains("\nstate: ready\n"), "{harness}");

    factory.ok(&["harness", "resume", "kilo"]);
    assert!(stand_in.cleaned("w1"), "the Review of w1 never passed");

    factory.note("Now the login of solo does not work, as w4 finds. The Review of w3, a work on solo too, runs on kilo all the same.");
    stand_in
        .of("w3")
        .then("Build", passed(Vec::new()))
        .then("Review", passed(Vec::new()));
    stand_in.of("w4").then_end("Build", no_login());
    factory.exits(10, &filing("reviewed", "solo", true));
    factory.exits(12, &filing("quick", "solo", true));
    factory.exits(0, &["consent", "--wait", "w3", "pass"]);
    assert!(stand_in.script_is_spent());
    assert!(stand_in.faults().is_empty());
}

#[test]
fn only_a_held_harness_is_resumed() {
    let factory = Factory::start("hold-not-held");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in.of("w1").then_end("Build", cut(None));
    stand_in
        .of("w2")
        .then_end("Build", no_login())
        .then("Build", passed(Vec::new()));

    factory.note("The limit of the stand-in harness cuts the session of w1, and that is no hold. solo is held, and one command resumes it.");
    factory.ok(&filing("quick", "stand-in", false));
    let limited = "status: waiting for the limit of stand-in to pass at Build\n";
    show_until(&factory, limited);
    factory.exits(12, &filing("quick", "solo", true));
    assert_eq!(factory.ok(&["harness", "resume", "solo"]), "resumed solo\n");
    for (harness, code, description) in [
        ("solo", "not-held", "the harness `solo` is not held"),
        ("stand-in", "not-held", "the harness `stand-in` is not held"),
        ("nobody", "unknown-harness", "no harness `nobody`"),
    ] {
        let run = factory.run(&["harness", "resume", harness]);
        assert_eq!(run.status, 1, "{}{}", run.stdout, run.stderr);
        assert_eq!(
            run.stderr,
            format!(
                "factory: refused ({code}): {description}\n  harness: {description} ({code})\n"
            )
        );
    }
    show_work_until(
        &factory,
        "w2",
        "status: waiting for the owner's consent at Approve\n",
    );
    let show = factory.ok(&["work", "show", "w1"]);
    assert!(show.contains(limited), "{show}");
    assert!(stand_in.faults().is_empty());
}

// the owner puts the work on the harness
fn change_harness(factory: &Factory, work: &str, harness: &str) {
    assert_eq!(
        factory.ok(&["work", "harness", work, harness]),
        format!("changed the harness of {work} to {harness}\n")
    );
}

#[test]
fn the_owner_takes_a_work_off_a_held_harness_and_its_session_starts_on_the_named_one() {
    let factory = Factory::start("hold-change-harness");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in
        .then_end("Build", no_login())
        .then("Build", passed(Vec::new()));
    factory.exits(12, &filing("quick", "stand-in", true));

    factory.note("The login of the stand-in harness does not work. The owner puts w1 on solo and logs in to nothing.");
    change_harness(&factory, "w1", "solo");
    let show = show_until(
        &factory,
        "status: waiting for the owner's consent at Approve\nrounds used: 0 of 1\n",
    );
    assert!(
        show.starts_with("work w1 (project bookshop, flow quick, harness solo)\n"),
        "{show}"
    );
    assert!(
        show.contains(
            "\n  owner: changed the harness at Build to solo\n  Build visit 1: passed; session standard, first, "
        ),
        "{show}"
    );
    let shown = factory.ok(&["--json", "work", "show", "w1"]);
    assert!(
        shown.contains(
            r#"{"command":"harness","description":"to solo","entry":"command","step":"Build"}"#
        ),
        "{shown}"
    );
    let orders = stand_in.seen();
    let ran_on = orders
        .iter()
        .map(|order| (order.harness.as_str(), order.configuration.as_deref()));
    let ran_on: Vec<_> = ran_on.collect();
    assert_eq!(ran_on, [("stand-in", None), ("solo", Some(SOLO))]);
    let interrupted = NO_LOGIN.to_string();
    assert_eq!(orders[1].start, Start::Fresh { interrupted });

    factory.note("The hold of the stand-in harness stands until the owner ends it.");
    let pending = factory.ok(&["pending"]);
    assert!(
        pending.contains(&format!("harness stand-in: held: {NO_LOGIN}\n")),
        "{pending}"
    );
    assert!(stand_in.script_is_spent());
    assert!(stand_in.faults().is_empty());
}

#[test]
fn the_harness_of_a_work_changes_neither_while_its_session_runs_nor_once_it_has_ended() {
    let factory = Factory::start("hold-change-refused");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let refused = |work: &str, harness: &str, code: &str, field: &str, description: &str| {
        let run = factory.run(&["work", "harness", work, harness]);
        assert_eq!(run.status, 1, "{}{}", run.stdout, run.stderr);
        assert_eq!(
            run.stderr,
            format!(
                "factory: refused ({code}): {description}\n  {field}: {description} ({code})\n"
            )
        );
    };
    let report = || vec![file("build.md", "It is too much at once.\n")];
    stand_in
        .then("Build", proposal("build.md", report()))
        .then("Build", not_passed("build.md", report()))
        .then("Build", passed(Vec::new()));
    stand_in.hold();
    factory.ok(&filing("quick", "stand-in", false));
    stand_in.wait_running("Build");
    let runs = "a session of work `w1` runs";
    refused("w1", "solo", "session-running", "work", runs);
    refused("w2", "solo", "unknown-work", "work", "no work `w2`");

    factory.note("The session ends with a flow proposal, and the refused change took no effect later. There and at the stop after it the owner names another harness, and the next session runs on that one.");
    stand_in.release();
    let show = show_until(
        &factory,
        "status: waiting for the owner's word on a flow proposal at Build\n",
    );
    assert!(!show.contains("changed the harness"), "{show}");
    for (harness, goes_on, status) in [
        ("solo", ["answer", "w1", "No.", "--wait"], 11),
        ("stand-in", ["work", "retry", "w1", "--wait"], 10),
    ] {
        change_harness(&factory, "w1", harness);
        factory.exits(status, &goes_on);
        assert_eq!(stand_in.last_seen("Build").harness, harness);
    }
    let nobody = "no harness `nobody`";
    refused("w1", "nobody", "unknown-harness", "harness", nobody);
    factory.ok(&["work", "end", "w1"]);
    let ended = "work `w1` has ended";
    refused("w1", "solo", "already-ended", "work", ended);
    assert_eq!(
        factory.ok(&["work", "list", "--all"]),
        "w1  bookshop  quick  stand-in  ended by the owner\n"
    );
}

#[test]
fn a_work_that_waits_for_a_limit_or_for_a_place_starts_at_once_on_the_harness_the_owner_names() {
    let factory = Factory::start("hold-change-waits");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let [running, placeless, limited] = ["w1", "w2", "w3"].map(|work| stand_in.of(work));
    let reset = seconds_ahead(3600);
    limited.then_end("Build", cut(Some(reset)));
    for work in [&running, &placeless, &limited] {
        work.then("Build", passed(Vec::new()));
    }
    running.hold();
    factory.ok(&filing("quick", "solo", false));
    running.wait_running("Build");
    factory.ok(&filing("quick", "solo", false));
    factory.ok(&filing("quick", "stand-in", false));

    factory.note("w2 waits for the place of w1 on solo, and w3 for the limit of the stand-in harness. The owner puts both on codex.");
    let limit = format!(
        "the limit of stand-in to pass at Build, resets {}",
        utc(reset)
    );
    for (work, waits) in [
        ("w2", "a free place on solo at Build"),
        ("w3", limit.as_str()),
    ] {
        show_work_until(&factory, work, &format!("status: waiting for {waits}\n"));
        change_harness(&factory, work, "codex");
        show_work_until(
            &factory,
            work,
            "status: waiting for the owner's consent at Approve\n",
        );
        assert_eq!(stand_in.of(work).last_seen("Build").harness, "codex");
    }
    running.release();
    assert!(stand_in.faults().is_empty());
}

#[test]
fn a_work_whose_checking_harness_is_held_runs_every_step_on_the_harness_the_owner_names() {
    let factory = Factory::start("hold-change-checking");
    set_up_checking(&factory);
    let stand_in = &factory.stand_in;
    let red = vec![file("review.md", "It is red.\n")];
    stand_in
        .then("Build", passed(Vec::new()))
        .then_end("Review", no_login())
        .then("Review", not_passed("review.md", red))
        .then("Build", passed(Vec::new()))
        .then("Review", passed(Vec::new()));
    factory.exits(10, &filing("reviewed", "solo", true));
    let show = factory.exits(12, &["consent", "--wait", "w1", "pass"]);
    let status = format!("status: {}", held("kilo", "Review"));
    assert!(show.contains(&status), "{show}");

    factory.note("w1 runs on solo and waits at Review for kilo, the checking harness of its project. The owner names solo, which w1 has already, and its Review runs there, and so does the Build it goes back to.");
    change_harness(&factory, "w1", "solo");
    show_until(
        &factory,
        "status: waiting for the owner's consent at Approve\n",
    );

    factory.note(
        "At the consent the owner puts w1 on the stand-in harness, and the next Review runs there.",
    );
    change_harness(&factory, "w1", "stand-in");
    factory.exits(0, &["consent", "--wait", "w1", "pass"]);
    let orders = stand_in.seen();
    let ran_on = orders
        .iter()
        .map(|order| (order.step.as_str(), order.harness.as_str()));
    let ran_on: Vec<_> = ran_on.collect();
    assert_eq!(
        ran_on,
        [
            ("Build", "solo"),
            ("Review", "kilo"),
            ("Review", "solo"),
            ("Build", "solo"),
            ("Review", "stand-in"),
        ]
    );
    assert!(stand_in.script_is_spent());
    assert!(stand_in.faults().is_empty());
}
