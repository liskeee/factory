// Child works that stand alone: a step lists them, the engine makes a work of each, and their parent waits for them.

use contracts::Request;
use serde_json::{Value, json};

use crate::executor::{PASSED, scene_file, scene_of, show_until, show_work_until};
use crate::hold::no_login;
use crate::lifecycle::hook_of_the_store;
use crate::receipts::refusal;
use crate::support::{Factory, file, listed, not_passed, passed, question};

const WAITS: &str = "status: waiting for child works at Audit\n";
const NO_FAULTS: Vec<String> = Vec::new();

// the flow of the child works, and one that lists them with no consent behind the list and one with
fn add_flows(factory: &Factory) {
    for (name, steps) in [
        ("mend", "session Build class=standard\n"),
        (
            "listing",
            "session Audit class=strong children=mend\nsession Report class=fast\n",
        ),
        (
            "asking",
            "session Audit class=strong children=mend\nconsent Approve back=Audit\nsession Report class=fast\n",
        ),
    ] {
        factory.write(name, &format!("flow {name}\nrounds 1\n{steps}"));
        factory.ok(&["flow", "add", name]);
    }
}

fn set_up(factory: &Factory) {
    let project = ["project", "add", "bookshop", "--base", "main"];
    let repository = ["--repository", "api=github:owner/api"];
    factory.ok(&[&project[..], &repository].concat());
    factory.ok(&["project", "harness", "bookshop", "stand-in"]);
    add_flows(factory);
}

fn filing(flow: &str) -> [&str; 6] {
    ["work", "file", "bookshop", "--flow", flow, "Audit it."]
}

// every work there is, in order
fn works(factory: &Factory) -> Vec<String> {
    let list = factory.ok(&["work", "list", "--all"]);
    let names = list
        .lines()
        .filter_map(|line| line.split_whitespace().next());
    names.map(String::from).collect()
}

