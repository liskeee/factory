use serde_json::Value;

use crate::support::{Factory, file, not_passed, passed, used};

const DRAFT_FLOW: &str = "flow draft
rounds 2
session Write class=standard
session Check class=strong back=Write
consent Approve back=Write
";

const NOTE_FLOW: &str = "flow note
rounds 1
session Write class=fast
";

fn set_up(factory: &Factory) {
    factory.write("draft.flow", DRAFT_FLOW);
    factory.write("note.flow", NOTE_FLOW);
    factory.note("The owner sets up the project and two flows.");
    factory.ok(&[
        "project",
        "add",
        "bookshop",
        "--repository",
        "api=github:owner/api",
        "--base",
        "main",
    ]);
    factory.ok(&["flow", "add", "draft.flow"]);
    factory.ok(&["flow", "add", "note.flow"]);
}

fn file_work(factory: &Factory, flow: &str, wait: bool) -> String {
    let mut arguments = vec![
        "work",
        "file",
        "bookshop",
        "--flow",
        flow,
        "--harness",
        "stand-in",
        "--read-only",
        "api",
    ];
    if wait {
        arguments.push("--wait");
    }
    arguments.push("Write it down.");
    factory.run(&arguments).stdout
}

fn line<'a>(show: &'a str, start: &str) -> &'a str {
    show.lines()
        .map(str::trim_start)
        .find(|line| line.starts_with(start))
        .unwrap_or_else(|| panic!("no line {start} in {show}"))
}

#[test]
fn each_session_is_recorded_with_its_step_and_the_work_shows_its_totals() {
    let factory = Factory::start("usage-of-a-work");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let draft = || vec![file("draft.md", "# Draft\n")];
    stand_in
        .then("Write", used(passed(draft()), Some(1000), Some(300)))
        .then(
            "Check",
            used(
                not_passed("check.md", vec![file("check.md", "Too short.\n")]),
                None,
                None,
            ),
        )
        .then("Write", used(passed(draft()), Some(500), Some(320)))
        .then("Check", used(passed(Vec::new()), Some(200), None));

    factory.note(
        "The owner files a draft work. Its first Check session reports no usage, and Check sends the work back once.",
    );
    assert_eq!(
        factory
            .run(&[
                "work",
                "file",
                "bookshop",
                "--flow",
                "draft",
                "--harness",
                "stand-in",
                "--read-only",
                "api",
                "--wait",
                "Write it down.",
            ])
            .status,
        10
    );
    let show = factory.ok(&["work", "show", "w1"]);
    let first = line(&show, "Write visit 1:");
    assert!(
        first.starts_with(
            "Write visit 1: passed (steps/draft.md); session standard claude-haiku-5-5, first, "
        ) && first.ends_with(" s, 1000 tokens, context 300"),
        "{first}"
    );
    let check = line(&show, "Check visit 1:");
    assert!(check.ends_with(" s, tokens unknown"), "{check}");
    assert!(
        line(&show, "Write visit 2:").contains(", round, "),
        "{show}"
    );
    assert!(
        show.contains("tokens: at least 1700 (1 session unknown), repeated sessions 700\n"),
        "{show}"
    );
    assert!(line(&show, "session time: ").ends_with(" s"), "{show}");
    assert!(line(&show, "work time: ").ends_with(" s"), "{show}");
    assert!(
        show.contains("outcome: 1 rounds sent back, 0 consents not passed, 0 red checks, 0 pull requests merged without a fix\n"),
        "{show}"
    );
    assert!(
        !show.contains("\nsession: "),
        "no session runs while the work waits for consent: {show}"
    );

    let json: Value = serde_json::from_str(&factory.ok(&["work", "show", "w1", "--json"])).unwrap();
    let work = &json["ok"];
    let session = &work["history"][0]["session"];
    assert_eq!(session["harness"], "stand-in");
    assert_eq!(session["reason"], "first");
    assert_eq!(session["context_at_start"], 300);
    assert!(work["history"][1]["session"]["tokens"].is_null());
    assert_eq!(work["usage"]["unknown_sessions"], 1);
    assert_eq!(work["usage"]["repeated_tokens"], 700);
    assert!(work["usage"]["tokens_with_children"].is_null());
    assert_eq!(work["outcome"]["rounds_back"], 1);
    assert!(work["session"].is_null());

    factory.note("The owner fails the consent once, which the outcome counts.");
    stand_in.then("Write", used(passed(draft()), Some(50), None));
    stand_in.then("Check", used(passed(Vec::new()), Some(50), None));
    factory.exits(
        10,
        &[
            "consent",
            "w1",
            "fail",
            "--remark",
            "Shorter, please.",
            "--wait",
        ],
    );
    let show = factory.ok(&["work", "show", "w1"]);
    assert!(show.contains(", 1 consents not passed, "), "{show}");
}

#[test]
fn the_state_of_a_work_shows_its_running_session_with_the_last_running_total() {
    let factory = Factory::start("usage-running");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in.hold();
    stand_in.then("Write", used(passed(Vec::new()), Some(40), None));
    file_work(&factory, "note", false);
    stand_in.wait_running("Write");

    factory.note("While the session runs, the owner looks at the work before and after a running total arrives.");
    let show = factory.ok(&["work", "show", "w1"]);
    let running = line(&show, "session: ");
    assert!(
        running.starts_with("session: Write visit 1, fast, first, ") && running.ends_with(" s"),
        "{running}"
    );
    stand_in.progress(1234);
    let show = factory.ok(&["work", "show", "w1"]);
    assert!(
        line(&show, "session: ").ends_with(" s, 1234 tokens so far"),
        "{show}"
    );
    let json: Value = serde_json::from_str(&factory.ok(&["work", "show", "w1", "--json"])).unwrap();
    assert_eq!(json["ok"]["session"]["tokens"], 1234);
    assert_eq!(json["ok"]["session"]["class"], "fast");
    stand_in.release();
}

