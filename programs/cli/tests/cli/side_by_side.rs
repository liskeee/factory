use std::fs;
use std::os::unix::fs::symlink;
use std::time::{Duration, Instant};

use domain::RecordedCommit;
use workflow::{StepEnd, StepOutcome};

use crate::executor::show_until;
use crate::support::{Factory, StandIn, file, not_passed, passed, question, used};

const QUICK_FLOW: &str = "flow quick
rounds 1
session Build class=standard
consent Approve back=Build
";

const MERGING_FLOW: &str = "flow merging
rounds 1
session Build class=standard
operation open-pull-request back=Build
operation wait-for-merge
";

fn set_up(factory: &Factory) {
    factory.write("quick.flow", QUICK_FLOW);
    factory.write("merging.flow", MERGING_FLOW);
    factory.ok(&[
        "project",
        "add",
        "bookshop",
        "--repository",
        "api=github:owner/api",
        "--base",
        "main",
    ]);
    factory.ok(&["project", "harness", "bookshop", "stand-in"]);
    factory.ok(&["flow", "add", "quick.flow"]);
    factory.ok(&["flow", "add", "merging.flow"]);
}

fn filing<'a>(flow: &'a str, request: &'a str, wait: bool) -> Vec<&'a str> {
    let mut arguments = vec!["work", "file", "bookshop", "--flow", flow, request];
    arguments.extend(wait.then_some("--wait"));
    arguments
}

const NO_FAULTS: Vec<String> = Vec::new();

fn not_yet(after: Duration) -> StepEnd {
    StepEnd::NotYet { after }
}

// the visit of each poll of Wait for merge
fn polls(work: &StandIn) -> Vec<u32> {
    work.seen()
        .iter()
        .filter(|request| request.step == "wait-for-merge")
        .map(|request| request.visit)
        .collect()
}

// what the store recorded of the Build of w1, in order
fn records_of_build(factory: &Factory) -> Vec<String> {
    let log = ["log", "--reverse", "--format=%s"];
    factory
        .git("data/factory/workspace", &log)
        .lines()
        .filter_map(|line| line.split_once(": w1 Build visit 1 "))
        .map(|(_, record)| record.to_string())
        .collect()
}

// the lines of the history of w1 that tell of a session
fn sessions_of(show: &str) -> Vec<&str> {
    show.lines()
        .filter_map(|line| line.strip_prefix("  Build visit 1: "))
        .collect()
}

#[test]
fn a_work_filed_while_the_session_of_another_runs_walks_beside_it() {
    let factory = Factory::start("side-by-side");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let (first, second) = (stand_in.of("w1"), stand_in.of("w2"));
    first.then("Build", passed(Vec::new()));
    second.then("Build", passed(Vec::new()));
    first.hold();

    factory
        .note("The session of w1 runs; the owner files w2, which walks to its consent meanwhile.");
    let mut waiting = factory.begin(&filing("quick", "Add price alerts.", true));
    assert_eq!(waiting.accepted(), "filed w1\n");
    first.wait_running("Build");
    let filed = factory.exits(10, &filing("quick", "Add stock alerts.", true));
    assert!(filed.starts_with("filed w2\n"), "{filed}");
    assert!(
        filed.contains("status: waiting for the owner's consent at Approve\n"),
        "{filed}"
    );
    let show = factory.ok(&["work", "show", "w1"]);
    assert!(show.contains("status: running Build\n"), "{show}");

    factory.note("The session of w1 ends, and w1 walks to its consent too.");
    first.release();
    let run = waiting.finish(&factory);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout
            .contains("status: waiting for the owner's consent at Approve\n"),
        "{}",
        run.stdout
    );
    assert!(stand_in.script_is_spent());
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