#[test]
fn a_parent_waits_until_its_child_works_have_ended_while_one_asks_and_the_other_goes_on() {
    let factory = Factory::start("children");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let [parent, asking, other] = ["w1", "w2", "w3"].map(|work| stand_in.of(work));
    let request = "Fix the list.\n\n\t- it reads the price twice  \r\n";
    let report = vec![file("audit.md", "Two pages read the price twice.\n")];
    parent
        .then("Audit", listed(&[request, "Fix the page."], report))
        .then("Report", passed(Vec::new()));
    asking
        .then("Build", question("Which list?", "the long one"))
        .then("Build", passed(Vec::new()));
    other.then("Build", passed(Vec::new()));
    other.hold();

    factory.note("Audit lists two child works. Both start at once, the first asks the owner, and the parent waits for them.");
    factory.ok(&filing("listing"));
    let asks = "status: waiting for the owner's answer at Build\n";
    show_work_until(&factory, "w2", asks);
    other.wait_running("Build");
    let shown = factory.ok(&["work", "show", "w1"]);
    assert!(shown.contains(WAITS), "{shown}");
    assert!(shown.contains("  Audit visit 1: child works"), "{shown}");
    assert_eq!(
        factory.ok(&["work", "list"]),
        "w1  bookshop  listing  stand-in  waiting for child works at Audit
  w2  bookshop  mend  stand-in  waiting for the owner's answer at Build
  w3  bookshop  mend  stand-in  running Build
"
    );
    let list = factory.ok(&["--json", "work", "list"]);
    let list: Value = serde_json::from_str(&list).unwrap();
    let list = &list["ok"]["works"];
    let status = json!({"state": "waiting-for-children", "step": "Audit"});
    assert_eq!(list[0]["status"], status);
    let parents = [0, 1, 2].map(|at| &list[at]["parent"]);
    assert_eq!(parents, [&Value::Null, &json!("w1"), &json!("w1")]);
    let read = factory.ok(&["work", "read", "w2", "factory/request.md"]);
    assert_eq!(read, request);

    factory.note("The child work waits for the owner under its own number, and the other one ends meanwhile.");
    let pending = factory.ok(&["pending"]);
    assert!(
        pending.starts_with("bookshop w2: Build asks: "),
        "{pending}"
    );
    assert!(
        !pending.contains("w1") && !pending.contains("w3"),
        "{pending}"
    );
    other.release();
    show_work_until(&factory, "w3", "status: ended\n");
    show_until(&factory, WAITS);
    assert_eq!(parent.seen().len(), 1, "no session of w1 runs meanwhile");

    factory.note("After the answer the first one ends too, and the parent walks its next step.");
    factory.ok(&["answer", "w2", "The long one.", "--wait"]);
    show_until(&factory, "status: ended\n");
    let steps = |request: &workflow::StepRequest| (request.step.clone(), request.visit);
    let walked: Vec<_> = parent.seen().iter().map(steps).collect();
    assert_eq!(walked, [("Audit".into(), 1), ("Report".into(), 1)]);
    assert_eq!(works(&factory), ["w1", "w2", "w3"]);
    assert!(stand_in.script_is_spent());
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

#[test]
fn a_consent_behind_the_list_starts_no_child_work_before_the_owner_passes_it() {
    let factory = Factory::start("children-consent");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let parent = stand_in.of("w1");
    parent
        .then("Audit", listed(&["One.", "Two.", "Three."], Vec::new()))
        .then("Audit", listed(&["Fix the list."], Vec::new()))
        .then("Report", passed(Vec::new()));
    stand_in.of("w2").then("Build", passed(Vec::new()));

    factory.note("The owner does not pass the first list. No work comes of it, and Audit makes the list again.");
    let consent = "status: waiting for the owner's consent at Approve\n";
    let shown = factory.exits(10, &[&filing("asking")[..], &["--wait"]].concat());
    assert!(shown.contains(consent), "{shown}");
    let first = "  child works to start:\n    1. One.\n    2. Two.\n    3. Three.\n";
    assert!(shown.ends_with(first), "{shown}");
    assert_eq!(works(&factory), ["w1"]);
    let fail = ["consent", "w1", "fail", "--remark", "Too many.", "--wait"];
    let shown = factory.exits(10, &fail);
    assert!(shown.contains(consent), "{shown}");
    let second = "  child works to start:\n    1. Fix the list.\n";
    assert!(shown.ends_with(second), "{shown}");
    assert_eq!(works(&factory), ["w1"]);
    let remark = crate::support::holds(&parent.last_seen("Audit").folder, "factory/remarks/1.md");
    assert_eq!(remark.as_deref(), Some("Too many.\n"));

    factory.note("He passes the second one. Its one child work walks, and the work goes on behind the consent.");
    let ended = factory.ok(&["consent", "w1", "pass", "--wait"]);
    assert!(ended.contains("status: ended\n"), "{ended}");
    assert!(ended.contains("  Report visit 1: passed"), "{ended}");
    assert!(ended.contains("rounds used: 0 of 1\n"), "{ended}");
    assert_eq!(works(&factory), ["w1", "w2"]);
    let request = factory.ok(&["work", "read", "w2", "factory/request.md"]);
    assert_eq!(request, "Fix the list.");
    assert!(stand_in.script_is_spent());
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

#[test]
fn a_consent_numbers_the_list_and_only_the_child_works_that_the_owner_did_not_strike_start() {
    let factory = Factory::start("children-struck");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let page = "Fix the page:\n- the price\n- the title\n";
    let requests = ["Fix the list.", page, "Fix the mail."];
    let parent = stand_in.of("w1");
    parent
        .then("Audit", listed(&requests, Vec::new()))
        .then("Report", passed(Vec::new()));
    for work in ["w2", "w3"] {
        stand_in.of(work).then("Build", passed(Vec::new()));
    }

    factory.note("The consent shows the three entries of the list by their numbers.");
    let shown = factory.exits(10, &[&filing("asking")[..], &["--wait"]].concat());
    let list = "  child works to start:
    1. Fix the list.
    2. Fix the page:
       - the price
       - the title
    3. Fix the mail.
";
    assert!(shown.ends_with(list), "{shown}");
    let entries = [(1, requests[0]), (2, page), (3, requests[2])];
    let entries = entries.map(|(entry, request)| json!({"entry": entry, "request": request}));
    let view = view_of(&factory, "w1");
    assert_eq!(view["consent"]["child_works"], json!(entries));
    assert_eq!(view["children"], json!([]));
    assert_eq!(
        factory.ok(&["pending"]),
        "bookshop w1: consent at Approve
    factory consent w1 pass|fail [--remark <remark>] [--strike <entry>]...
"
    );

    factory.note("The owner strikes the second, twice, and the other two start.");
    let strike = ["--strike", "2", "--strike", "2"];
    let ended = factory.ok(&[&["consent", "w1", "pass", "--wait"][..], &strike].concat());
    assert!(ended.contains("status: ended\n"), "{ended}");
    assert!(!ended.contains("child works to start"), "{ended}");
    assert_eq!(works(&factory), ["w1", "w2", "w3"]);
    for (work, request) in [("w2", requests[0]), ("w3", requests[2])] {
        let read = factory.ok(&["work", "read", work, "factory/request.md"]);
        assert_eq!(read, request);
    }
    assert!(stand_in.script_is_spent());
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

#[test]
fn a_strike_of_what_the_consent_does_not_show_is_refused_and_one_of_every_entry_starts_none() {
    let factory = Factory::start("children-unknown-entry");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let three = || listed(&["One.", "Two.", "Three."], Vec::new());
    for work in ["w1", "w3"] {
        stand_in.of(work).then("Audit", three());
    }
    stand_in.of("w2").then("Audit", passed(Vec::new()));
    for work in ["w1", "w2", "w3"] {
        stand_in.of(work).then("Report", passed(Vec::new()));
    }
    let filing = [&filing("asking")[..], &["--wait"]].concat();
    for _ in 0..3 {
        factory.exits(10, &filing);
    }

    factory.note("w1 and w3 show a list of three, and w2 shows none.");
    let shown = factory.ok(&["work", "show", "w2"]);
    assert!(!shown.contains("child works"), "{shown}");
    let view = view_of(&factory, "w2");
    let empty = [&view["consent"]["child_works"], &view["children"]];
    assert_eq!(empty, [&json!([]), &json!([])]);
    assert_eq!(view["usage"]["tokens_with_children"], Value::Null);
    let pending = factory.ok(&["pending"]);
    let without = "    factory consent w2 pass|fail [--remark <remark>]\n";
    assert!(pending.contains(without), "{pending}");

    factory.note("A number that is not in the list is refused, each with a problem of its own.");
    let before = factory.changes();
    for (work, entries, told) in [
        ("w1", &["4"][..], &[4][..]),
        ("w1", &["0"], &[0]),
        ("w1", &["9", "2", "0", "9"], &[0, 9]),
        ("w2", &["1"], &[1]),
    ] {
        let strikes = entries.iter().flat_map(|entry| ["--strike", *entry]);
        let line = ["--json", "consent", work, "pass"].into_iter();
        let line: Vec<_> = line.chain(strikes).collect();
        let refused = factory.exits(1, &line);
        let refused: Value = serde_json::from_str(&refused).unwrap();
        let problems = told.iter().map(|entry| {
            let description =
                format!("the consent at `Approve` shows no entry `{entry}` to strike");
            json!({"code": "unknown-entry", "field": "strike", "description": description})
        });
        let problems: Vec<_> = problems.collect();
        assert_eq!(refused["refused"]["problems"], json!(problems), "{line:?}");
    }
    factory.note("A program that strikes an entry with a consent not passed is refused too.");
    let failed = refusal(factory.exchange(Request::Consent {
        work: "w1".into(),
        passed: false,
        remark: Some("Too many.".into()),
        attachments: Vec::new(),
        strike: Some(vec![1]),
    }));
    assert_eq!(failed.code, "unknown-entry");
    assert_eq!(factory.changes(), before, "nothing is recorded");

    factory.note("The owner strikes every entry of w1, which goes on at once with no child work.");
    let all = ["--strike", "3", "--strike", "1", "--strike", "2"];
    let ended = factory.ok(&[&["consent", "w1", "pass", "--wait"][..], &all].concat());
    assert!(ended.contains("status: ended\n"), "{ended}");
    assert!(ended.contains("  Report visit 1: passed"), "{ended}");

    factory.note("A change of the flow at the consent drops the list of w3.");
    factory.ok(&["work", "flow", "w3", "asking", "--at", "Approve"]);
    let shown = factory.ok(&["work", "show", "w3"]);
    assert!(shown.contains("consent Approve shows:\n"), "{shown}");
    assert!(!shown.contains("child works to start"), "{shown}");
    for work in ["w2", "w3"] {
        factory.ok(&["consent", work, "pass", "--wait"]);
    }
    assert_eq!(works(&factory), ["w1", "w2", "w3"]);
    assert!(stand_in.script_is_spent());
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

// the reply `work` of a work, as JSON
fn view_of(factory: &Factory, work: &str) -> Value {
    let shown = factory.ok(&["--json", "work", "show", work]);
    serde_json::from_str::<Value>(&shown).unwrap()["ok"].take()
}

// the text with `N` for each number of seconds, which the machine makes longer or shorter
fn timeless(shown: &str) -> String {
    let lines = shown.lines().map(|line| {
        let words: Vec<_> = line.split(' ').collect();
        let word = |(at, word): (usize, &&str)| {
            let seconds = words
                .get(at + 1)
                .is_some_and(|unit| ["s", "s,"].contains(unit));
            if seconds {
                "N".to_string()
            } else {
                word.to_string()
            }
        };
        let words: Vec<_> = words.iter().enumerate().map(word).collect();
        words.join(" ") + "\n"
    });
    lines.collect()
}

#[test]
fn the_views_of_a_parent_and_of_its_child_work_name_each_other_and_the_list_keeps_them_together() {
    let factory = Factory::start("children-views");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let requests = ["Fix the list.", "Fix the page.", "Fix the mail."];
    let parent = stand_in.of("w1");
    parent.then("Audit", listed(&requests, Vec::new()));
    let asks = || question("Which list?", "the long one");
    for (work, outcome) in [
        ("w2", asks()),
        ("w3", passed(Vec::new())),
        ("w4", passed(Vec::new())),
        ("w5", asks()),
    ] {
        stand_in.of(work).then("Build", outcome);
    }
    let running = stand_in.of("w4");
    running.hold();

    factory.note("The owner files w2 before he passes the list of w1. Of its child works w3 has ended, w4 runs and w5 asks him.");
    factory.exits(10, &[&filing("asking")[..], &["--wait"]].concat());
    factory.exits(10, &[&filing("mend")[..], &["--wait"]].concat());
    factory.ok(&["consent", "w1", "pass"]);
    show_work_until(&factory, "w3", "status: ended\n");
    show_work_until(&factory, "w5", "status: waiting for the owner's answer");
    running.wait_running("Build");

    factory.note("The list has each child work directly below its parent, and w2 behind them.");
    let head = "w1  bookshop  asking  stand-in  waiting for child works at Audit\n";
    let ended = "  w3  bookshop  mend  stand-in  ended\n";
    let others = "  w4  bookshop  mend  stand-in  running Build
  w5  bookshop  mend  stand-in  waiting for the owner's answer at Build
w2  bookshop  mend  stand-in  waiting for the owner's answer at Build
";
    let list = |options: &[&str]| factory.ok(&[&["work", "list"][..], options].concat());
    assert_eq!(list(&[]), format!("{head}{others}"));
    assert_eq!(list(&["--all"]), format!("{head}{ended}{others}"));
    let lines: Value = serde_json::from_str(&list(&["--all", "--json"])).unwrap();
    let lines = lines["ok"]["works"].as_array().unwrap();
    let names: Vec<_> = lines.iter().map(|line| &line["work"]).collect();
    assert_eq!(names, ["w1", "w3", "w4", "w5", "w2"]);

    factory
        .note("The parent names its child works with their states, and a child work its parent.");
    assert_eq!(
        timeless(&factory.ok(&["work", "show", "w1"])),
        "work w1 (project bookshop, flow asking, harness stand-in)
repositories: api (write)
status: waiting for child works at Audit
rounds used: 0 of 1
tokens: at least 0 (1 session unknown), repeated sessions 0
tokens with child works: 0
session time: N s
work time: N s
outcome: 0 rounds sent back, 0 consents not passed, 0 red checks, 0 pull requests merged without a fix
branch: factory/main/w1
child works:
  w3 ended
  w4 running Build
  w5 waiting for the owner's answer at Build
history:
  Audit visit 1: child works; session strong, first, N s, tokens unknown
  Approve: passed by the owner
"
    );
    assert_eq!(
        timeless(&factory.ok(&["work", "show", "w5"])),
        "work w5 (project bookshop, flow mend, harness stand-in)
parent: w1
repositories: api (write)
status: waiting for the owner's answer at Build
question: Which list?
recommendation: the long one
rounds used: 0 of 1
tokens: at least 0 (1 session unknown), repeated sessions 0
session time: N s
work time: N s
outcome: 0 rounds sent back, 0 consents not passed, 0 red checks, 0 pull requests merged without a fix
branch: factory/main/w5
history:
  Build visit 1: question; session standard, first, N s, tokens unknown
"
    );
    let view = view_of(&factory, "w1");
    assert_eq!(view["parent"], Value::Null);
    let children = view["children"].as_array().unwrap();
    let states: Vec<_> = children
        .iter()
        .map(|child| (&child["work"], &child["status"]["state"]))
        .collect();
    let [ended, running_now, asks] =
        ["ended", "running", "waiting-answer"].map(|state| json!(state));
    let [w3, w4, w5] = ["w3", "w4", "w5"].map(|work| json!(work));
    assert_eq!(states, [(&w3, &ended), (&w4, &running_now), (&w5, &asks)]);
    let asked = json!([{"question": "Which list?", "recommendation": "the long one"}]);
    assert_eq!(children[2]["status"]["questions"], asked);
    let view = view_of(&factory, "w5");
    assert_eq!(
        (&view["parent"], &view["children"]),
        (&json!("w1"), &json!([]))
    );
    running.release();
    show_work_until(&factory, "w4", "status: ended\n");
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

#[test]
fn a_waiting_command_on_a_parent_returns_for_the_first_child_work_that_needs_the_owner() {
    let factory = Factory::start("children-wait");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let three = || {
        let requests = ["Fix the list.", "Fix the page.", "Fix the text."];
        listed(&requests, Vec::new())
    };
    let file = |flow| [&filing(flow)[..], &["--wait"]].concat();

    factory.note("One child work walks to its end, the owner ends another, and the wait goes on, until the third asks him. That gives 10.");
    stand_in.of("w1").then("Audit", three());
    stand_in.of("w2").then("Build", passed(Vec::new()));
    let ended = stand_in.of("w3");
    ended.then("Build", passed(Vec::new()));
    ended.hold();
    let asking = stand_in.of("w4");
    asking.then("Build", question("Which list?", "the long one"));
    asking.hold();
    let mut waiting = factory.begin(&file("listing"));
    assert_eq!(waiting.accepted(), "filed w1\n");
    show_work_until(&factory, "w2", "status: ended\n");
    ended.wait_running("Build");
    factory.ok(&["work", "end", "w3"]);
    asking.wait_running("Build");
    asking.release();
    let run = waiting.finish(&factory);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    assert!(run.stdout.contains(WAITS), "{}", run.stdout);
    let child = "\nchild w4: waiting for the owner's answer at Build\n";
    assert!(run.stdout.ends_with(child), "{}", run.stdout);

    factory.note("A child work that stops gives 11, and with --json the one object is the view of the parent.");
    stand_in
        .of("w5")
        .then("Audit", listed(&["Fix the mail."], Vec::new()));
    let report = crate::support::file("build.md", "It does not build.\n");
    stand_in
        .of("w6")
        .then("Build", not_passed("build.md", vec![report]));
    let shown = factory.exits(11, &[&["--json"][..], &file("listing")].concat());
    assert_eq!(shown.lines().count(), 1, "{shown}");
    let shown: Value = serde_json::from_str(&shown).unwrap();
    let view = &shown["ok"];
    assert_eq!(
        (&view["reply"], &view["work"]),
        (&json!("work"), &json!("w5"))
    );
    assert_eq!(view["status"]["state"], "waiting-for-children");
    assert_eq!(view["children"][0]["work"], "w6");
    assert_eq!(view["children"][0]["status"]["state"], "stopped");

    factory.note("A child work on a held harness gives 12.");
    stand_in
        .of("w7")
        .then("Audit", listed(&["Fix the logo."], Vec::new()))
        .then("Report", passed(Vec::new()));
    stand_in
        .of("w8")
        .then_end("Build", no_login())
        .then("Build", passed(Vec::new()));
    let shown = factory.exits(12, &file("listing"));
    assert!(shown.contains(WAITS), "{shown}");
    let child = "\nchild w8: waiting for stand-in to be resumed at Build: ";
    assert!(shown.contains(child), "{shown}");
    factory.ok(&["harness", "resume", "stand-in"]);
    show_work_until(&factory, "w7", "status: ended\n");

    factory.note("Of two that come to need him at once the first one made is named, and not the one before them that runs.");
    factory.ok(&["harness", "limit", "stand-in", "1"]);
    stand_in.of("w9").then("Audit", three());
    let running = stand_in.of("w10");
    running.then("Build", passed(Vec::new()));
    running.hold();
    let mut waiting = factory.begin(&file("listing"));
    assert_eq!(waiting.accepted(), "filed w9\n");
    let waits = "status: waiting for a free place on stand-in at Build\n";
    show_work_until(&factory, "w12", waits);
    factory.ok(&["suspend"]);
    let run = waiting.finish(&factory);
    assert_eq!(run.status, 12, "{}{}", run.stdout, run.stderr);
    let child = "\nchild w11: suspended at Build: factory work is suspended\n";
    assert!(run.stdout.ends_with(child), "{}", run.stdout);

    factory.note("The end of the parent does not return for a child work, and none stands indented below a work that is not its parent.");
    stand_in.hold_cleanups(true);
    let mut ending = factory.begin(&["work", "end", "w9", "--wait"]);
    assert_eq!(ending.accepted(), "ended w9\n");
    ending.takes_ctrl_c();
    let list = factory.ok(&["work", "list"]);
    assert!(!list.contains("  w1"), "{list}");
    stand_in.hold_cleanups(false);
    let run = ending.finish(&factory);
    assert_eq!(run.status, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

#[test]
fn a_waiting_parent_takes_a_remark_and_a_harness_and_goes_on_once_the_owner_ended_its_child_work() {
    let factory = Factory::start("children-commands");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let parent = stand_in.of("w1");
    parent
        .then("Audit", listed(&["Fix the list."], Vec::new()))
        .then("Report", passed(Vec::new()));
    let child = stand_in.of("w2");
    child.then("Build", question("Which list?", "the long one"));
    factory.ok(&filing("listing"));
    let asks = "status: waiting for the owner's answer at Build\n";
    show_work_until(&factory, "w2", asks);

    factory.note("The parent waits for its child work and not for the owner, so what answers a wait for him is refused.");
    for (line, code) in [
        (&["answer", "w1", "Yes."][..], "no-question"),
        (&["consent", "w1", "pass"], "no-consent"),
        (&["work", "retry", "w1"], "no-retry"),
        (
            &["work", "back", "w1", "--to", "Audit", "--remark", "Again."],
            "no-back",
        ),
        (&["work", "pass", "w1"], "no-pass"),
        (&["work", "flow", "w1", "mend"], "not-waiting"),
    ] {
        let run = factory.run(line);
        assert_eq!(run.status, 1, "{line:?}: {}{}", run.stdout, run.stderr);
        for told in [
            format!("factory: refused ({code}): "),
            "; it is now waiting-for-children Audit 1\n".into(),
        ] {
            assert!(run.stderr.contains(&told), "{told} in {}", run.stderr);
        }
    }

    factory.note("It takes a remark and another harness, for its own steps ahead alone.");
    factory.ok(&["work", "remark", "w1", "Name the pages."]);
    factory.ok(&["work", "harness", "w1", "claude-code"]);
    let shown = factory.ok(&["work", "show", "w1"]);
    assert!(shown.contains(WAITS), "{shown}");
    let list = factory.ok(&["work", "list"]);
    assert!(
        list.contains("w1  bookshop  listing  claude-code  "),
        "{list}"
    );
    assert!(list.contains("w2  bookshop  mend  stand-in  "), "{list}");

    factory.note("A child work takes no flow that would give it child works of its own.");
    let run = factory.run(&["work", "flow", "w2", "listing"]);
    assert_eq!(run.status, 1, "{}{}", run.stdout, run.stderr);
    let told = "child work `w2` cannot take the flow `listing`, which lists child works itself (child-flow-children)";
    assert!(run.stderr.contains(told), "{}", run.stderr);

    factory.note("The owner ends the child work, and with it the wait. The step behind it gets the list of how each one ended.");
    let files = factory.ok(&["work", "files", "w1"]);
    assert!(!files.contains("factory/children.md"), "{files}");
    factory.ok(&["work", "end", "w2"]);
    show_until(&factory, "status: ended\n");
    let files = factory.ok(&["work", "files", "w1"]);
    let list = files.lines().find(|line| line.contains("children.md"));
    let list = list.map(|line| line.split_whitespace().collect::<Vec<_>>());
    assert_eq!(
        list.unwrap_or_default(),
        ["factory/children.md", "Audit", "visit", "1"]
    );
    let list = factory.ok(&["work", "read", "w1", "factory/children.md"]);
    assert_eq!(list, "w2 cancelled: Fix the list.\n");
    let report = parent.last_seen("Report");
    assert_eq!(report.harness, "claude-code");
    let remark = crate::support::holds(&report.folder, "factory/remarks/1.md");
    assert_eq!(remark.as_deref(), Some("Name the pages.\n"));
    assert!(child.cancelled("w2").unwrap());
    assert!(stand_in.script_is_spent());
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

#[test]
fn a_child_work_reads_the_folder_of_its_parent_and_the_parent_then_theirs_and_how_each_ended() {
    let Some(factory) = Factory::start_processes("children-folders") else {
        return;
    };
    crate::executor::set_up(&factory);
    add_flows(&factory);
    let lists = r#"echo 'Two pages read the price twice.' > "$folder/steps/audit.md"
printf '%s' '{"verdict":"child-works","children":[{"request":"Fix the list.\nIt is long."},{"request":"Fix the page."}]}' > "$result""#;
    let reads_parent = format!(
        r#"cd /factory/inputs/parent
cat factory/request.md steps/audit.md > "$scenes/1.read"
(echo spoilt > steps/audit.md) 2> /dev/null && exit 5
(touch steps/more.md) 2> /dev/null && exit 6
[ -e /factory/inputs/children ] && exit 7
echo 'The list reads it once.' > "$folder/steps/fix.md"
{PASSED}"#
    );
    let asks = r#"printf '%s' '{"verdict":"question","questions":[{"question":"Which page?"}]}' > "$result""#;
    let reads_children = format!(
        r#"cat "$folder/factory/children.md" /factory/inputs/children/w2/steps/fix.md /factory/inputs/children/w3/factory/request.md > "$scenes/2.read"
(echo spoilt > /factory/inputs/children/w2/steps/fix.md) 2> /dev/null && exit 5
[ -e /factory/inputs/parent ] && exit 7
{PASSED}"#
    );
    for (work, session, script) in [
        ("w1", 1, lists),
        ("w1", 2, &reads_children),
        ("w2", 1, &reads_parent),
        ("w3", 1, asks),
    ] {
        scene_of(&factory, work, session, script);
    }
    // the folders of other works and the files of the factory that a session of the work was told of
    let inputs = |work: &str, session: u32| {
        let message = scene_file(&factory, &format!("{work}/{session}.message"));
        let inputs = message.lines().filter_map(|line| line.strip_prefix("  "));
        let common = |input: &&str| {
            !["/instructions/", "/standing-"]
                .iter()
                .any(|own| input.contains(own))
        };
        inputs.filter(common).map(String::from).collect::<Vec<_>>()
    };

    factory.note("Audit lists two child works. One reads the report of its parent and leaves its own, and the other asks the owner.");
    let on_stand_in = ["--harness", "stand-in"];
    factory.ok(&[&filing("listing")[..], &on_stand_in].concat());
    show_work_until(&factory, "w2", "status: ended\n");
    let read = scene_file(&factory, "w2/1.read");
    assert_eq!(read, "Audit it.Two pages read the price twice.\n");
    let asks = "status: waiting for the owner's answer at Build\n";
    show_work_until(&factory, "w3", asks);
    assert_eq!(inputs("w3", 1), ["/factory/inputs/parent (parent work)"]);

    factory.note("The owner ends the second one. The next session of the parent reads how both ended, and the folder of each.");
    factory.ok(&["work", "end", "w3"]);
    let shown = show_until(&factory, "status: ended\n");
    assert!(shown.contains("  Report visit 1: passed"), "{shown}");
    let list = "w2 finished: Fix the list.\nw3 cancelled: Fix the page.\n";
    assert_eq!(
        scene_file(&factory, "w1/2.read"),
        format!("{list}The list reads it once.\nFix the page.")
    );
    assert_eq!(
        inputs("w1", 2),
        [
            "/factory/inputs/children/w2 (child work)",
            "/factory/inputs/children/w3 (child work)",
            "/factory/folder/factory/children.md (list of child works)",
        ]
    );
    let read = factory.ok(&["work", "read", "w1", "factory/children.md"]);
    assert_eq!(read, list);
}

#[test]
fn a_consent_and_a_read_by_visit_give_the_list_of_child_works_that_the_end_of_each_wait_left() {
    let factory = Factory::start("children-list-visits");
    set_up(&factory);
    let steps = "session Audit class=strong children=mend\nconsent Approve back=Audit\nsession Report class=fast\nconsent Accept back=Audit\n";
    factory.write("accepted", &format!("flow accepted\nrounds 1\n{steps}"));
    factory.ok(&["flow", "add", "accepted"]);
    let stand_in = &factory.stand_in;
    for (work, request) in [("w2", "One."), ("w3", "Two."), ("w4", "Three.")] {
        let parent = stand_in.of("w1");
        parent.then("Audit", listed(&[request], Vec::new()));
        match work {
            "w4" => stand_in.of(work).hold(),
            _ => {
                parent.then("Report", passed(Vec::new()));
                stand_in.of(work).then("Build", passed(Vec::new()));
            }
        }
    }
    // what the consent at this step tells of the files that changed since the one before
    let changed = |step: &str| {
        let shown = factory.ok(&["--json", "work", "show", "w1"]);
        let shown: Value = serde_json::from_str(&shown).unwrap();
        let consent = &shown["ok"]["consent"];
        assert_eq!(consent["step"], step);
        consent["changed_files"].clone()
    };
    let read = |visit: &str| {
        let line = ["work", "read", "w1", "factory/children.md"];
        factory.run(&[&line[..], &["--step", "Audit", "--visit", visit]].concat())
    };
    let pass = ["consent", "w1", "pass", "--wait"];
    let again = ["consent", "w1", "fail", "--remark", "Again.", "--wait"];

    factory.note("The list comes when the wait ends, behind the consent on it, so the next consent names it.");
    factory.exits(10, &[&filing("accepted")[..], &["--wait"]].concat());
    assert_eq!(changed("Approve"), json!([]));
    assert!(read("1").stderr.contains("(unknown-file)"));
    // the remark comes between the end of the visit and its list
    let go = ["consent", "w1", "pass", "--remark", "Go.", "--wait"];
    factory.exits(10, &go);
    assert_eq!(changed("Accept"), json!(["factory/children.md"]));

    factory.note("The owner sends the work back. Its second list is not there yet at the consent on it, and then holds both child works.");
    factory.exits(10, &again);
    assert_eq!(changed("Approve"), json!([]));
    factory.exits(10, &pass);
    assert_eq!(changed("Accept"), json!(["factory/children.md"]));
    let first = "w2 finished: One.\n";
    let second = format!("{first}w3 finished: Two.\n");
    assert_eq!([read("1").stdout, read("2").stdout], [first, &second]);
    let remark = ["work", "read", "w1", "factory/remarks/1.md"];
    let run = factory.run(&[&remark[..], &["--step", "Audit", "--visit", "1"]].concat());
    assert!(run.stderr.contains("(unknown-file)"), "{}", run.stderr);

    factory.note(
        "He ends it while the child work of a third list runs, which the list then tells too.",
    );
    factory.exits(10, &again);
    factory.ok(&["consent", "w1", "pass"]);
    show_work_until(&factory, "w4", "status: running Build");
    factory.ok(&["work", "end", "w1"]);
    let third = format!("{second}w4 cancelled: Three.\n");
    assert_eq!(
        [read("2").stdout, read("3").stdout],
        [second, third.clone()]
    );
    let list = factory.ok(&["work", "read", "w1", "factory/children.md"]);
    assert_eq!(list, third);
    let files = factory.ok(&["work", "files", "w1"]);
    assert!(files.contains("Audit visit 3"), "{files}");
}

// from now on the store refuses each record whose message holds these words
fn refuse(factory: &Factory, words: &str) {
    let script = format!("! grep -q '{words}' \"$1\"");
    hook_of_the_store(factory, "commit-msg", &script);
}

#[test]
fn an_engine_killed_between_two_child_works_or_behind_the_last_goes_on_from_the_store_alone() {
    let Some(mut factory) = Factory::start_processes("children-killed") else {
        return;
    };
    crate::executor::set_up(&factory);
    add_flows(&factory);
    let lists = r#"printf '%s' '{"verdict":"child-works","children":[{"request":"Fix the list."},{"request":"Fix the page."}]}' > "$result""#;
    for (work, session, script) in [
        ("w1", 1, lists),
        ("w1", 2, PASSED),
        ("w2", 1, PASSED),
        ("w3", 1, PASSED),
    ] {
        scene_of(&factory, work, session, script);
    }

    factory.note("The engine files the first of two child works and is killed before the record of the second.");
    refuse(&factory, "file w3");
    let on_stand_in = ["--harness", "stand-in"];
    factory.ok(&[&filing("listing")[..], &on_stand_in].concat());
    show_work_until(&factory, "w2", "status: ended\n");
    show_until(&factory, WAITS);
    assert_eq!(works(&factory), ["w1", "w2"]);
    factory.kill("factory-engine");

    factory.note(
        "The next one files the second, and is killed before the record that both have ended.",
    );
    refuse(&factory, "the child works of w1 have ended");
    factory.start_again("factory-engine");
    show_work_until(&factory, "w3", "status: ended\n");
    show_until(&factory, WAITS);
    factory.kill("factory-engine");

    factory.note("The third one leads the parent on, once.");
    refuse(&factory, "nothing");
    factory.start_again("factory-engine");
    let shown = show_until(&factory, "status: ended\n");
    assert!(shown.contains("  Report visit 1: passed"), "{shown}");
    assert!(!shown.contains("Report visit 2"), "{shown}");
    assert_eq!(works(&factory), ["w1", "w2", "w3"]);
    for (work, request) in [("w2", "Fix the list."), ("w3", "Fix the page.")] {
        let read = factory.ok(&["work", "read", work, "factory/request.md"]);
        assert_eq!(read, request);
    }
    let log = factory.git("data/factory/workspace", &["log", "--format=%s"]);
    let ended = log.matches("the child works of w1 have ended").count();
    assert_eq!(ended, 1, "{log}");
}
