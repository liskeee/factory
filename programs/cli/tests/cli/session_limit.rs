use std::time::Duration;

use workflow::StepEnd;

use crate::executor::{show_until, show_work_until};
use crate::support::{Factory, passed, question};

// a harness of the owner that runs one session at a time
pub const SOLO: &str = r#"{"name": "solo", "title": "Solo", "program": "solo", "login": [],
  "session_limit": 1, "versions": ["1.0.0"]}
"#;

const QUICK_FLOW: &str = "flow quick
rounds 1
session Build class=standard
consent Approve back=Build
";

const CHECKED_FLOW: &str = "flow checked
rounds 1
operation wait-for-checks
";

// a work that waits for the place of solo, with no session of its own
const WAITS: &str = "status: waiting for a free place on solo at Build\nrounds used: ";

pub fn set_up(factory: &Factory) {
    factory.write("quick.flow", QUICK_FLOW);
    factory.write("checked.flow", CHECKED_FLOW);
    factory.write("solo.json", SOLO);
    factory.ok(&[
        "project",
        "add",
        "bookshop",
        "--repository",
        "api=github:owner/api",
        "--base",
        "main",
    ]);
    factory.ok(&["flow", "add", "quick.flow"]);
    factory.ok(&["flow", "add", "checked.flow"]);
    factory.ok(&["harness", "add", "solo.json"]);
}

// the same with the flow `reviewed`, whose Review runs on kilo in a work on solo; kilo runs one session at a time too
pub fn set_up_checking(factory: &Factory) {
    set_up(factory);
    let reviewed =
        QUICK_FLOW.replace("quick", "reviewed") + "session Review class=strong back=Build\n";
    factory.write("reviewed.flow", &reviewed);
    factory.ok(&["flow", "add", "reviewed.flow"]);
    factory.write("kilo.json", &SOLO.replace("solo", "kilo"));
    factory.ok(&["harness", "add", "kilo.json"]);
    let naming = ["project", "harness", "bookshop", "solo"];
    factory.ok(&[&naming[..], &["--checking", "kilo"]].concat());
}

pub fn filing<'a>(flow: &'a str, harness: &'a str, wait: bool) -> Vec<&'a str> {
    let mut arguments = vec!["work", "file", "bookshop", "--flow", flow];
    arguments.extend(["--harness", harness, "Add price alerts."]);
    arguments.extend(wait.then_some("--wait"));
    arguments
}

