// Child works that stand alone: a step lists them, the engine makes a work of each, and their parent waits for them.

use serde_json::{Value, json};

use crate::executor::{PASSED, scene_of, show_until, show_work_until};
use crate::lifecycle::hook_of_the_store;
use crate::support::{Factory, file, listed, passed, question};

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
    let mut waiting = factory.begin(&[&filing("listing")[..], &["--wait"]].concat());
    assert_eq!(waiting.accepted(), "filed w1\n");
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
    let run = waiting.finish(&factory);
    assert_eq!(run.status, 0, "{}{}", run.stdout, run.stderr);
    assert!(run.stdout.contains("status: ended\n"), "{}", run.stdout);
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
    assert_eq!(works(&factory), ["w1"]);
    let fail = ["consent", "w1", "fail", "--remark", "Too many.", "--wait"];
    let shown = factory.exits(10, &fail);
    assert!(shown.contains(consent), "{shown}");
    assert_eq!(works(&factory), ["w1"]);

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

    factory.note("The owner ends the child work, and with it the wait.");
    factory.ok(&["work", "end", "w2"]);
    show_until(&factory, "status: ended\n");
    let report = parent.last_seen("Report");
    assert_eq!(report.harness, "claude-code");
    let remark = crate::support::holds(&report.folder, "factory/remarks/1.md");
    assert_eq!(remark.as_deref(), Some("Name the pages.\n"));
    assert!(child.cancelled("w2").unwrap());
    assert!(stand_in.script_is_spent());
    assert_eq!(stand_in.faults(), NO_FAULTS);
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
