use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use domain::{Cause, StartReason};
use workflow::{Start, StepEnd};

use crate::executor::show_until;
use crate::session_limit::{filing, set_up};
use crate::support::{Factory, passed};

const SPENT: &str = "the usage limit is reached";

// the end of a session that the limit of its harness cut, with the reset the harness named
pub fn cut(resets_at: Option<u64>) -> StepEnd {
    StepEnd::Unfinished {
        reason: SPENT.into(),
        known: true,
        usage: None,
        stop: None,
        cause: Some(Cause::Limit { resets_at }),
    }
}

// the time this many seconds from now, in seconds since the Unix epoch
pub fn seconds_ahead(seconds: u64) -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    now.as_secs() + seconds
}

#[test]
fn every_session_on_a_limited_harness_waits_for_its_reset_and_nothing_else_does() {
    let factory = Factory::start("hold-limit");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let [limited, waiting, other, operating] =
        ["w1", "w2", "w3", "w4"].map(|work| stand_in.of(work));
    // 2100-01-01T00:00:00Z
    limited.then_end("Build", cut(Some(4_102_444_800)));
    other.then("Build", passed(Vec::new()));
    operating.then("wait-for-checks", passed(Vec::new()));
    // the stand-in sees no order it has no result for: these would let it see a session that starts within the limit
    limited.then("Build", passed(Vec::new()));
    waiting.then("Build", passed(Vec::new()));

    factory.note("The limit of the stand-in harness cuts the session of w1. The work waits for the reset the harness named, and uses no round.");
    factory.ok(&filing("quick", "stand-in", false));
    const WAITS: &str =
        "waiting for the limit of stand-in to pass at Build, resets 2100-01-01T00:00:00Z\n";
    let show = show_until(&factory, &format!("status: {WAITS}rounds used: 0 of 1\n"));
    assert!(
        show.contains(&format!(
            "  Build visit 1: a session did not finish: {SPENT}; session standard, first, "
        )),
        "{show}"
    );
    let shown = factory.ok(&["--json", "work", "show", "w1"]);
    assert!(
        shown.contains(
            r#""status":{"state":"waiting-for-limit","step":"Build","harness":"stand-in","resets_at":4102444800}"#
        ),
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
            "w1  bookshop  quick  stand-in  {WAITS}w2  bookshop  quick  stand-in  {WAITS}w3  "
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

    factory.note("The limit of solo cuts the session of w1 and passes 2 seconds later. The owner sends no command.");
    let resets_at = seconds_ahead(2);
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
    let started: Vec<_> = stand_in
        .seen()
        .into_iter()
        .map(|seen| (seen.work, seen.start_reason, seen.start))
        .collect();
    let interrupted = SPENT.to_string();
    assert_eq!(
        started,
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
            r#""status":{"state":"waiting-for-limit","step":"Build","harness":"stand-in","resets_at":null}"#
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
