// Child works: a step lists them, the engine makes a work of each, and their parent waits for them. Those that stand
// alone run side by side, and collected ones one after another, each from the commits that the one before left.

use std::fs;
use std::thread;
use std::time::Duration;

use contracts::Request;
use serde_json::{Value, json};

use crate::executor::{
    PASSED, mirror, program, scene_file, scene_of, show_until, show_work_until, wait_for_file,
};
use crate::hold::no_login;
use crate::lifecycle::hook_of_the_store;
use crate::receipts::refusal;
use crate::support::{Factory, committed, file, listed, not_passed, passed, question};

pub const WAITS: &str = "status: waiting for child works at Audit\n";
const NO_FAULTS: Vec<String> = Vec::new();

// the flow of the child works, and one that lists them with no consent behind the list and one with
pub fn add_flows(factory: &Factory) {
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
        (
            "collecting",
            "session Audit class=strong collected=mend\nsession Report class=fast\n",
        ),
        (
            "gathering",
            "session Audit class=strong collected=mend\nconsent Approve back=Audit\nsession Report class=fast\n",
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
pub fn works(factory: &Factory) -> Vec<String> {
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
    for flow in ["asking", "gathering"] {
        let factory = Factory::start(&format!("children-struck-{flow}"));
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
        let shown = factory.exits(10, &[&filing(flow)[..], &["--wait"]].concat());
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
pub fn refuse(factory: &Factory, words: &str) {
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

// the commits that w1 took, each with the child work that gave it
fn taken(factory: &Factory) -> Vec<(String, String)> {
    let collections = factory.stand_in.collections().into_iter();
    let taken = collections.flat_map(|collection| {
        assert_eq!(collection.work, "w1");
        let commits = collection.commits.into_iter();
        commits.map(move |(commit, _)| (collection.from.clone(), commit.commit))
    });
    taken.collect()
}

#[test]
fn collected_child_works_walk_one_after_another_and_one_that_asks_holds_those_behind_it() {
    let factory = Factory::start("collected-in-turn");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let [parent, first, second, third] = ["w1", "w2", "w3", "w4"].map(|work| stand_in.of(work));
    parent
        .then(
            "Audit",
            committed(listed(&["One.", "Two.", "Three."], Vec::new()), "audit"),
        )
        .then("Report", passed(Vec::new()));
    first
        .then("Build", question("Which list?", "the long one"))
        .then("Build", committed(passed(Vec::new()), "one"));
    second.then("Build", committed(passed(Vec::new()), "two"));
    // it changes nothing
    third.then("Build", committed(passed(Vec::new()), "two"));

    factory.note("Audit commits and lists three child works that are collected. The first asks the owner, and no other one starts beside it.");
    factory.exits(10, &[&filing("collecting")[..], &["--wait"]].concat());
    // time enough for a second one, had it been owed
    thread::sleep(Duration::from_millis(300));
    show_until(&factory, WAITS);
    assert_eq!(works(&factory), ["w1", "w2"]);
    assert!(stand_in.collections().is_empty());

    factory.note("After the answer the three walk to their ends, and the parent stands where the last of them left it.");
    factory.ok(&["answer", "w2", "The long one."]);
    let ended = show_until(&factory, "status: ended\n");
    assert!(ended.contains("recorded commit: api two\n"), "{ended}");
    assert_eq!(works(&factory), ["w1", "w2", "w3", "w4"]);
    let took = |child: &str, commit: &str| (child.to_string(), commit.to_string());
    assert_eq!(taken(&factory), [took("w2", "one"), took("w3", "two")]);
    let starts = |work: &str, step: &str| {
        let api = &stand_in.of(work).last_seen(step).repositories[0];
        (api.start.clone(), api.commit.clone())
    };
    let at = |commit: &str| Some(commit.to_string());
    assert_eq!(starts("w2", "Build"), (at("audit"), None));
    assert_eq!(starts("w3", "Build"), (at("one"), None));
    assert_eq!(starts("w4", "Build"), (at("two"), None));
    assert_eq!(starts("w1", "Report"), (None, at("two")));
    for child in ["w2", "w3", "w4"] {
        assert_eq!(stand_in.cancelled(child), Some(false));
    }
    assert!(stand_in.script_is_spent());
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

#[test]
fn a_collection_whose_thread_dies_is_tried_again_and_holds_no_other_work() {
    let factory = Factory::start("collected-thread-death");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in
        .of("w1")
        .then("Audit", listed(&["One."], Vec::new()))
        .then("Report", passed(Vec::new()));
    let child = stand_in.of("w2");
    child.then("Build", committed(passed(Vec::new()), "one"));
    stand_in.of("w3").then("Build", passed(Vec::new()));
    stand_in.die_at_collection(true);

    factory.note("The thread that collects w2 dies. The parent tells so, and another work walks to its end meanwhile.");
    factory.ok(&filing("collecting"));
    let died = "status: waiting for an executor at Audit: its thread died: the stand-in died at the collection of w2\n";
    show_until(&factory, died);
    factory.ok(&[&filing("mend")[..], &["--wait"]].concat());
    assert_eq!(works(&factory), ["w1", "w2", "w3"]);

    factory.note("The parent asks again by itself, and goes on with the commit.");
    stand_in.die_at_collection(false);
    let ended = show_until(&factory, "status: ended\n");
    assert!(ended.contains("recorded commit: api one\n"), "{ended}");
    assert_eq!(taken(&factory), [("w2".to_string(), "one".to_string())]);
    assert!(stand_in.script_is_spent());
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

#[test]
fn the_end_of_a_parent_reaches_its_collected_child_work_and_takes_nothing_of_it() {
    // the child work asks the owner, or it walked to its end and its commit is on the way to the parent
    for (kind, how) in [("open", "cancelled"), ("walked", "finished")] {
        let factory = Factory::start(&format!("collected-parent-ends-{kind}"));
        set_up(&factory);
        let stand_in = &factory.stand_in;
        let audit = committed(listed(&["One.", "Two."], Vec::new()), "audit");
        stand_in.of("w1").then("Audit", audit);
        let child = stand_in.of("w2");
        if how == "cancelled" {
            child.then("Build", question("Which list?", "the long one"));
            factory.exits(10, &[&filing("collecting")[..], &["--wait"]].concat());
        } else {
            child.then("Build", committed(passed(Vec::new()), "one"));
            stand_in.die_at_collection(true);
            factory.exits(12, &[&filing("collecting")[..], &["--wait"]].concat());
            // the next try would succeed, and is answered only after the end of the parent
            stand_in.hold_collections(true);
            stand_in.die_at_collection(false);
            let asked = (0..500).any(|_| {
                thread::sleep(Duration::from_millis(10));
                !stand_in.collections().is_empty()
            });
            assert!(asked, "the parent did not ask again");
        }
        let asked = stand_in.collections();
        assert!(stand_in.cleaned_up().is_empty(), "{kind}");

        factory.note("The owner ends the parent. The second entry never becomes a work, and the files of the child work go before those of the parent.");
        let ending = factory.begin(&["work", "end", "w1", "--wait"]);
        assert_eq!(stand_in.cancelled("w2"), Some(how == "cancelled"));
        stand_in.hold_collections(false);
        let ended = ending.finish(&factory);
        assert_eq!((ended.status, ended.stderr.as_str()), (0, ""), "{kind}");
        let ended = ended.stdout;
        assert!(ended.contains("recorded commit: api audit\n"), "{ended}");
        assert_eq!(works(&factory), ["w1", "w2"], "{kind}");
        assert_eq!(stand_in.cleaned_up(), ["w2", "w1"], "{kind}");
        let list = factory.ok(&["work", "read", "w1", "factory/children.md"]);
        assert_eq!(list, format!("w2 {how}: One.\n"));
        assert_eq!(stand_in.collections(), asked, "{kind}: it asked once more");
        assert!(stand_in.script_is_spent());
        assert_eq!(stand_in.faults(), NO_FAULTS);
    }
}

#[test]
fn a_child_work_whose_commit_lacks_its_start_stops_its_parent_which_goes_back_to_list_again() {
    let factory = Factory::start("collected-lack-start");
    set_up(&factory);
    factory.write(
        "planned",
        "flow planned\nrounds 1\nsession Plan class=strong\nsession Audit class=strong collected=mend\nsession Report class=fast\n",
    );
    factory.ok(&["flow", "add", "planned"]);
    let stand_in = &factory.stand_in;
    let parent = stand_in.of("w1");
    parent
        .then("Plan", passed(Vec::new()))
        .then(
            "Audit",
            committed(listed(&["One.", "Two.", "Three."], Vec::new()), "audit"),
        )
        .then("Plan", passed(Vec::new()))
        .then("Audit", committed(listed(&["Again."], Vec::new()), "one"))
        .then("Report", passed(Vec::new()));
    for (work, commit) in [("w2", "one"), ("w3", "elsewhere"), ("w4", "again")] {
        let child = stand_in.of(work);
        child.then("Build", committed(passed(Vec::new()), commit));
    }
    stand_in.of("w3").lacks_start();

    factory.note("The commit of the first child work is the parent's. That of the second does not contain it, so nothing of it is taken and the parent stops.");
    let shown = factory.exits(11, &[&filing("planned")[..], &["--wait"]].concat());
    let stopped = "status: stopped at Audit: the commit of child work w3 does not contain the commit it started from\n";
    assert!(shown.contains(stopped), "{shown}");
    assert!(shown.contains("recorded commit: api one\n"), "{shown}");
    assert_eq!(works(&factory), ["w1", "w2", "w3"]);
    assert_eq!(stand_in.cancelled("w3"), Some(false), "its files go too");
    let list = factory.ok(&["work", "read", "w1", "factory/children.md"]);
    assert_eq!(list, "w2 finished: One.\nw3 finished: Two.\n");
    let json = factory.run(&["--json", "work", "show", "w1"]).stdout;
    let json: Value = serde_json::from_str(&json).unwrap();
    let status = &json["ok"]["status"];
    assert_eq!(status["stop"], "child-lacks-start");
    assert_eq!(status["commands"], json!(["back", "end"]));

    factory.note("It takes `end`, and `back` to the step that made the list or to one before it, and to no later one.");
    let pending = factory.ok(&["pending"]);
    assert!(pending.contains("factory work back w1 "), "{pending}");
    assert!(pending.contains("factory work end w1"), "{pending}");
    assert!(!pending.contains("retry w1"), "{pending}");
    let back = |to| ["work", "back", "w1", "--to", to, "--remark", "Again."];
    for (line, told) in [
        (
            &["work", "retry", "w1"][..],
            "refused (no-retry): work `w1` is stopped at Audit and takes back, end",
        ),
        (
            &["work", "pass", "w1"],
            "refused (no-pass): work `w1` is stopped at Audit and takes back, end",
        ),
        (
            &back("Report"),
            "refused (no-back): work `w1` is stopped at Audit, which lists its child works, and goes back to it or to a step before it, not to Report",
        ),
    ] {
        let run = factory.run(line);
        assert_eq!(run.status, 1, "{line:?}: {}{}", run.stdout, run.stderr);
        assert!(run.stderr.contains(told), "{told} in {}", run.stderr);
    }

    factory.note("Sent back to the step before it, the parent comes to Audit again, which makes a new list, and that starts from what was collected.");
    let ended = factory.ok(&[&back("Plan")[..], &["--wait"]].concat());
    assert!(ended.contains("status: ended\n"), "{ended}");
    assert!(ended.contains("recorded commit: api again\n"), "{ended}");
    assert!(ended.contains("rounds used: 0 of 1\n"), "{ended}");
    assert_eq!(works(&factory), ["w1", "w2", "w3", "w4"]);
    let again = stand_in.of("w4").last_seen("Build");
    assert_eq!(again.repositories[0].start.as_deref(), Some("one"));
    assert!(stand_in.script_is_spent());
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

#[test]
fn a_second_list_makes_new_child_works_and_a_third_visit_passes_with_none() {
    for (kind, start) in [("children", None), ("collected", Some("two"))] {
        let factory = Factory::start(&format!("collected-second-list-{kind}"));
        set_up(&factory);
        factory.write(
            "checking",
            &format!(
                "flow checking\nrounds 2\nsession Audit class=strong {kind}=mend\nsession Review class=strong back=Audit\n"
            ),
        );
        factory.ok(&["flow", "add", "checking"]);
        let stand_in = &factory.stand_in;
        let again = || {
            let report = file("review.md", "One page is left.\n");
            not_passed("review.md", vec![report])
        };
        stand_in
            .of("w1")
            .then("Audit", listed(&["One.", "Two."], Vec::new()))
            .then("Review", again())
            .then("Audit", listed(&["Three."], Vec::new()))
            .then("Review", again())
            .then("Audit", passed(Vec::new()))
            .then("Review", passed(Vec::new()));
        for (work, commit) in [("w2", "one"), ("w3", "two"), ("w4", "three")] {
            let child = stand_in.of(work);
            child.then("Build", committed(passed(Vec::new()), commit));
        }

        factory.note("Review sends the parent back twice. The first time Audit lists one more child work, and the second time none.");
        let ended = factory.ok(&[&filing("checking")[..], &["--wait"]].concat());
        assert!(ended.contains("status: ended\n"), "{kind}: {ended}");
        assert!(ended.contains("  Audit visit 3: passed"), "{kind}: {ended}");
        assert!(ended.contains("rounds used: 2 of 2\n"), "{kind}: {ended}");
        assert_eq!(works(&factory), ["w1", "w2", "w3", "w4"], "{kind}");
        let request = factory.ok(&["work", "read", "w4", "factory/request.md"]);
        assert_eq!(request, "Three.", "{kind}");
        for child in ["w2", "w3", "w4"] {
            let seen = stand_in.of(child).seen();
            assert_eq!(seen.len(), 1, "{kind}: {child} is not opened again");
        }
        // the new one starts from what was collected, and one that stands alone from the base of the moment
        let third = stand_in.of("w4").last_seen("Build");
        assert_eq!(third.repositories[0].start.as_deref(), start, "{kind}");
        let commit = &stand_in.of("w1").last_seen("Review").repositories[0].commit;
        assert_eq!(commit.as_deref(), start.map(|_| "three"), "{kind}");
        assert!(stand_in.script_is_spent(), "{kind}");
        assert_eq!(stand_in.faults(), NO_FAULTS, "{kind}");
    }
}

// a session that waits until the test lets it go on
const WAITS_TO_GO: &str = r#"touch "$scenes/$session.ready"
while [ ! -e "$scenes/$session.go" ]; do sleep 0.05; done
"#;
// the end of a session with two child works
pub const LISTS: &str = r#"printf '%s' '{"verdict":"child-works","children":[{"request":"Fix the alert."},{"request":"Fix the mail."}]}' > "$result"
"#;
// a session that notes the history of both repositories, and commits in api under the name of its work
pub const COMMITS: &str = r#"git -C "$(repository api)" log --format=%s > "$scenes/$session.api"
git -C "$(repository web)" log --format=%s > "$scenes/$session.web"
cd "$(repository api)"
git commit --quiet --allow-empty --message "fix of $(basename "$scenes")"
"#;

// files w1 on the real programs, which writes to api and reads web
pub fn file_work(factory: &Factory, flow: &str) {
    let mut filing = vec!["work", "file", "bookshop", "--flow", flow];
    filing.extend(["--harness", "stand-in", "--repository", "api"]);
    filing.extend(["--read-only", "web", "Audit it."]);
    factory.ok(&filing);
}

pub fn files_of(work: &str) -> String {
    format!("state/factory/works/{work}")
}

// the commit in api that the executor keeps for the pushes and the child works of the work
pub fn handed_over(factory: &Factory, work: &str) -> String {
    let verification = format!("{}/verification/api.git", files_of(work));
    let reference = format!("refs/handed/factory/main/{work}");
    let commit = factory.git(&verification, &["rev-parse", &reference]);
    commit.trim().to_string()
}

pub fn recorded(shown: &str) -> &str {
    let recorded = shown.split_once("recorded commit: api ");
    let recorded = recorded.unwrap_or_else(|| panic!("no recorded commit in {shown}"));
    recorded.1.lines().next().unwrap()
}

#[test]
fn the_commits_of_collected_child_works_reach_the_parent_and_nothing_reaches_the_hosting() {
    let root = std::env::temp_dir().join(format!(
        "factory-collected-on-one-branch-{}",
        std::process::id()
    ));
    let path = || format!("{}:/usr/bin:/bin", root.join("bin").display());
    let Some(factory) = Factory::start_processes_with(
        "collected-on-one-branch",
        &[("PATH", path())],
        &[("PATH", path())],
    ) else {
        return;
    };
    program(&factory, "curl", "exit 1");
    program(&factory, "git", crate::executor::GIT);
    crate::executor::set_up(&factory);
    add_flows(&factory);
    // an ignored directory, such as the packages of a project
    let audits = r#"cd "$(repository api)"
mkdir ignored
echo '*' > ignored/.gitignore
git commit --quiet --allow-empty --message 'mark the alerts'
"#;
    scene_of(&factory, "w1", 1, &format!("{WAITS_TO_GO}{audits}{LISTS}"));
    let looks = r#"git -C "$(repository api)" log --format=%s > "$scenes/2.api"
ls "$(repository api)" > "$scenes/2.files"
"#;
    scene_of(&factory, "w1", 2, &format!("{looks}{WAITS_TO_GO}{PASSED}"));
    for work in ["w2", "w3"] {
        scene_of(&factory, work, 1, &format!("{COMMITS}{PASSED}"));
    }

    factory.note("Both base branches move while Audit runs, which commits in api and lists two child works that are collected.");
    file_work(&factory, "collecting");
    wait_for_file(&factory, "w1/1.ready");
    let moved = ["commit", "--quiet", "--allow-empty", "--message", "moved"];
    for repository in ["api", "web"] {
        factory.git(&mirror(repository), &moved);
    }
    factory.write("scenes/w1/1.go", "");
    wait_for_file(&factory, "w1/2.ready");

    factory.note("The first started at the commit of the parent, the second at that of the first, and both read web where the parent reads it.");
    let marked = "mark the alerts\nbase\n";
    let fixed = format!("fix of w2\n{marked}");
    assert_eq!(scene_file(&factory, "w2/1.api"), marked);
    assert_eq!(scene_file(&factory, "w3/1.api"), fixed);
    for work in ["w2", "w3"] {
        assert_eq!(scene_file(&factory, &format!("{work}/1.web")), "base\n");
    }

    factory.note("The parent has the last commit, for its pushes and in its clone, whose ignored files stay.");
    let [first, last] = ["w2", "w3"].map(|work| {
        let shown = factory.ok(&["work", "show", work]);
        assert!(shown.contains("status: ended\n"), "{shown}");
        recorded(&shown).to_string()
    });
    assert_ne!(first, last);
    let shown = factory.ok(&["work", "show", "w1"]);
    assert_eq!(recorded(&shown), last);
    assert_eq!(handed_over(&factory, "w1"), last);
    assert_eq!(
        scene_file(&factory, "w1/2.api"),
        format!("fix of w3\n{fixed}")
    );
    assert_eq!(scene_file(&factory, "w1/2.files"), "alert.rs\nignored\n");
    for work in ["w2", "w3"] {
        let gone = || !factory.path(&files_of(work)).exists();
        let mut looks = 0..500;
        while !gone() {
            assert!(looks.next().is_some(), "the files of {work} stay");
            thread::sleep(Duration::from_millis(20));
        }
    }

    factory.write("scenes/w1/2.go", "");
    show_until(&factory, "status: ended\n");
    let ran = crate::support::read(&factory.path("ran"));
    assert!(ran.contains(" git "), "{ran}");
    assert!(!ran.contains(" curl "), "{ran}");
}

#[test]
fn nothing_of_a_child_work_that_the_owner_ended_is_collected_and_the_next_gets_its_start_again() {
    let Some(mut factory) = Factory::start_processes("collected-ended-between") else {
        return;
    };
    crate::executor::set_up(&factory);
    add_flows(&factory);
    let mend = "flow mend\nrounds 1\nsession Build class=standard\nconsent Approve back=Build\n";
    factory.write("mend", mend);
    factory.ok(&["flow", "add", "mend"]);
    let audits =
        "git -C \"$(repository api)\" commit --quiet --allow-empty --message 'mark the alerts'\n";
    scene_of(&factory, "w1", 1, &format!("{audits}{LISTS}"));
    scene_of(&factory, "w1", 2, PASSED);
    scene_of(&factory, "w2", 1, &format!("{COMMITS}{PASSED}"));
    let asks = r#"printf '%s' '{"verdict":"question","questions":[{"question":"Which mail?"}]}' > "$result""#;
    scene_of(&factory, "w3", 1, asks);
    scene_of(&factory, "w3", 2, &format!("{COMMITS}{PASSED}"));

    factory.note("The first child work commits, and the owner ends it at its consent.");
    file_work(&factory, "collecting");
    let consent = "status: waiting for the owner's consent at Approve\n";
    let shown = show_work_until(&factory, "w2", consent);
    let dropped = recorded(&shown).to_string();
    let marked = recorded(&factory.ok(&["work", "show", "w1"])).to_string();
    assert_ne!(dropped, marked);
    factory.ok(&["work", "end", "w2"]);

    factory.note(
        "The second one asks before it committed anything, and its files are lost meanwhile.",
    );
    show_work_until(
        &factory,
        "w3",
        "status: waiting for the owner's answer at Build\n",
    );
    assert_eq!(handed_over(&factory, "w3"), marked);
    factory.kill("factory-executor");
    fs::remove_dir_all(factory.path(&files_of("w3"))).unwrap();
    factory.start_again("factory-executor");
    factory.ok(&["answer", "w3", "The first one."]);

    factory.note(
        "It gets its start from the parent again, and that is the state before the first one.",
    );
    let shown = show_work_until(&factory, "w3", consent);
    let kept = recorded(&shown).to_string();
    assert_eq!(scene_file(&factory, "w3/2.api"), "mark the alerts\nbase\n");
    factory.ok(&["consent", "w3", "pass"]);
    let ended = show_until(&factory, "status: ended\n");
    assert_eq!(recorded(&ended), kept);
}

#[test]
fn a_child_work_whose_start_is_lost_with_the_files_of_its_parent_stops_and_tells_so() {
    let Some(mut factory) = Factory::start_processes("collected-start-lost") else {
        return;
    };
    crate::executor::set_up(&factory);
    add_flows(&factory);
    let flow = "flow asking\nrounds 1\nsession Audit class=strong collected=mend\nconsent Approve back=Audit\n";
    factory.write("asking", flow);
    factory.ok(&["flow", "add", "asking"]);
    let audits =
        "git -C \"$(repository api)\" commit --quiet --allow-empty --message 'mark the alerts'\n";
    scene_of(&factory, "w1", 1, &format!("{audits}{LISTS}"));

    factory
        .note("The parent commits and stands at the consent on its list, and its files are lost.");
    file_work(&factory, "asking");
    let consent = "status: waiting for the owner's consent at Approve\n";
    let shown = show_until(&factory, consent);
    let commit = recorded(&shown).to_string();
    factory.kill("factory-executor");
    fs::remove_dir_all(factory.path(&files_of("w1"))).unwrap();
    factory.start_again("factory-executor");

    factory.note("The first child work cannot start where the parent stood. It stops, and its history says why.");
    factory.ok(&["consent", "w1", "pass"]);
    let shown = show_work_until(&factory, "w2", "status: stopped at Build: ");
    let lost = format!(
        "repository api: the recorded commit {commit} is lost: neither the hosting nor this machine has it, so it was never pushed or its branch is gone"
    );
    let stop = format!("the step did not finish after 2 fresh starts: {lost}\n");
    assert!(shown.contains(&stop), "{shown}");
    let told = format!("Build visit 1: a session did not finish: {lost}");
    assert_eq!(shown.matches(&told).count(), 3, "{shown}");
    let pending = factory.ok(&["pending"]);
    for command in ["retry w2", "back w2 ", "end w2"] {
        let command = format!("factory work {command}");
        assert!(pending.contains(&command), "{command} in {pending}");
    }
    show_until(&factory, WAITS);
    assert_eq!(works(&factory), ["w1", "w2"]);
}

#[test]
fn suspended_factory_work_holds_a_child_work_between_its_steps_and_its_parent_waits_on() {
    let factory = Factory::start("parent-suspended");
    set_up(&factory);
    for (name, steps) in [
        (
            "patch",
            "session Build class=standard\nsession Check class=fast\n",
        ),
        (
            "patching",
            "session Audit class=strong collected=patch\nsession Report class=fast\n",
        ),
    ] {
        factory.write(name, &format!("flow {name}\nrounds 1\n{steps}"));
        factory.ok(&["flow", "add", name]);
    }
    let stand_in = &factory.stand_in;
    let audit = committed(listed(&["One.", "Two."], Vec::new()), "audit");
    let parent = stand_in.of("w1");
    parent
        .then("Audit", audit)
        .then("Report", passed(Vec::new()));
    for (work, commit) in [("w2", "one"), ("w3", "two")] {
        let child = stand_in.of(work);
        child
            .then("Build", committed(passed(Vec::new()), commit))
            .then("Check", committed(passed(Vec::new()), commit));
    }
    let first = stand_in.of("w2");
    first.hold();

    factory.note("The owner suspends factory work while the first of two collected child works runs. It finishes its step and stands before the next one.");
    factory.ok(&filing("patching"));
    first.wait_running("Build");
    factory.ok(&["suspend"]);
    first.release();
    let suspended = "status: suspended at Check: factory work is suspended\n";
    show_work_until(&factory, "w2", suspended);
    // time enough for a step, had one been owed
    thread::sleep(Duration::from_millis(300));
    show_until(&factory, WAITS);
    assert_eq!(works(&factory), ["w1", "w2"]);
    assert_eq!(stand_in.seen().len(), 2, "no step starts");

    factory.note("After the resume all of them walk to their ends.");
    factory.ok(&["resume"]);
    let ended = show_until(&factory, "status: ended\n");
    assert!(ended.contains("recorded commit: api two\n"), "{ended}");
    let audit = "  Audit visit 1: child works, recorded api audit; session ";
    assert!(
        ended.contains(audit),
        "its child works did the rest: {ended}"
    );
    let took = |child: &str, commit: &str| (child.to_string(), commit.to_string());
    assert_eq!(taken(&factory), [took("w2", "one"), took("w3", "two")]);
    assert_eq!(works(&factory), ["w1", "w2", "w3"]);
    assert!(stand_in.script_is_spent());
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

// how many records of the store have this message, behind the number of each
fn recorded_as(factory: &Factory, message: &str) -> usize {
    let log = factory.git("data/factory/workspace", &["log", "--format=%s"]);
    log.lines().filter(|line| line.ends_with(message)).count()
}

#[test]
fn an_engine_killed_behind_a_collection_records_its_commit_the_next_child_work_and_the_cleanup_once()
 {
    let Some(mut factory) = Factory::start_processes("parent-killed-collecting") else {
        return;
    };
    crate::executor::set_up(&factory);
    add_flows(&factory);
    scene_of(&factory, "w1", 1, LISTS);
    scene_of(&factory, "w1", 2, PASSED);
    for work in ["w2", "w3"] {
        scene_of(&factory, work, 1, &format!("{COMMITS}{PASSED}"));
    }

    factory.note("The executor has brought the commit of the first child work to the parent, and the engine is killed before the record of it.");
    let collects = "collect w2, a child work of w1";
    refuse(&factory, collects);
    file_work(&factory, "collecting");
    show_until(&factory, "status: waiting for an executor at Audit: ");
    let first = factory.ok(&["work", "show", "w2"]);
    assert!(first.contains("status: ended\n"), "{first}");
    assert_eq!(handed_over(&factory, "w1"), recorded(&first));
    factory.kill("factory-engine");
    assert_eq!(works_on_disk(&factory), ["w1", "w2"]);

    factory.note("The next engine asks for the commit again and goes on from there.");
    refuse(&factory, "nothing");
    factory.start_again("factory-engine");
    let ended = show_until(&factory, "status: ended\n");
    assert_eq!(works(&factory), ["w1", "w2", "w3"]);
    let last = factory.ok(&["work", "show", "w3"]);
    assert_eq!(recorded(&ended), recorded(&last));
    assert_eq!(scene_file(&factory, "w3/1.api"), "fix of w2\nbase\n");
    show_work_until(&factory, "w3", "status: ended\n");
    for message in [collects, "file w3, a child work of w1", "w2 cleaned up"] {
        assert_eq!(recorded_as(&factory, message), 1, "{message}");
    }
    assert!(!factory.path(&files_of("w2")).exists());
}

// the works whose files the executor holds
fn works_on_disk(factory: &Factory) -> Vec<String> {
    let works = fs::read_dir(factory.path("state/factory/works")).unwrap();
    let mut works: Vec<_> = works
        .map(|work| work.unwrap().file_name().into_string().unwrap())
        .collect();
    works.sort();
    works
}

#[test]
fn child_works_whose_sessions_are_lost_with_the_engine_start_fresh_and_their_parent_waits_on() {
    let Some(mut factory) = Factory::start_processes("parent-killed-waiting") else {
        return;
    };
    crate::executor::set_up(&factory);
    add_flows(&factory);
    scene_of(&factory, "w1", 1, LISTS);
    scene_of(&factory, "w1", 2, PASSED);
    for work in ["w2", "w3"] {
        scene_of(
            &factory,
            work,
            1,
            "touch \"$scenes/runs\"\nread -r -t 60 _\n",
        );
        scene_of(&factory, work, 2, &format!("{WAITS_TO_GO}{PASSED}"));
    }

    factory.note("The engine is killed while two child works run side by side.");
    file_work(&factory, "listing");
    for work in ["w2", "w3"] {
        wait_for_file(&factory, &format!("{work}/runs"));
    }
    factory.kill("factory-engine");
    factory.start_again("factory-engine");
    for work in ["w2", "w3"] {
        wait_for_file(&factory, &format!("{work}/2.ready"));
    }
    show_until(&factory, WAITS);

    factory.note("Each used a fresh start of its visit, and the parent goes on behind both.");
    for work in ["w2", "w3"] {
        factory.write(&format!("scenes/{work}/2.go"), "");
        let shown = show_work_until(&factory, work, "status: ended\n");
        let lost = "  Build visit 1: a session did not finish: the engine stopped during the session; session standard, first, ";
        assert_eq!(shown.matches(lost).count(), 1, "{shown}");
        let passed = shown.lines().find(|line| line.contains("1: passed"));
        assert!(passed.unwrap().contains(", fresh start, "), "{shown}");
    }
    let shown = show_until(&factory, "status: ended\n");
    assert!(shown.contains("  Report visit 1: passed"), "{shown}");
    assert!(!shown.contains("Audit visit 2"), "{shown}");
    assert_eq!(works(&factory), ["w1", "w2", "w3"]);
}

#[test]
fn a_child_work_takes_no_repository_that_its_parent_lacks_and_a_collected_one_reads_where_that_does()
 {
    let factory = Factory::start("child-given-refused");
    set_up(&factory);
    for (name, address) in [("web", "github:owner/web"), ("docs", "github:owner/docs")] {
        let repository = format!("{name}={address}");
        let add = ["project", "repository", "bookshop", &repository];
        factory.ok(&[&add[..], &["--base", "main"]].concat());
    }
    let stand_in = &factory.stand_in;
    for (parent, flow, child) in [("w1", "collecting", "w2"), ("w3", "listing", "w4")] {
        let audit = listed(&["Fix it."], Vec::new());
        stand_in.of(parent).then("Audit", audit);
        let asks = question("Which list?", "the long one");
        stand_in.of(child).then("Build", asks);
        let mut filing = filing(flow).to_vec();
        filing.extend(["--repository", "api", "--read-only", "web"]);
        factory.ok(&filing);
        let asks = "status: waiting for the owner's answer at Build\n";
        show_work_until(&factory, child, asks);

        factory.note("The project has the repository and the parent does not, so its child work gets it neither to write nor to read.");
        let give = ["work", "repository", child];
        let refused = |arguments: &[&str], told: &str| {
            let run = factory.run(&[&give[..], arguments].concat());
            assert_eq!(run.status, 1, "{}{}", run.stdout, run.stderr);
            let refused = format!("factory: refused {told}\n");
            assert!(run.stderr.starts_with(&refused), "{}", run.stderr);
        };
        let lacks = format!(
            "(unknown-repository): work `{parent}`, the parent of `{child}`, has no repository `docs`, and a child work gets none that its parent lacks"
        );
        refused(&["docs"], &lacks);
        refused(&["docs", "--read-only"], &lacks);
        let shown = || factory.ok(&["work", "show", child]);
        if child == "w2" {
            factory.note("The commits of a collected one go to the parent, which only reads web.");
            let reads = "(not-writable): work `w1`, the parent of `w2`, only reads the repository `web`, so it cannot take what `w2` commits there";
            refused(&["web"], reads);
            assert!(shown().contains("web (read-only)"), "{}", shown());
        } else {
            factory.note("One that stands alone has a pull request of its own.");
            let gave = "gave w4 the repository web\n";
            assert!(
                factory
                    .ok(&["work", "repository", "w4", "web"])
                    .ends_with(gave)
            );
            assert!(shown().contains("web (write)"), "{}", shown());
        }
    }
    assert_eq!(stand_in.faults(), NO_FAULTS);
}

#[test]
fn a_collected_child_work_given_a_repository_of_its_parent_goes_on_from_the_commit_of_the_parent() {
    let Some(factory) = Factory::start_processes("child-given-collected") else {
        return;
    };
    crate::executor::set_up(&factory);
    add_flows(&factory);
    let audits = r#"for name in api web; do
git -C "$(repository "$name")" commit --quiet --allow-empty --message "mark $name"
done
printf '%s' '{"verdict":"child-works","children":[{"request":"Fix the alert.","repositories":[{"name":"api","writable":true}]}]}' > "$result"
"#;
    scene_of(&factory, "w1", 1, audits);
    let looks = r#"git -C "$(repository web)" log --format=%s > "$scenes/2.web"
"#;
    scene_of(&factory, "w1", 2, &format!("{looks}{PASSED}"));
    let asks = r#"git -C "$(repository api)" commit --quiet --allow-empty --message 'fix of api'
printf '%s' '{"verdict":"question","questions":[{"question":"The page too?"}]}' > "$result"
"#;
    scene_of(&factory, "w2", 1, asks);
    let commits = r#"git -C "$(repository web)" log --format=%s > "$scenes/2.web"
git -C "$(repository web)" commit --quiet --allow-empty --message 'fix of web'
"#;
    scene_of(&factory, "w2", 2, &format!("{commits}{PASSED}"));

    factory.note("The parent commits in both repositories and lists a child work for api alone, which commits there and asks the owner.");
    let mut filing = filing("collecting").to_vec();
    filing.extend(["--harness", "stand-in"]);
    factory.ok(&filing);
    let asks = "status: waiting for the owner's answer at Build\n";
    show_work_until(&factory, "w2", asks);

    factory.note("The owner gives it web too. It starts there where the parent stands, and the parent takes both commits.");
    factory.ok(&["work", "repository", "w2", "web"]);
    factory.ok(&["answer", "w2", "Yes, the page too."]);
    let ended = show_until(&factory, "status: ended\n");
    assert_eq!(scene_file(&factory, "w2/2.web"), "mark web\nbase\n");
    let web = scene_file(&factory, "w1/2.web");
    assert_eq!(web, "fix of web\nmark web\nbase\n");
    let child = factory.ok(&["work", "show", "w2"]);
    for repository in ["api", "web"] {
        let commit = |shown: &str| {
            let line = format!("recorded commit: {repository} ");
            let line = shown.lines().find(|shown| shown.starts_with(&line));
            line.map(String::from)
        };
        assert!(commit(&child).is_some(), "{child}");
        assert_eq!(commit(&ended), commit(&child));
    }
}