#[test]
fn a_work_with_no_free_place_on_its_harness_waits_and_says_so() {
    let factory = Factory::start("session-limit");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let [first, second, third] = ["w1", "w2", "w3"].map(|work| stand_in.of(work));
    for work in [&first, &second, &third] {
        work.then("Build", passed(Vec::new()));
    }
    first.hold();
    second.hold();

    factory.note("solo runs one session at a time: that of w1 runs, and w2 and w3 wait.");
    factory.ok(&filing("quick", "solo", false));
    first.wait_running("Build");
    factory.ok(&filing("quick", "solo", false));
    let mut last = factory.begin(&filing("quick", "solo", true));
    assert_eq!(last.accepted(), "filed w3\n");
    for work in ["w2", "w3"] {
        let show = factory.ok(&["work", "show", work]);
        assert!(show.contains(WAITS), "{show}");
    }
    assert_eq!(
        factory.ok(&["work", "list"]),
        "w1  bookshop  quick  solo  running Build
w2  bookshop  quick  solo  waiting for a free place on solo at Build
w3  bookshop  quick  solo  waiting for a free place on solo at Build
"
    );
    let shown = factory.ok(&["--json", "work", "show", "w2"]);
    assert!(
        shown.contains(r#""status":{"state":"waiting-for-place","step":"Build","harness":"solo"}"#),
        "{shown}"
    );
    let harness = factory.ok(&["harness", "show", "solo"]);
    assert!(
        harness.contains("sessions: 1 of 1\nsession limit: 1 (default 1)\n"),
        "{harness}"
    );
    let harness = factory.ok(&["--json", "harness", "show", "solo"]);
    assert!(harness.contains(r#""sessions_running":1,"#), "{harness}");
    assert_eq!(factory.ok(&["pending"]), "nothing waits for the owner\n");

    factory.note("The session of w1 ends, and w2 alone takes the place.");
    first.release();
    second.wait_running("Build");
    let show = factory.ok(&["work", "show", "w3"]);
    assert!(show.contains(WAITS), "{show}");
    assert!(third.seen().is_empty(), "w3 ran beside w2");

    second.release();
    let run = last.finish(&factory);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    let harness = factory.ok(&["harness", "show", "solo"]);
    assert!(harness.contains("sessions: 0 of 1\n"), "{harness}");
    assert!(stand_in.script_is_spent());
    assert!(stand_in.faults().is_empty());
}

#[test]
fn waiting_works_start_in_the_order_in_which_they_became_ready() {
    let factory = Factory::start("session-limit-order");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let [asking, running, filed] = ["w1", "w2", "w3"].map(|work| stand_in.of(work));
    asking
        .then("Build", question("Which alert?", "the price alert"))
        .then("Build", passed(Vec::new()));
    running
        .then_failure("Build", "the harness has no program")
        .then("Build", passed(Vec::new()));
    filed.then("Build", passed(Vec::new()));
    factory.exits(10, &filing("quick", "solo", true));

    factory.note("w1 waits for the owner and holds no place, so the session of w2 runs. w3 is filed, and then the owner answers w1.");
    running.hold();
    factory.ok(&filing("quick", "solo", false));
    running.wait_running("Build");
    factory.ok(&filing("quick", "solo", false));
    factory.ok(&["answer", "w1", "The price alert."]);
    for work in ["w1", "w3"] {
        let show = factory.ok(&["work", "show", work]);
        assert!(show.contains(WAITS), "{show}");
    }

    factory.note("The session of w2 does not finish and starts fresh before the others, as w2 became ready first. w3 became ready before w1, and starts next.");
    running.release();
    show_until(
        &factory,
        "status: waiting for the owner's consent at Approve\n",
    );
    let order: Vec<String> = stand_in.seen().into_iter().map(|seen| seen.work).collect();
    assert_eq!(order, ["w1", "w2", "w2", "w3", "w1"]);
    assert!(stand_in.script_is_spent());
    assert!(stand_in.faults().is_empty());
}

#[test]
fn after_an_outage_the_place_goes_to_the_work_ready_first_and_the_next_one_waits_for_it() {
    let factory = Factory::start("session-limit-outage");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let (first, second) = (stand_in.of("w1"), stand_in.of("w2"));
    first
        .then_refusal("Build", "no executor at executor.sock")
        .then_refusal("Build", "still no executor at executor.sock")
        .then("Build", passed(Vec::new()));
    second
        .then_refusal("Build", "no executor at executor.sock")
        .then("Build", passed(Vec::new()));
    first.hold();

    factory.note("No executor takes the orders of w1 and w2. That of w1 failed twice, so its wait for the next try is the longer one.");
    factory.ok(&filing("quick", "solo", false));
    show_until(
        &factory,
        "status: waiting for an executor at Build: still no executor at executor.sock\n",
    );
    factory.ok(&filing("quick", "solo", false));

    factory.note("The executor is back. The place goes to w1, and w2 waits for the place and no longer for an executor.");
    first.wait_running("Build");
    let show = factory.ok(&["work", "show", "w2"]);
    assert!(show.contains(WAITS), "{show}");

    first.release();
    second.wait_running("Build");
    assert!(stand_in.script_is_spent());
    assert!(stand_in.faults().is_empty());
}

#[test]
fn an_operation_runs_while_the_places_of_the_harness_are_taken() {
    let factory = Factory::start("session-limit-operation");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let (running, operating) = (stand_in.of("w1"), stand_in.of("w2"));
    running.then("Build", passed(Vec::new()));
    operating.then("wait-for-checks", passed(Vec::new()));
    running.hold();
    factory.ok(&filing("quick", "solo", false));
    running.wait_running("Build");

    factory
        .note("The session of w1 holds the one place of solo, and w2 on solo walks its operation.");
    factory.exits(0, &filing("checked", "solo", true));
    let harness = factory.ok(&["harness", "show", "solo"]);
    assert!(harness.contains("sessions: 1 of 1\n"), "{harness}");
    running.release();
    assert!(stand_in.faults().is_empty());
}

#[test]
fn a_checking_step_takes_a_place_of_the_checking_harness_and_none_of_the_harness_of_its_work() {
    let factory = Factory::start("session-limit-checking");
    set_up_checking(&factory);
    let stand_in = &factory.stand_in;
    let [first, second, building, last] = ["w1", "w2", "w3", "w4"].map(|work| stand_in.of(work));
    for work in [&first, &second] {
        work.then("Build", passed(Vec::new()))
            .then("Review", passed(Vec::new()));
        factory.exits(10, &filing("reviewed", "solo", true));
    }
    for work in [&building, &last] {
        work.then("Build", passed(Vec::new()));
    }
    let places = |solo: &str, kilo: &str| {
        for (harness, sessions) in [("solo", solo), ("kilo", kilo)] {
            let show = factory.ok(&["harness", "show", harness]);
            assert!(
                show.contains(&format!("\nsessions: {sessions}\n")),
                "{show}"
            );
        }
    };

    factory.note("The session of w3 holds the one place of solo. The Review of w1, a work on solo, runs beside it on kilo.");
    building.hold();
    first.hold();
    factory.ok(&filing("quick", "solo", false));
    building.wait_running("Build");
    factory.ok(&["consent", "w1", "pass"]);
    first.wait_running("Review");
    places("1 of 1", "1 of 1");

    factory.note("The session of w3 ends. The Review of w2 waits for the one place of kilo, while solo is free.");
    building.release();
    show_work_until(
        &factory,
        "w3",
        "status: waiting for the owner's consent at Approve\n",
    );
    factory.ok(&["consent", "w2", "pass"]);
    let show = factory.ok(&["work", "show", "w2"]);
    assert!(
        show.contains("status: waiting for a free place on kilo at Review\nrounds used: "),
        "{show}"
    );
    places("0 of 1", "1 of 1");

    factory.note("w4 is filed on solo while w2, a work on solo too, waits for kilo: no work waits before it for the place of solo, and its session runs.");
    factory.ok(&filing("quick", "solo", false));
    last.wait_running("Build");

    first.release();
    assert!(stand_in.cleaned("w2"), "the Review of w2 never ran");
    assert!(stand_in.script_is_spent());
    assert!(stand_in.faults().is_empty());
}

#[test]
fn a_session_step_that_cannot_start_yet_gives_its_place_to_the_next_work() {
    let factory = Factory::start("session-limit-not-yet");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let (first, second) = (stand_in.of("w1"), stand_in.of("w2"));
    let after = Duration::from_secs(3600);
    first.then_end("Build", StepEnd::NotYet { after });
    second.then("Build", passed(Vec::new()));
    second.hold();

    factory.note("The turn of w1 ends before its session starts, and its next one is an hour away: the session of w2 takes the place.");
    factory.ok(&filing("quick", "solo", false));
    first.wait_running("Build");
    let mut waiting = factory.begin(&filing("quick", "solo", true));
    assert_eq!(waiting.accepted(), "filed w2\n");
    second.wait_running("Build");
    let show = factory.ok(&["work", "show", "w1"]);
    assert!(
        show.contains("status: running Build\nrounds used: "),
        "{show}"
    );
    let harness = factory.ok(&["harness", "show", "solo"]);
    assert!(harness.contains("sessions: 1 of 1\n"), "{harness}");

    second.release();
    let run = waiting.finish(&factory);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    assert!(stand_in.script_is_spent());
    assert!(stand_in.faults().is_empty());
}

#[test]
fn a_work_the_owner_ends_while_it_waits_for_a_place_leaves_the_queue() {
    let factory = Factory::start("session-limit-end");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let [first, second, third] = ["w1", "w2", "w3"].map(|work| stand_in.of(work));
    first.then("Build", passed(Vec::new()));
    third.then("Build", passed(Vec::new()));
    first.hold();
    factory.ok(&filing("quick", "solo", false));
    first.wait_running("Build");
    factory.ok(&filing("quick", "solo", false));
    let mut last = factory.begin(&filing("quick", "solo", true));
    assert_eq!(last.accepted(), "filed w3\n");

    factory.note("w2 and w3 wait for the place of w1, and the owner ends w2.");
    let show = factory.ok(&["work", "show", "w2"]);
    assert!(show.contains(WAITS), "{show}");
    let ended = factory.exits(0, &["work", "end", "--wait", "w2"]);
    assert!(ended.contains("status: ended by the owner\n"), "{ended}");
    assert_eq!(stand_in.cancelled("w2"), Some(true));

    factory.note("The session of w1 ends, and w3 takes the place.");
    first.release();
    let run = last.finish(&factory);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    assert!(second.seen().is_empty(), "a step of w2 ran");
    assert!(stand_in.script_is_spent());
    assert!(stand_in.faults().is_empty());
}

#[test]
fn three_sessions_of_a_built_in_harness_run_at_once_and_a_fourth_work_waits() {
    let factory = Factory::start("session-limit-three");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in.hold();
    for _ in 0..3 {
        factory.ok(&filing("quick", "stand-in", false));
    }
    let mut last = factory.begin(&filing("quick", "stand-in", true));
    assert_eq!(last.accepted(), "filed w4\n");
    for work in ["w1", "w2", "w3"] {
        stand_in.of(work).wait_running("Build");
    }

    factory.note("Three sessions run on the stand-in harness, and w4 waits.");
    let show = factory.ok(&["work", "show", "w4"]);
    assert!(
        show.contains("status: waiting for a free place on stand-in at Build\n"),
        "{show}"
    );

    factory.note("They hold up no session on another harness: that of w5 runs on solo.");
    factory.ok(&filing("quick", "solo", false));
    stand_in.of("w5").wait_running("Build");
    let list = factory.ok(&["harness", "list"]);
    assert!(
        list.contains("stand-in     ready  3 of 3  limits unknown\n")
            && list.contains("solo         ready  1 of 1  limits unknown\n"),
        "{list}"
    );

    for _ in 0..5 {
        stand_in.then("Build", passed(Vec::new()));
    }
    stand_in.release();
    let run = last.finish(&factory);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    assert!(stand_in.faults().is_empty());
}