#[test]
fn a_work_is_polled_and_ends_while_others_wait_for_the_owner_and_a_session_runs() {
    let factory = Factory::start("side-by-side-poll");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let [asking, stopped, merging, running] =
        ["w1", "w2", "w3", "w4"].map(|work| stand_in.of(work));
    asking.then("Build", question("Which alert?", "the price alert"));
    stopped.then(
        "Build",
        not_passed("build.md", vec![file("build.md", "It does not build.\n")]),
    );
    merging
        .then("Build", passed(Vec::new()))
        .then_refusal("open-pull-request", "no executor at executor.sock")
        .then("open-pull-request", passed(Vec::new()))
        .then_end("wait-for-merge", not_yet(Duration::from_millis(100)))
        .then_end("wait-for-merge", not_yet(Duration::from_millis(100)))
        .then("wait-for-merge", passed(Vec::new()));
    running.then("Build", question("Which page?", "the price page"));

    factory.note("w1 asks the owner and w2 stops.");
    factory.exits(10, &filing("merging", "Add price alerts.", true));
    factory.exits(11, &filing("merging", "Add stock alerts.", true));

    factory.note("The session of w4 runs while w3 waits for the merge of its pull request, which no executor pushes at first and which is polled twice before it is merged.");
    // the session of w3 goes on only once that of w4 runs, so w4 runs through every poll of w3
    merging.hold();
    running.hold();
    factory.ok(&filing("merging", "Add a wish list.", false));
    let mut last = factory.begin(&filing("merging", "Add a gift card.", true));
    assert_eq!(last.accepted(), "filed w4\n");
    running.wait_running("Build");
    merging.release();
    assert!(
        stand_in.cleaned("w3"),
        "w3 did not end while the session of w4 ran"
    );
    assert_eq!(
        polls(&merging),
        [1, 1, 1],
        "two polls found the pull request open and the third found it merged"
    );
    let show = factory.ok(&["work", "show", "w3"]);
    assert!(show.contains("status: ended\n"), "{show}");
    let show = factory.ok(&["work", "show", "w4"]);
    assert!(show.contains("status: running Build\n"), "{show}");
    assert_eq!(
        factory.ok(&["pending"]),
        "bookshop w1: Build asks: Which alert? (recommended: the price alert)
    factory answer w1 <answer>
bookshop w2: stopped at Build: a step did not pass and the flow names no step to go back to
    factory work retry w2
    factory work back w2 --to <step> --remark <remark>
    factory work end w2
"
    );

    running.release();
    assert_eq!(last.finish(&factory).status, 10);
    assert!(stand_in.script_is_spent());
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

#[test]
fn each_of_two_works_that_wait_for_a_merge_is_polled_at_its_own_interval() {
    let factory = Factory::start("side-by-side-intervals");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let (first, second) = (stand_in.of("w1"), stand_in.of("w2"));
    for work in [&first, &second] {
        work.then("Build", passed(Vec::new()))
            .then("open-pull-request", passed(Vec::new()));
    }
    first.then_end("wait-for-merge", not_yet(Duration::from_secs(3600)));
    second
        .then_end("wait-for-merge", not_yet(Duration::from_millis(100)))
        .then_end("wait-for-merge", not_yet(Duration::from_millis(100)))
        .then("wait-for-merge", passed(Vec::new()));

    factory.note("The next poll of w1 is an hour away; w2 is filed, walks and is polled until its pull request is merged.");
    factory.ok(&filing("merging", "Add price alerts.", false));
    first.wait_running("wait-for-merge");
    factory.ok(&filing("merging", "Add stock alerts.", false));
    assert!(stand_in.cleaned("w2"), "w2 did not end");
    assert_eq!(polls(&second), [1, 1, 1]);
    assert_eq!(polls(&first), [1], "w1 was polled before its hour was over");
    let show = factory.ok(&["work", "show", "w1"]);
    assert!(show.contains("status: running wait-for-merge\n"), "{show}");
    assert!(stand_in.script_is_spent());
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

#[test]
fn neither_an_operation_nor_the_cleanup_of_a_work_holds_another() {
    let factory = Factory::start("side-by-side-operation");
    set_up(&factory);
    factory.write(
        "checked.flow",
        "flow checked\nrounds 1\noperation wait-for-checks\n",
    );
    factory.ok(&["flow", "add", "checked.flow"]);
    let stand_in = &factory.stand_in;
    let [ended, operating, filed] = ["w1", "w2", "w3"].map(|work| stand_in.of(work));
    ended.then("Build", question("Which alert?", "the price alert"));
    operating.then("wait-for-checks", passed(Vec::new()));
    filed.then("Build", passed(Vec::new()));
    factory.exits(10, &filing("quick", "Add price alerts.", true));

    factory.note("The cleanup of w1, which the owner ended, and the operation of w2 take long; w3, filed meanwhile, runs its session.");
    stand_in.hold_cleanups(true);
    operating.hold();
    factory.ok(&["work", "end", "w1"]);
    assert!(stand_in.cleaned("w1"), "the cleanup of w1 never began");
    factory.ok(&filing("checked", "Add stock alerts.", false));
    operating.wait_running("wait-for-checks");
    factory.ok(&filing("quick", "Add a wish list.", false));
    filed.wait_running("Build");
    let shown = factory.ok(&["--json", "work", "show", "w1"]);
    assert!(shown.contains(r#""cleaned":false"#), "{shown}");
    let show = factory.ok(&["work", "show", "w2"]);
    assert!(show.contains("status: running wait-for-checks\n"), "{show}");

    factory.note("Both end, and w2 has walked its flow.");
    stand_in.hold_cleanups(false);
    operating.release();
    assert!(stand_in.cleaned("w2"), "w2 did not end");
    // a cleanup in flight was started once, whatever woke the engine meanwhile
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

#[test]
fn ending_a_work_stops_its_session_alone_and_cleans_up_beside_the_session_of_another() {
    let factory = Factory::start("side-by-side-end");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let (first, second) = (stand_in.of("w1"), stand_in.of("w2"));
    second.then("Build", passed(Vec::new()));
    stand_in.hold();
    factory.ok(&filing("quick", "Add price alerts.", false));
    let mut waiting = factory.begin(&filing("quick", "Add stock alerts.", true));
    assert_eq!(waiting.accepted(), "filed w2\n");
    first.wait_running("Build");
    second.wait_running("Build");

    factory.note("Two sessions run; the owner ends w1.");
    let ended = factory.exits(0, &["work", "end", "--wait", "w1"]);
    assert!(ended.contains("status: ended by the owner\n"), "{ended}");
    let shown = factory.ok(&["--json", "work", "show", "w1"]);
    assert!(
        shown.contains(r#""status":{"cleaned":true,"outcome":"cancelled","state":"ended"}"#),
        "end --wait returns once the cleanup is recorded: {shown}"
    );
    assert!(
        stand_in.stopped("w1") && !stand_in.stopped("w2"),
        "the session of w1 is stopped, and no other"
    );
    assert_eq!(
        stand_in.faults(),
        NO_FAULTS,
        "the cleanup of w1 begins once its session has ended"
    );
    let show = factory.ok(&["work", "show", "w2"]);
    assert!(show.contains("status: running Build\n"), "{show}");

    factory.note("The session of w2 ends by itself, and w2 walks on.");
    stand_in.release();
    let run = waiting.finish(&factory);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    assert!(stand_in.script_is_spent());
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

#[test]
fn a_work_whose_step_runs_gets_no_second_step_whatever_wakes_the_engine() {
    let factory = Factory::start("side-by-side-one-step");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let (first, second) = (stand_in.of("w1"), stand_in.of("w2"));
    first.then("Build", passed(Vec::new()));
    second.then("Build", passed(Vec::new()));
    first.hold();
    let mut waiting = factory.begin(&filing("quick", "Add price alerts.", true));
    assert_eq!(waiting.accepted(), "filed w1\n");
    first.wait_running("Build");

    factory.note("While the session of w1 runs, a remark to it, lists of the works and the filing of w2 wake the engine.");
    factory.ok(&["work", "remark", "w1", "Start from the old alert."]);
    for _ in 0..200 {
        let listed = factory.command(&["work", "list"]).output().unwrap();
        assert!(listed.status.success());
    }
    factory.exits(10, &filing("quick", "Add stock alerts.", true));
    assert_eq!(
        first.seen().len(),
        1,
        "the engine ordered the Build of w1 once"
    );
    assert_eq!(stand_in.faults(), NO_FAULTS);

    first.release();
    assert_eq!(waiting.finish(&factory).status, 10);
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

#[test]
fn every_work_that_is_ready_as_the_engine_starts_runs_its_step_with_no_command_of_the_owner() {
    let factory = Factory::start("side-by-side-ready");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in.hold();
    factory.ok(&filing("quick", "Add price alerts.", false));
    factory.ok(&filing("quick", "Add stock alerts.", false));
    stand_in.of("w1").wait_running("Build");
    stand_in.of("w2").wait_running("Build");

    factory.note("An engine starts on the store as a crash leaves it, with both works at their Build, and no client speaks to it.");
    factory.git("data", &["clone", "--quiet", "factory/workspace", "again"]);
    let again = StandIn::default();
    again.hold();
    let options = factory_engine::Options {
        instance: "main".into(),
        workspace: factory.path("data/again"),
        works: factory.path("state/factory/works"),
        configuration: factory.path("config/factory"),
        channel: factory.path("run/again/engine.sock"),
    };
    let engine = factory_engine::start(options, again.clone()).unwrap();
    again.of("w1").wait_running("Build");
    again.of("w2").wait_running("Build");
    // it writes in the root of the scenario no more
    again.release();
    engine.stop();
    engine.wait().unwrap();
}

#[test]
fn a_work_whose_order_is_refused_is_ordered_again_by_itself_after_waits_that_double() {
    let factory = Factory::start("side-by-side-refused");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let (first, second) = (stand_in.of("w1"), stand_in.of("w2"));
    // the refusals leave waits of 1, 2 and 4 seconds: time for the command to find the reason of the first two, and for
    // the session of w2 to start within the last, also on a machine under load
    first
        .then_refusal("Build", "no executor at executor.sock")
        .then_refusal("Build", "no executor at executor.sock")
        .then_refusal("Build", "the disk of the machine is full")
        .then("Build", passed(Vec::new()));
    second.then("Build", passed(Vec::new()));
    first.hold();

    factory.note("No executor takes the order of w1, and the waiting command says so.");
    let filed_at = Instant::now();
    let filed = factory.exits(12, &filing("quick", "Add price alerts.", true));
    assert!(
        filed.contains(
            "status: waiting for an executor at Build: no executor at executor.sock\nrounds used: "
        ),
        "{filed}"
    );
    assert_eq!(factory.ok(&["pending"]), "nothing waits for the owner\n");

    factory.note("The third order of w1 is refused too, and its status gives the last reason. No session is recorded.");
    show_until(
        &factory,
        "status: waiting for an executor at Build: the disk of the machine is full\nrounds used: ",
    );
    let harness = factory.ok(&["harness", "show", "stand-in"]);
    assert!(harness.contains("sessions: 0 of 3\n"), "{harness}");

    factory.note("w2 is filed and walks meanwhile.");
    factory.exits(10, &filing("quick", "Add stock alerts.", true));
    assert_eq!(stand_in.seen()[0].work, "w2", "w2 walked only once w1 ran");

    factory.note("The fourth order is taken: the session of w1 runs with no command of the owner.");
    show_until(
        &factory,
        "status: running Build\nsession: Build visit 1, standard, first, ",
    );
    assert!(
        filed_at.elapsed() >= Duration::from_secs(7),
        "the waits of 1, 2 and 4 seconds were not held"
    );
    first.release();
    show_until(
        &factory,
        "status: waiting for the owner's consent at Approve\n",
    );
    assert_eq!(records_of_build(&factory), ["session started", "passed"]);
    assert!(stand_in.script_is_spent());
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

#[test]
fn a_step_that_fails_once_its_session_is_recorded_starts_fresh_twice_and_then_stops() {
    let factory = Factory::start("side-by-side-failed");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    for _ in 0..3 {
        stand_in.then_failure("Build", "the harness has no program");
    }

    factory.note("The order of w1 fails each time its session was recorded as started.");
    let stopped = factory.exits(11, &filing("quick", "Add price alerts.", true));
    assert!(
        stopped.contains(
            "status: stopped at Build: the step did not finish after 2 fresh starts: the harness has no program\ntakes: retry, back, end\nrounds used: "
        ),
        "{stopped}"
    );
    let sessions = sessions_of(&stopped);
    let reasons = ["first", "fresh start", "fresh start"];
    assert_eq!(sessions.len(), reasons.len(), "{stopped}");
    for (session, reason) in sessions.iter().zip(reasons) {
        assert!(
            session.starts_with(&format!(
                "a session did not finish: the harness has no program; session standard, {reason}, "
            )),
            "{stopped}"
        );
    }
    let harness = factory.ok(&["harness", "show", "stand-in"]);
    assert!(harness.contains("sessions: 0 of 3\n"), "{harness}");
    let pending = factory.ok(&["pending"]);
    assert!(pending.contains("factory work retry w1\n"), "{pending}");
    assert_eq!(
        records_of_build(&factory),
        ["session started", "did not finish"].repeat(3)
    );
    assert!(stand_in.script_is_spent());
}

#[test]
fn a_step_whose_thread_dies_ends_its_session_and_starts_fresh() {
    let factory = Factory::start("side-by-side-death");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in
        .then_death("Build")
        .then("Build", passed(Vec::new()));

    factory.note("The thread of the first Build of w1 dies, and the engine goes on.");
    let walked = factory.exits(10, &filing("quick", "Add price alerts.", true));
    let sessions = sessions_of(&walked);
    assert!(
        matches!(
            sessions.as_slice(),
            [died, passed, ..] if died.starts_with(
                "a session did not finish: the thread of the step died: the stand-in died at Build of w1; session standard, first, "
            ) && passed.starts_with("passed; session standard, fresh start, ")
        ),
        "{walked}"
    );
    assert_eq!(
        records_of_build(&factory),
        [
            "session started",
            "did not finish",
            "session started",
            "passed"
        ],
        "no session starts over one whose end is not recorded"
    );
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

#[test]
fn a_handover_the_engine_refuses_ends_the_session_as_unfinished_with_its_usage() {
    let factory = Factory::start("side-by-side-handover");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let foreign = StepOutcome {
        commits: vec![RecordedCommit {
            repository: "web".into(),
            commit: "1".repeat(40),
        }],
        ..passed(Vec::new())
    };
    stand_in
        .then("Build", used(foreign, Some(1500), None))
        .then("Build", passed(Vec::new()));

    factory
        .note("The first Build of w1 hands over a commit in a repository that w1 does not write.");
    let walked = factory.exits(10, &filing("quick", "Add price alerts.", true));
    let refused = sessions_of(&walked)[0];
    assert!(
        refused.starts_with(
            "a session did not finish: work `w1` does not write into repository `web`; session standard "
        ) && refused.ends_with(", 1500 tokens"),
        "{walked}"
    );
    assert!(stand_in.script_is_spent());
}

#[test]
fn the_owner_ends_a_work_that_waits_for_an_executor_and_no_step_of_it_is_ordered_again() {
    let factory = Factory::start("side-by-side-refused-end");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let (first, second) = (stand_in.of("w1"), stand_in.of("w2"));
    first.then_refusal("Build", "no executor at executor.sock");
    second
        .then_refusal("Build", "no executor at executor.sock")
        .then("Build", passed(Vec::new()));
    factory.exits(12, &filing("quick", "Add price alerts.", true));

    factory.note("The owner ends w1 while it waits for its next try.");
    let ended = factory.exits(0, &["work", "end", "--wait", "w1"]);
    assert!(ended.contains("status: ended by the owner\n"), "{ended}");
    assert_eq!(stand_in.cancelled("w1"), Some(true));

    factory.note("w2 is filed after it, refused as w1 was and walks after its wait, so that of w1 is over too.");
    factory.exits(12, &filing("quick", "Add stock alerts.", true));
    second.wait_running("Build");
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

#[test]
fn a_work_whose_files_cannot_be_read_waits_alone_and_goes_on_once_they_can() {
    let factory = Factory::start("side-by-side-unreadable");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let (first, second) = (stand_in.of("w1"), stand_in.of("w2"));
    first
        .then("Build", question("Which alert?", "the price alert"))
        .then("Build", passed(Vec::new()));
    second.then("Build", passed(Vec::new()));
    factory.exits(10, &filing("quick", "Add price alerts.", true));

    factory.note("A file of w1 becomes a link to itself, which the store lists and cannot read.");
    let steps = factory.path("data/factory/workspace/works/w1/steps");
    let looped = steps.join("alert.md");
    fs::create_dir_all(&steps).unwrap();
    symlink("alert.md", &looped).unwrap();
    let answered = factory.exits(12, &["answer", "--wait", "w1", "The price alert."]);
    assert!(
        answered.contains(
            "status: waiting for an executor at Build: Too many levels of symbolic links (os error 40)\n"
        ),
        "{answered}"
    );

    factory.note("w2, filed after it, walks, and the list of the works says why w1 does not.");
    factory.exits(10, &filing("quick", "Add stock alerts.", true));
    let listed = factory.ok(&["work", "list"]);
    assert!(
        listed.starts_with(
            "w1  bookshop  quick  stand-in  waiting for an executor at Build: Too many levels of symbolic links (os error 40)\n"
        ),
        "{listed}"
    );

    factory.note("The file can be read again, and w1 goes on with no command of the owner.");
    fs::remove_file(&looped).unwrap();
    fs::write(&looped, "The alert.\n").unwrap();
    show_until(
        &factory,
        "status: waiting for the owner's consent at Approve\n",
    );
    assert!(stand_in.script_is_spent());
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

#[test]
fn a_cleanup_whose_thread_dies_is_recorded_as_one_that_did_not_finish() {
    let factory = Factory::start("side-by-side-cleanup-death");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in.then("Build", question("Which alert?", "the price alert"));
    stand_in.die_at_cleanup();
    factory.exits(10, &filing("quick", "Add price alerts.", true));

    factory.note("The owner ends the work, and the thread of its cleanup dies.");
    factory.exits(0, &["work", "end", "--wait", "w1"]);
    let left = "cleanup left: the cleanup did not finish: the stand-in died at the cleanup of w1\n";
    show_until(&factory, &format!("status: ended by the owner\n{left}"));
    // nobody knows whether the executor removed the files, so it was asked for them once more
    let recorded = factory.changes();
    let cleanups = recorded
        .lines()
        .filter(|line| line.contains("work-cleaned-up"));
    assert_eq!(cleanups.count(), 2, "{recorded}");
    assert_eq!(stand_in.faults(), NO_FAULTS);
}