#[test]
fn each_of_two_running_sessions_shows_the_running_total_of_its_own_work() {
    let factory = Factory::start("usage-running-two");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in.hold();
    file_work(&factory, "note", false);
    file_work(&factory, "note", false);
    let (first, second) = (stand_in.of("w1"), stand_in.of("w2"));
    first.wait_running("Write");
    second.wait_running("Write");

    factory.note("Two sessions run at once, and each reports a running total.");
    first.progress(1500);
    second.progress(900);
    for (work, total) in [("w1", "1500"), ("w2", "900")] {
        let show = factory.ok(&["work", "show", work]);
        assert!(
            line(&show, "session: ").ends_with(&format!(" s, {total} tokens so far")),
            "{show}"
        );
    }
    // both sessions are stopped, so no thread of the scenario runs on
    factory.ok(&["work", "end", "--wait", "w1"]);
    factory.ok(&["work", "end", "--wait", "w2"]);
}

#[test]
fn a_work_that_waits_out_a_spent_request_budget_says_so_and_until_when() {
    let factory = Factory::start("usage-budget");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in.hold();
    stand_in.then("Write", passed(Vec::new()));
    file_work(&factory, "note", false);
    stand_in.wait_running("Write");

    factory.note("The hosting answers that no request is left until a reset it names; the work waits for it and counts no round.");
    stand_in.spend_budget(1_796_114_412);
    let show = factory.ok(&["work", "show", "w1"]);
    assert!(
        show.contains(
            "waiting for the request budget of the hosting at Write, resets 2026-12-01T08:40:12Z"
        ),
        "{show}"
    );
    let json: Value = serde_json::from_str(&factory.ok(&["work", "show", "w1", "--json"])).unwrap();
    assert_eq!(json["ok"]["status"]["state"], "waiting-for-budget");
    assert_eq!(json["ok"]["status"]["resets_at"], 1_796_114_412_u64);
    assert_eq!(factory.ok(&["pending"]), "nothing waits for the owner\n");
    stand_in.release();
}

#[test]
fn the_list_of_flows_shows_the_usual_cost_of_three_walked_works_on_one_harness() {
    let factory = Factory::start("usage-flows");
    set_up(&factory);
    factory.write(
        "triage.flow",
        "flow triage\nrounds 1\nsession Sort class=fast\n",
    );
    factory.ok(&["flow", "add", "--project", "bookshop", "triage.flow"]);
    let stand_in = &factory.stand_in;

    factory.note(
        "Without a project the list names the owner's flows alone, the library's among them.",
    );
    let owned = "build (owner)\ndraft (owner)\nfix (owner)\nnote (owner)\nspecification (owner)\n";
    assert_eq!(factory.ok(&["flow", "list"]), owned);
    assert_eq!(
        factory.ok(&["flow", "list", "--project", "bookshop"]),
        "build (owner)\ndraft (owner)\nfix (owner)\nnote (owner)\nspecification (owner)\ntriage (project)\n"
    );

    for tokens in [Some(100), Some(300)] {
        stand_in.then("Write", used(passed(Vec::new()), tokens, Some(20)));
        file_work(&factory, "note", true);
    }
    let list = factory.ok(&[
        "flow",
        "list",
        "--project",
        "bookshop",
        "--harness",
        "stand-in",
    ]);
    assert!(list.contains("note (owner)\n  no data\n"), "{list}");

    factory.note("A third work walks the note flow, with a usage its harness does not know.");
    stand_in.then("Write", used(passed(Vec::new()), None, None));
    file_work(&factory, "note", true);
    let list = factory.ok(&[
        "flow",
        "list",
        "--project",
        "bookshop",
        "--harness",
        "stand-in",
    ]);
    assert!(
        list.contains(
            "note (owner)\n  3 works on stand-in\n  tokens: median 200, range 100 to 300, 1 works unknown\n  session time: median "
        ),
        "{list}"
    );
    assert!(
        list.contains("  rounds sent back: median 0, range 0 to 0\n"),
        "{list}"
    );
    assert!(
        list.contains("  context at start: median 20, range 20 to 20, 1 sessions unknown\n"),
        "{list}"
    );
    assert!(list.contains("draft (owner)\n  no data\n"), "{list}");
    assert!(
        factory
            .ok(&[
                "flow",
                "list",
                "--project",
                "bookshop",
                "--harness",
                "codex"
            ])
            .contains("note (owner)\n  no data\n")
    );

    let json: Value = serde_json::from_str(&factory.ok(&[
        "flow",
        "list",
        "--project",
        "bookshop",
        "--harness",
        "stand-in",
        "--json",
    ]))
    .unwrap();
    let note = &json["ok"]["flows"][3];
    assert_eq!(note["flow"], "note");
    assert_eq!(note["works"], 3);
    assert_eq!(note["cost"]["tokens"]["unknown_works"], 1);
    assert_eq!(note["cost"]["context_at_start"]["unknown_sessions"], 1);
    assert!(json["ok"]["flows"][0]["cost"].is_null());

    factory.note("The cost is counted for one harness and one project, so a harness named with no project shows none.");
    let on_stand_in = ["flow", "list", "--harness", "stand-in"];
    assert_eq!(factory.ok(&on_stand_in), owned);

    let refused = factory.run(&["flow", "list", "--project", "nowhere"]);
    assert_eq!(refused.status, 1);
    assert!(
        refused.stderr.contains("unknown-project"),
        "{}",
        refused.stderr
    );
}
