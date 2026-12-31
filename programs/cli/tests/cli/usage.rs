use serde_json::Value;

use crate::support::{Factory, file, listed, not_passed, passed, question, used};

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

fn filing(flow: &str, wait: bool) -> Vec<&str> {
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
    arguments
}

fn file_work(factory: &Factory, flow: &str, wait: bool) -> String {
    factory.run(&filing(flow, wait)).stdout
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
fn a_parent_shows_its_own_tokens_and_beside_them_those_with_its_child_works() {
    let factory = Factory::start("usage-of-a-parent");
    set_up(&factory);
    let audit = "flow audits\nrounds 1\nsession Audit class=strong children=note\nconsent Approve back=Audit\n";
    factory.write("audits.flow", audit);
    factory.ok(&["flow", "add", "audits.flow"]);
    let stand_in = &factory.stand_in;
    let lists = listed(&["Write one.", "Write two."], Vec::new());
    let audited = used(lists, Some(1000), None);
    stand_in.of("w1").then("Audit", audited);
    for (work, tokens) in [("w2", Some(500)), ("w3", None)] {
        let written = used(passed(Vec::new()), tokens, None);
        stand_in.of(work).then("Write", written);
    }

    factory.note("Before the owner passes the list the work has no child works and shows its own tokens alone.");
    let show = factory.run(&filing("audits", true));
    assert_eq!(show.status, 10, "{}{}", show.stdout, show.stderr);
    let own = "tokens: 1000, repeated sessions 0\n";
    assert!(show.stdout.contains(own), "{}", show.stdout);
    assert!(
        !show.stdout.contains("tokens with child works"),
        "{}",
        show.stdout
    );

    factory.note("One of the two child works has a session of unknown usage. The second number is the sum of what is known.");
    let show = factory.ok(&["consent", "w1", "pass", "--wait"]);
    let both = format!("{own}tokens with child works: 1500\n");
    assert!(show.contains(&both), "{show}");
    let usage = |work: &str| {
        let shown = factory.ok(&["--json", "work", "show", work]);
        serde_json::from_str::<Value>(&shown).unwrap()["ok"]["usage"].take()
    };
    let parent = usage("w1");
    assert_eq!(parent["tokens"], 1000);
    assert_eq!(parent["unknown_sessions"], 0);
    assert_eq!(parent["tokens_with_children"], 1500);
    assert_eq!(usage("w2")["tokens_with_children"], Value::Null);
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
fn a_work_at_an_operation_says_that_it_waits_for_the_spent_request_budget_and_until_when() {
    let factory = Factory::start("usage-budget");
    set_up(&factory);
    factory.write(
        "publish.flow",
        "flow publish\nrounds 1\noperation open-pull-request\n",
    );
    factory.ok(&["flow", "add", "publish.flow"]);
    let stand_in = &factory.stand_in;
    let [publishing, writing, asking] = ["w1", "w2", "w3"].map(|work| stand_in.of(work));
    publishing.hold();
    writing.hold();
    publishing.then("open-pull-request", passed(Vec::new()));
    writing.then("Write", passed(Vec::new()));
    asking.then("Write", question("For whom?", "The readers"));
    let mut first = factory.begin(&filing("publish", true));
    assert_eq!(first.accepted(), "filed w1\n");
    let mut second = factory.begin(&filing("note", true));
    assert_eq!(second.accepted(), "filed w2\n");
    factory.exits(10, &filing("draft", true));
    publishing.wait_running("open-pull-request");
    writing.wait_running("Write");

    factory.note("The hosting answers that no request is left until a reset it names. w1 waits for it at its operation and counts no round. The session of w2 runs on, and w3 waits for the owner as before.");
    // 2100-01-01T00:00:00Z
    stand_in.spend_budget(4_102_444_800);
    let waits = "waiting for the request budget of the hosting at open-pull-request, resets 2100-01-01T00:00:00Z\n";
    let show = factory.ok(&["work", "show", "w1"]);
    let status = format!("status: {waits}rounds used: 0 of 1\n");
    assert!(show.contains(&status), "{show}");
    let shown = factory.ok(&["--json", "work", "show", "w1"]);
    assert!(
        shown.contains(
            r#""status":{"resets_at":4102444800,"state":"waiting-for-budget","step":"open-pull-request"}"#
        ),
        "{shown}"
    );
    let asks = "waiting for the owner's answer at Write\n";
    assert_eq!(
        factory.ok(&["work", "list"]),
        format!(
            "w1  bookshop  publish  stand-in  {waits}w2  bookshop  note  stand-in  running Write\nw3  bookshop  draft  stand-in  {asks}"
        )
    );
    assert_eq!(
        factory.ok(&["pending"]),
        "bookshop w3: Write asks: For whom? (recommended: The readers)\n    factory answer w3 <answer>\n"
    );

    factory.note("The commands that wait for w1 and w2 go on until each has ended.");
    for (work, filing) in [(publishing, first), (writing, second)] {
        work.release();
        let run = filing.finish(&factory);
        assert_eq!(run.status, 0, "{}{}", run.stdout, run.stderr);
        assert_eq!(run.stdout.matches("status: ").count(), 1, "{}", run.stdout);
    }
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
    let owned = "audit (owner)\nbuild (owner)\ndraft (owner)\nfix (owner)\nnote (owner)\nspecification (owner)\n";
    assert_eq!(factory.ok(&["flow", "list"]), owned);
    assert_eq!(
        factory.ok(&["flow", "list", "--project", "bookshop"]),
        "audit (owner)\nbuild (owner)\ndraft (owner)\nfix (owner)\nnote (owner)\nspecification (owner)\ntriage (project)\n"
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
    let note = &json["ok"]["flows"][4];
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
    for listing in [
        &["flow", "list", "--harness", "codx"][..],
        &["flow", "list", "--project", "bookshop", "--harness", "codx"],
    ] {
        let refused = factory.run(listing);
        assert_eq!(
            (refused.status, refused.stderr.as_str()),
            (
                1,
                "factory: refused (unknown-harness): no harness `codx`\n  harness: no harness `codx` (unknown-harness)\n"
            )
        );
    }
}
