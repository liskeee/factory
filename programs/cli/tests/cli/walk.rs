use std::time::Duration;

use domain::{Conflict, RecordedCommit, RecordedPullRequest, StartReason, StopReason, Verdict};
use serde_json::{Value, json};
use workflow::{StepEnd, StepOutcome};

use crate::executor::{origin, show_until, show_work_until};
use crate::harnesses::KILO;
use crate::support::{
    Factory, file, holds, identified, listed, not_passed, passed, proposal, question, questions,
    read, used,
};

const SPECIFICATION_FLOW: &str = "flow specification
rounds 3
session Specification class=strong skill=grilling
session Mock class=strong skill=impeccable
consent Approve back=Specification
";

const BUILD_FLOW: &str = "flow build
rounds 3
session Plan class=strong skill=writing-plans
session Build class=standard skill=executing-plans
session Review class=strong back=Build
operation open-pull-request
operation wait-for-checks back=Build
";

const REQUEST: &str = "Readers get an email when a book they follow drops in price.";

fn set_up(factory: &Factory) {
    factory.write("specification.flow", SPECIFICATION_FLOW);
    factory.write("build.flow", BUILD_FLOW);
    factory.write("api.md", "Run the tests before every commit.\n");
    factory.write("web.md", "Every page keeps its address.\n");
    factory.note(
        "The owner sets up the project, its flows, project instructions and standing answers.",
    );
    factory.ok(&[
        "project",
        "add",
        "bookshop",
        "--repository",
        "api=github:owner/api",
        "--base",
        "main",
        "--repository",
        "web=github:owner/web",
        "--base",
        "main",
    ]);
    factory.add_skills(&["grilling", "impeccable", "writing-plans", "executing-plans"]);
    factory.ok(&["flow", "add", "specification.flow"]);
    factory.ok(&["flow", "add", "build.flow"]);
    factory.ok(&["instructions", "set", "bookshop", "api", "api.md"]);
    factory.ok(&["instructions", "set", "bookshop", "web", "web.md"]);
    factory.ok(&[
        "answers",
        "add",
        "Ask questions one at a time, with a recommendation.",
    ]);
    factory.ok(&[
        "answers",
        "add",
        "--project",
        "bookshop",
        "Every change of an address gets a redirect.",
    ]);
    factory.ok(&["answers", "list", "--project", "bookshop"]);
}

fn walk_specification(factory: &Factory) {
    let stand_in = &factory.stand_in;
    stand_in.then(
        "Specification",
        question(
            "Should the email go out once a day or at once?",
            "once a day",
        ),
    );
    factory.note("The owner files a specification work that reads both repositories.");
    let filed = factory.exits(
        10,
        &[
            "work",
            "file",
            "bookshop",
            "--flow",
            "specification",
            "--harness",
            "stand-in",
            "--read-only",
            "api",
            "--read-only",
            "web",
            "--wait",
            REQUEST,
        ],
    );
    assert!(filed.contains("filed w1"), "{filed}");
    assert!(
        filed.contains("question: Should the email go out once a day or at once?"),
        "{filed}"
    );
    assert!(filed.contains("recommendation: once a day"), "{filed}");

    let first = stand_in.last_seen("Specification");
    assert_eq!(
        holds(&first.folder, "factory/request.md").as_deref(),
        Some(REQUEST)
    );
    let instructions: Vec<&str> = first
        .instructions
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    assert_eq!(instructions, ["api.md", "web.md"]);
    assert!(
        first
            .standing_answers
            .contains("Ask questions one at a time")
    );
    assert!(
        first
            .standing_answers
            .contains("(bookshop) Every change of an address gets a redirect.")
    );

    let pending = factory.ok(&["pending"]);
    assert!(pending.contains("factory answer w1 <answer>"), "{pending}");

    stand_in
        .then(
            "Specification",
            passed(vec![
                file("specification-api.md", "# Price alerts in the api\n"),
                file("specification-web.md", "# Price alerts on the web\n"),
            ]),
        )
        .then(
            "Mock",
            passed(vec![file("mock.html", "<button>Follow price</button>\n")]),
        );
    factory.note("The owner answers the question and keeps the answer for the project.");
    let answered = factory.exits(
        10,
        &["answer", "--keep", "project", "--wait", "w1", "Once a day."],
    );
    assert!(
        answered.contains("waiting for the owner's consent at Approve"),
        "{answered}"
    );
    assert!(
        answered.contains("no checking step stands before this consent"),
        "{answered}"
    );
    assert!(answered.contains("steps/mock.html"), "{answered}");
    // the work writes to no repository
    assert!(!answered.contains("branch: "), "{answered}");
    let shown = factory.ok(&["--json", "work", "show", "w1"]);
    assert!(
        shown.contains(r#""branch":null,"#) && shown.contains(r#""pull_requests":[],"#),
        "{shown}"
    );

    let after_answer = stand_in.last_seen("Specification");
    assert!(
        holds(&after_answer.folder, "factory/answers/1.md")
            .unwrap()
            .contains("Answer: Once a day.")
    );
    assert!(
        after_answer
            .standing_answers
            .contains("(bookshop) Once a day.")
    );
    assert_eq!(
        after_answer.answered,
        ["Question: Should the email go out once a day or at once?\n\nAnswer: Once a day.\n"],
        "the fresh session after an answer belongs to the visit that asked"
    );
    assert_eq!(after_answer.reason, None);
    assert!(stand_in.last_seen("Mock").answered.is_empty());

    stand_in
        .then(
            "Specification",
            passed(vec![file(
                "specification-web.md",
                "# Price alerts on the web, green\n",
            )]),
        )
        .then(
            "Mock",
            passed(vec![file(
                "mock.html",
                "<button class=green>Follow price</button>\n",
            )]),
        );
    factory.note("The owner does not pass the consent, with a remark, and the work goes back to Specification.");
    let refused = factory.exits(
        10,
        &[
            "consent",
            "--remark",
            "Make the button green.",
            "--wait",
            "w1",
            "fail",
        ],
    );
    assert!(refused.contains("rounds used: 0 of 3"), "{refused}");
    let remarked = stand_in.last_seen("Specification");
    assert_eq!(
        holds(&remarked.folder, "factory/remarks/1.md").as_deref(),
        Some("Make the button green.\n")
    );
    assert_eq!(
        remarked.reason.as_deref(),
        Some(
            "The owner did not pass the consent step Approve and remarked:\nMake the button green."
        )
    );
    assert!(
        remarked.answered.is_empty(),
        "an answer of an earlier visit stays a file"
    );

    factory.note("The owner passes the consent and the work ends.");
    let ended = factory.ok(&["consent", "--wait", "w1", "pass"]);
    assert!(ended.contains("status: ended"), "{ended}");
    assert!(
        stand_in.cleaned("w1"),
        "a work that ends at a consent is cleaned up"
    );

    factory.note("The owner lists, reads and exports the work folder.");
    let files = factory.ok(&["work", "files", "w1"]);
    assert!(files.contains("steps/mock.html"), "{files}");
    assert!(files.contains("Mock visit 2"), "{files}");
    let mock = factory.ok(&["work", "read", "w1", "steps/mock.html"]);
    assert_eq!(mock, "<button class=green>Follow price</button>\n");
    factory.ok(&["work", "export", "w1", "exported-w1"]);
    assert_eq!(read(&factory.path("exported-w1/steps/mock.html")), mock);
    assert_eq!(
        read(&factory.path("exported-w1/factory/request.md")),
        REQUEST
    );
}

#[test]
fn the_specification_flow_walks_with_a_question_and_a_consent() {
    let factory = Factory::start("specification");
    set_up(&factory);
    walk_specification(&factory);
    assert!(factory.stand_in.script_is_spent());
}

#[test]
fn the_build_flow_walks_with_a_review_that_sends_the_work_back() {
    let factory = Factory::start("build");
    set_up(&factory);
    walk_specification(&factory);
    let stand_in = &factory.stand_in;
    stand_in
        .then(
            "Plan",
            passed(vec![file(
                "plan.md",
                "- [ ] price table\n- [ ] alert email\n",
            )]),
        )
        .then(
            "Build",
            passed(vec![file(
                "plan.md",
                "- [x] price table\n- [x] alert email\n",
            )]),
        )
        .then(
            "Review",
            not_passed(
                "review.md",
                vec![file(
                    "review.md",
                    "The alert email has no unsubscribe link.\n",
                )],
            ),
        )
        .then(
            "Build",
            passed(vec![file("pull-request/api.md", "Add price alerts\n")]),
        )
        .then(
            "Review",
            passed(vec![file(
                "review.md",
                "Matches the mock and the specification.\n",
            )]),
        )
        .then("open-pull-request", passed(Vec::new()))
        .then(
            "wait-for-checks",
            passed(vec![file("checks.log", "all checks green\n")]),
        );
    factory.note(
        "The owner files a build work that names the specification work as its earlier work.",
    );
    let ended = factory.ok(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "build",
        "--harness",
        "stand-in",
        "--earlier",
        "w1",
        "--repository",
        "api",
        "--wait",
        "Build the api part of price alerts from the specification of w1.",
    ]);
    assert!(ended.contains("filed w2"), "{ended}");
    assert!(
        ended.contains("Review visit 1: not passed, report steps/review.md"),
        "{ended}"
    );
    assert!(ended.contains("status: ended"), "{ended}");
    assert!(ended.contains("rounds used: 1 of 3"), "{ended}");

    let plan = stand_in.last_seen("Plan");
    assert!(holds(&plan.earlier, "steps/mock.html").is_some());
    let instructions: Vec<&str> = plan
        .instructions
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    assert_eq!(instructions, ["api.md"]);
    let second_build = stand_in.last_seen("Build");
    assert_eq!(second_build.visit, 2);
    assert_eq!(
        holds(&second_build.folder, "steps/review.md").as_deref(),
        Some("The alert email has no unsubscribe link.\n")
    );

    let files = factory.ok(&["work", "files", "w2"]);
    assert!(files.contains("Review visit 2"), "{files}");
    assert!(files.contains("factory/checks.log"), "{files}");
    let first_review = factory.ok(&[
        "work",
        "read",
        "--step",
        "Review",
        "--visit",
        "1",
        "w2",
        "steps/review.md",
    ]);
    assert_eq!(first_review, "The alert email has no unsubscribe link.\n");
    factory.note("A directory, a path through a file and a path out of the work name no file.");
    for path in [
        "steps/pull-request",
        "steps/pull-request/api.md/x",
        "../w1/steps/mock.html",
    ] {
        let run = factory.run(&["work", "read", "w2", path]);
        assert_eq!((run.status, run.stdout.as_str()), (1, ""), "{path}");
        assert!(
            run.stderr.starts_with("factory: refused (unknown-file): "),
            "{path}: {}",
            run.stderr
        );
    }
    assert!(stand_in.script_is_spent());
}

#[test]
fn the_checking_step_runs_on_the_checking_harness_the_project_named_when_the_work_was_filed() {
    use StartReason::{AfterAnswer, FirstRun, FreshStart, Round};
    let factory = Factory::start("checking-harness");
    set_up(&factory);
    factory.write("kilo.json", KILO);
    factory.ok(&["harness", "add", "kilo.json"]);
    let filing = [
        "work",
        "file",
        "bookshop",
        "--flow",
        "build",
        "--harness",
        "stand-in",
        "Fix the lint.",
    ];
    let stand_in = &factory.stand_in;
    let (before, after) = (stand_in.of("w1"), stand_in.of("w2"));
    for step in ["Plan", "Build", "Review"] {
        before.then(step, passed(Vec::new()));
    }
    after
        .then("Plan", passed(Vec::new()))
        .then("Build", passed(Vec::new()))
        .then_failure("Review", "the session was lost")
        .then("Review", question("Which lint?", "the strict one"))
        .then(
            "Review",
            not_passed("review.md", vec![file("review.md", "It is red.\n")]),
        )
        .then("Build", passed(Vec::new()))
        .then("Review", passed(Vec::new()));
    for work in [&before, &after] {
        work.then("open-pull-request", passed(Vec::new()))
            .then("wait-for-checks", passed(Vec::new()));
    }

    factory.note("The project names codex as its active harness and no checking one, and w1 is filed on the stand-in harness and plans. Then the project names kilo as its checking harness, and w2 is filed as w1 was.");
    let naming = ["project", "harness", "bookshop", "codex"];
    factory.ok(&naming);
    before.hold();
    factory.ok(&filing);
    before.wait_running("Plan");
    factory.ok(&[&naming[..], &["--checking", "kilo"]].concat());
    factory.exits(10, &[&filing[..], &["--wait"]].concat());

    factory.note("The owner answers the question of the Review of w2, and its next session runs.");
    after.hold();
    factory.ok(&["answer", "w2", "The strict one."]);
    show_work_until(
        &factory,
        "w2",
        "\nsession: Review visit 1, strong, after answer, ",
    );
    let shown = || -> Value {
        serde_json::from_str(&factory.ok(&["--json", "work", "show", "w2"])).unwrap()
    };
    let running = shown();
    assert_eq!(running["ok"]["harness"], "stand-in");
    assert_eq!(running["ok"]["session"]["harness"], "kilo");

    factory.note("Both works walk to their end.");
    before.release();
    after.release();
    assert!(stand_in.cleaned("w1") && stand_in.cleaned("w2"));
    let (own, kilo) = (("stand-in", None), ("kilo", Some(KILO)));
    let orders = after.seen();
    let orders: Vec<_> = orders
        .iter()
        .map(|order| {
            let harness = (order.harness.as_str(), order.configuration.as_deref());
            (order.step.as_str(), order.start_reason, harness)
        })
        .collect();
    assert_eq!(
        orders,
        [
            ("Plan", FirstRun, own),
            ("Build", FirstRun, own),
            ("Review", FirstRun, kilo),
            ("Review", FreshStart, kilo),
            ("Review", AfterAnswer, kilo),
            ("Build", Round, own),
            ("Review", Round, kilo),
            ("open-pull-request", FirstRun, own),
            ("wait-for-checks", FirstRun, own),
        ]
    );
    let ended = shown();
    let history = ended["ok"]["history"].as_array().unwrap();
    let recorded: Vec<_> = history
        .iter()
        .filter_map(|entry| {
            let harness = entry["session"]["harness"].as_str()?;
            Some((entry["step"].as_str()?, harness))
        })
        .collect();
    let sessions: Vec<_> = orders[..7]
        .iter()
        .map(|(step, _, (harness, _))| (*step, *harness))
        .collect();
    assert_eq!(recorded, sessions);
    assert_eq!(
        before.last_seen("Review").harness,
        "stand-in",
        "a work filed while the project named no checking harness is checked on its own, not on the active one"
    );
    assert!(stand_in.script_is_spent());
    assert!(stand_in.faults().is_empty());
}

fn red_round(stand_in: &crate::support::StandIn) {
    stand_in
        .then("Build", passed(Vec::new()))
        .then("Review", passed(Vec::new()))
        .then("open-pull-request", passed(Vec::new()))
        .then(
            "wait-for-checks",
            not_passed("checks.log", vec![file("checks.log", "lint failed\n")]),
        );
}

#[test]
fn a_limit_of_three_rounds_stops_at_the_fourth_red_and_the_owner_answers_the_stop() {
    let factory = Factory::start("rounds");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in.then("Plan", passed(Vec::new()));
    for _ in 0..4 {
        red_round(stand_in);
    }
    let run = factory.run(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "build",
        "--harness",
        "stand-in",
        "--wait",
        "Fix the lint.",
    ]);
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout
            .contains("status: stopped at wait-for-checks: the round limit is reached\ntakes: retry, back, pass, end\n"),
        "{}",
        run.stdout
    );
    assert!(run.stdout.contains("rounds used: 3 of 3"), "{}", run.stdout);
    assert!(
        run.stdout.contains("wait-for-checks visit 4: not passed"),
        "{}",
        run.stdout
    );
    let pending = factory.ok(&["pending", "--project", "bookshop"]);
    assert_eq!(
        pending,
        "bookshop w1: stopped at wait-for-checks: the round limit is reached
    factory work retry w1 [--rounds <N>]
    factory work back w1 --to <step> --remark <remark>
    factory work pass w1
    factory work end w1
"
    );
    assert!(stand_in.script_is_spent());

    factory.note(
        "The owner gives the work one more round; its checks are red again and it stops again.",
    );
    red_round(stand_in);
    let run = factory.run(&["work", "retry", "w1", "--wait"]);
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    assert!(run.stdout.starts_with("retried w1\n"), "{}", run.stdout);
    assert!(run.stdout.contains("rounds used: 4 of 4"), "{}", run.stdout);
    assert!(
        run.stdout.contains("  owner: retry at wait-for-checks\n"),
        "{}",
        run.stdout
    );
    assert_eq!(
        stand_in.last_seen("Build").reason.as_deref(),
        Some(
            "The step wait-for-checks did not pass and sent the work back; its report is factory/checks.log in the work folder."
        )
    );

    factory.note("The owner sends the work back to Plan with a remark, which uses no round.");
    stand_in.then("Plan", passed(Vec::new()));
    red_round(stand_in);
    let run = factory.run(&[
        "work",
        "back",
        "w1",
        "--to",
        "Plan",
        "--remark",
        "Plan the lint fix first.",
        "--wait",
    ]);
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout.starts_with("sent w1 back to Plan\n"),
        "{}",
        run.stdout
    );
    assert!(run.stdout.contains("rounds used: 4 of 4"), "{}", run.stdout);
    assert!(
        run.stdout.contains("  owner: back at wait-for-checks\n  owner's remark factory/remarks/1.md\n  Plan visit 2: passed; session strong, owner command, "),
        "{}",
        run.stdout
    );
    let plan = stand_in.last_seen("Plan");
    assert_eq!(
        plan.reason.as_deref(),
        Some("The owner sent the work back to this step and remarked:\nPlan the lint fix first.")
    );
    assert_eq!(
        holds(&plan.folder, "factory/remarks/1.md").as_deref(),
        Some("Plan the lint fix first.\n")
    );

    factory.note("The owner changes to a flow with fewer rounds than the work has used, and then gives it two more.");
    let short = BUILD_FLOW.replace("flow build\nrounds 3", "flow short\nrounds 1");
    factory.write("short.flow", &short);
    factory.ok(&["flow", "add", "short.flow"]);
    red_round(stand_in);
    let changed = ["work", "flow", "w1", "short", "--at", "Build", "--wait"];
    let stopped = factory.exits(11, &changed);
    assert!(stopped.contains("rounds used: 4 of 1"), "{stopped}");
    red_round(stand_in);
    red_round(stand_in);
    let stopped = factory.exits(11, &["work", "retry", "w1", "--rounds", "2", "--wait"]);
    assert!(stopped.contains("rounds used: 6 of 6"), "{stopped}");
    factory.note(
        "The owner gives more rounds than the limit can count, which leaves the limit at its top.",
    );
    stand_in.then("Build", question("Which lint?", "the strict one"));
    let most = u32::MAX.to_string();
    let waits = factory.exits(10, &["work", "retry", "w1", "--rounds", &most, "--wait"]);
    assert!(
        waits.contains(&format!("rounds used: 7 of {most}")),
        "{waits}"
    );
    red_round(stand_in);
    factory.exits(11, &changed);

    factory
        .note("The owner passes the step against its red checks, and the work walks to its end.");
    let run = factory.run(&["work", "pass", "w1", "--wait"]);
    assert_eq!(run.status, 0, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout.starts_with("passed the stopped step of w1\n"),
        "{}",
        run.stdout
    );
    assert!(run.stdout.contains("status: ended\n"), "{}", run.stdout);
    assert!(
        run.stdout.contains("  owner: passed wait-for-checks\n"),
        "{}",
        run.stdout
    );
    assert!(stand_in.script_is_spent());
    assert_eq!(
        stand_in.cancelled("w1"),
        Some(false),
        "the cleanup of a work that walked its flow leaves its pull requests to the owner"
    );
    for (command, code) in [
        ("retry", "no-retry"),
        ("pass", "no-pass"),
        ("end", "already-ended"),
    ] {
        let run = factory.run(&["work", command, "w1"]);
        assert_eq!(run.status, 1);
        assert!(run.stderr.contains(code), "{}", run.stderr);
    }
}

#[test]
fn a_stop_refuses_the_commands_it_does_not_take_and_the_owner_ends_a_work_in_any_state() {
    let factory = Factory::start("stops");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in.then(
        "Plan",
        not_passed(
            "plan.md",
            vec![file("plan.md", "The request names no page.\n")],
        ),
    );
    let run = factory.run(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "build",
        "--harness",
        "stand-in",
        "--wait",
        "Make it better.",
    ]);
    assert!(
        run.stdout.contains(
            "status: stopped at Plan: a step did not pass and the flow names no step to go back to\ntakes: retry, back, end\n"
        ),
        "{}",
        run.stdout
    );
    assert!(run.stdout.contains("rounds used: 0 of 3"), "{}", run.stdout);

    let refused = |arguments: &[&str], code: &str| {
        let run = factory.run(arguments);
        assert_eq!(run.status, 1, "{}{}", run.stdout, run.stderr);
        assert!(run.stderr.contains(code), "{}", run.stderr);
        run.stderr
    };
    let no_pass = refused(&["work", "pass", "w1"], "no-pass");
    assert!(no_pass.contains("takes retry, back, end"), "{no_pass}");
    refused(
        &["work", "retry", "w1", "--rounds", "2"],
        "(rounds-without-limit): work `w1` is not stopped at its round limit; it is now stopped Plan 1\n",
    );
    refused(
        &["work", "back", "w1", "--to", "Deploy", "--remark", "Go."],
        "unknown-step",
    );
    let usage = factory.run(&["work", "back", "w1", "--to", "Plan"]);
    assert_eq!(usage.status, 2, "{}", usage.stderr);
    let usage = factory.run(&["work", "retry", "w1", "--rounds", "0"]);
    assert_eq!(usage.status, 2, "{}", usage.stderr);

    factory.note("The owner runs the stopped step again; it asks, and the owner ends the work instead of answering.");
    stand_in.then("Plan", question("Which page?", "the price page"));
    let run = factory.exits(10, &["work", "retry", "w1", "--wait"]);
    assert!(
        run.contains("waiting for the owner's answer at Plan"),
        "{run}"
    );
    assert_eq!(stand_in.last_seen("Plan").visit, 2);
    assert_eq!(
        stand_in.last_seen("Plan").reason.as_deref(),
        Some(
            "This step did not pass and the owner runs it again; its report is steps/plan.md in the work folder."
        )
    );
    let ended = factory.ok(&["work", "end", "w1"]);
    assert_eq!(identified(&ended).1, "ended w1\n");
    let show = factory.ok(&["work", "show", "w1"]);
    assert!(show.contains("status: ended by the owner\n"), "{show}");
    assert!(show.contains("  owner: end at Plan\n"), "{show}");
    assert_eq!(factory.ok(&["pending"]), "nothing waits for the owner\n");
    refused(&["answer", "w1", "The price page."], "no-question");
    assert_eq!(
        stand_in.cancelled("w1"),
        Some(true),
        "the cleanup of a work the owner ended closes its pull requests"
    );
    assert!(stand_in.script_is_spent());
}

#[test]
fn a_step_asks_several_questions_and_one_answer_answers_them_all() {
    let factory = Factory::start("questions");
    set_up(&factory);
    factory.write("fix.flow", FIX_FLOW);
    factory.ok(&["flow", "add", "fix.flow"]);
    let stand_in = &factory.stand_in;
    stand_in
        .then(
            "Build",
            questions(&[
                ("hello.txt or hi.txt?", Some("hello.txt")),
                ("Polish or English?", None),
            ]),
        )
        .then("Build", passed(Vec::new()))
        .then("Check", passed(Vec::new()));
    factory.note("A step ends with two questions in one result, the first with a recommendation.");
    let asked = factory.exits(
        10,
        &[
            "work",
            "file",
            "bookshop",
            "--flow",
            "fix",
            "--harness",
            "stand-in",
            "--repository",
            "api",
            "--wait",
            "Greet the readers.",
        ],
    );
    assert!(
        asked.contains(
            "waiting for the owner's answer at Build\n\
             question 1: hello.txt or hi.txt?\n\
             recommendation 1: hello.txt\n\
             question 2: Polish or English?\n"
        ),
        "{asked}"
    );
    let shown = factory.ok(&["--json", "work", "show", "w1"]);
    assert!(
        shown.contains(
            r#""questions":[{"question":"hello.txt or hi.txt?","recommendation":"hello.txt"},{"question":"Polish or English?","recommendation":null}]"#
        ),
        "{shown}"
    );
    let pending = factory.ok(&["pending"]);
    assert!(
        pending.contains(
            "Build asks: 1. hello.txt or hi.txt? (recommended: hello.txt); 2. Polish or English?\n"
        ),
        "{pending}"
    );

    factory.note("One answer answers both, and the answer file numbers the questions.");
    factory.exits(0, &["answer", "--wait", "w1", "hello.txt, in English."]);
    assert_eq!(
        holds(&stand_in.last_seen("Build").folder, "factory/answers/1.md").as_deref(),
        Some(
            "Question: 1. hello.txt or hi.txt?\n2. Polish or English?\n\nAnswer: hello.txt, in English.\n"
        )
    );
    assert!(stand_in.script_is_spent());
}

const FIX_FLOW: &str = "flow fix
rounds 1
session Build class=standard
session Check class=strong back=Build
";

#[test]
fn a_retry_after_a_question_still_says_why_the_work_came_back_to_the_step() {
    let factory = Factory::start("retry-after-question");
    set_up(&factory);
    factory.write("fix.flow", FIX_FLOW);
    factory.ok(&["flow", "add", "fix.flow"]);
    let stand_in = &factory.stand_in;
    let killed = || StepEnd::Unfinished {
        reason: "killed by SIGKILL".into(),
        known: false,
        usage: None,
        stop: None,
        cause: None,
    };
    let faults = vec![file("check.md", "The typo stands twice.\n")];
    let another = vec![file("proposal.md", "The build flow suits it.\n")];
    stand_in
        .then("Build", passed(Vec::new()))
        .then("Check", not_passed("check.md", faults))
        .then("Build", question("Which page?", "the price page"))
        .then_end("Build", killed())
        .then("Build", proposal("proposal.md", another))
        .then_end("Build", killed())
        .then("Build", passed(Vec::new()))
        .then("Check", passed(Vec::new()));
    factory.note("Check sends the work back to Build, which asks. The session after the answer is killed, and the owner retries. Then the same happens after a flow proposal that the owner declines.");
    let filing = ["work", "file", "bookshop", "--flow", "fix", "--harness"];
    let filing = [&filing[..], &["stand-in", "--wait", "Fix the typo."]].concat();
    factory.exits(10, &filing);
    factory.exits(11, &["answer", "--wait", "w1", "The price page."]);
    factory.exits(10, &["work", "retry", "--wait", "w1"]);
    factory.exits(11, &["answer", "--wait", "w1", "Stay with this flow."]);
    factory.exits(0, &["work", "retry", "--wait", "w1"]);

    let page = "Question: Which page?\n\nAnswer: The price page.\n";
    let flow = "Proposal: steps/proposal.md\n\nAnswer: Stay with this flow.\n";
    let mut builds = stand_in.seen();
    builds.retain(|request| request.step == "Build");
    let answered: Vec<_> = builds.iter().map(|b| (b.visit, &b.answered[..])).collect();
    assert_eq!(
        answered,
        [
            (1, &[][..]),
            (2, &[]),
            (2, &[page.to_string()]),
            // the answers of an earlier visit are files of the factory
            (3, &[]),
            (3, &[flow.to_string()]),
            (4, &[]),
        ]
    );
    assert_eq!(builds[0].reason, None);
    for build in &builds[1..] {
        assert_eq!(
            build.reason.as_deref(),
            Some(
                "The step Check did not pass and sent the work back; its report is steps/check.md in the work folder."
            ),
            "visit {} after {:?}",
            build.visit,
            build.answered
        );
    }
    assert!(stand_in.script_is_spent());
}

#[test]
fn a_step_proposes_a_change_of_the_flow_the_owner_declines_it_and_then_changes_the_flow() {
    let factory = Factory::start("proposal");
    set_up(&factory);
    factory.write("fix.flow", FIX_FLOW);
    factory.ok(&["flow", "add", "fix.flow"]);
    let stand_in = &factory.stand_in;
    let proposed = || {
        proposal(
            "proposal.md",
            vec![file(
                "proposal.md",
                "A one-line fix: the fix flow suits it.\n",
            )],
        )
    };
    stand_in.then("Plan", proposed());
    factory.note("Plan proposes the fix flow in place of the build flow.");
    let run = factory.run(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "build",
        "--harness",
        "stand-in",
        "--wait",
        "Fix the typo on the price page.",
    ]);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout.contains(
            "status: waiting for the owner's word on a flow proposal at Plan\nproposal: steps/proposal.md\n"
        ),
        "{}",
        run.stdout
    );
    assert!(
        run.stdout
            .contains("  Plan visit 1: flow proposal, report steps/proposal.md"),
        "{}",
        run.stdout
    );
    assert_eq!(
        factory.ok(&["pending"]),
        "bookshop w1: Plan proposes a change of the flow: steps/proposal.md
    factory work flow w1 <flow> [--at <step>]
    factory answer w1 <answer>
    factory work end w1
"
    );
    let refused = |arguments: &[&str], code: &str| {
        let run = factory.run(arguments);
        assert_eq!(run.status, 1, "{}{}", run.stdout, run.stderr);
        assert!(run.stderr.contains(code), "{}", run.stderr);
    };
    refused(&["work", "flow", "w1", "release"], "unknown-flow");
    refused(
        &["work", "flow", "w1", "fix", "--at", "Deploy"],
        "unknown-step",
    );

    factory.note("The owner declines the proposal with an answer, and Plan runs again in a fresh session of the same visit.");
    stand_in.then("Plan", proposed());
    let run = factory.exits(10, &["answer", "--wait", "w1", "Stay with the build flow."]);
    assert!(run.contains("flow proposal at Plan"), "{run}");
    let seen = stand_in.last_seen("Plan");
    assert_eq!(seen.visit, 1);
    assert_eq!(
        seen.answered,
        ["Proposal: steps/proposal.md\n\nAnswer: Stay with the build flow.\n"]
    );

    factory.note("The owner accepts the second proposal; the fix flow has no Plan, so the work goes on at its first step.");
    stand_in.then("Build", passed(Vec::new()));
    stand_in.then("Check", passed(Vec::new()));
    let run = factory.ok(&["work", "flow", "--wait", "w1", "fix"]);
    assert!(run.contains("status: ended\n"), "{run}");
    assert!(
        run.contains(
            "  owner: changed the flow at Plan to fix at Build\n  Build visit 1: passed; session "
        ),
        "{run}"
    );
    assert!(run.contains("rounds used: 0 of 1"), "{run}");
    refused(&["work", "flow", "w1", "build"], "not-waiting");
    assert!(stand_in.script_is_spent());
}

#[test]
fn the_audit_flow_ends_with_the_child_works_of_the_list_that_the_owner_passed() {
    let factory = Factory::start("child-works");
    set_up(&factory);
    factory.add_skills(&["audit", "fix"]);
    let stand_in = &factory.stand_in;
    let audit = || vec![file("audit.md", "Two pages read the price twice.\n")];
    stand_in.then(
        "Audit",
        listed(&["Fix the list.", "Fix the page."], audit()),
    );

    factory.note("The audit flow of the library: Audit leaves a report and ends with a list of child works, and Approve is the step behind it.");
    let filing = [
        "work",
        "file",
        "bookshop",
        "--flow",
        "audit",
        "--harness",
        "stand-in",
        "--wait",
        "Audit the price pages.",
    ];
    let shown = factory.exits(10, &filing);
    for line in [
        "status: waiting for the owner's consent at Approve\n",
        "  Audit visit 1: child works (steps/audit.md); session strong, first, ",
        "rounds used: 0 of 3\n",
    ] {
        assert!(shown.contains(line), "{line} in {shown}");
    }
    let view = factory.exits(0, &["--json", "work", "show", "w1"]);
    let view: Value = serde_json::from_str(&view).unwrap();
    let entry = &view["ok"]["history"][0];
    assert_eq!(entry["verdict"], json!("child works"));
    assert_eq!(entry["report"], Value::Null);

    factory.note("The owner sends the work back, which uses no round as from any consent, and passes the second list.");
    stand_in.then("Audit", listed(&["Fix the list."], Vec::new()));
    let back = [
        "consent",
        "w1",
        "fail",
        "--remark",
        "The page is fine.",
        "--wait",
    ];
    let shown = factory.exits(10, &back);
    assert!(shown.contains("rounds used: 0 of 3\n"), "{shown}");
    let asks = question("Which list?", "the long one");
    stand_in.of("w2").then("Build", asks);
    factory.ok(&["consent", "w1", "pass"]);
    show_until(&factory, "status: waiting for child works at Audit\n");

    factory.note("The child work runs the fix flow. It is the last thing the audit waits for, also where the owner ends it.");
    let fix = "w2  bookshop  fix  stand-in  waiting for the owner's answer at Build\n";
    show_work_until(
        &factory,
        "w2",
        "status: waiting for the owner's answer at Build",
    );
    let list = factory.ok(&["work", "list"]);
    assert!(list.contains(fix), "{list}");
    factory.ok(&["work", "end", "w2"]);
    let ended = show_until(&factory, "status: ended\n");
    assert!(
        ended.contains("  Audit visit 2: child works; session strong, round, "),
        "{ended}"
    );
    assert!(stand_in.script_is_spent());
}

#[test]
fn a_change_of_flow_goes_on_at_the_step_of_the_same_name_and_at_the_step_the_owner_names() {
    let factory = Factory::start("flow-at");
    set_up(&factory);
    factory.write("fix.flow", FIX_FLOW);
    factory.ok(&["flow", "add", "fix.flow"]);
    factory.write(
        "checked.flow",
        "flow checked\nrounds 1\nsession Prepare class=fast\nsession Build class=standard\nsession Check class=strong back=Build\n",
    );
    factory.ok(&["flow", "add", "checked.flow"]);
    let stand_in = &factory.stand_in;
    let proposed = || {
        proposal(
            "proposal.md",
            vec![file("proposal.md", "Another flow suits it.\n")],
        )
    };
    stand_in
        .then("Build", passed(Vec::new()))
        .then("Check", proposed());
    let run = factory.run(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "fix",
        "--harness",
        "stand-in",
        "--wait",
        "Fix the typo on the price page.",
    ]);
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);

    factory.note("The owner changes to a flow that holds Check as its third step, and the work goes on at Check.");
    stand_in.then("Check", proposed());
    let run = factory.run(&["work", "flow", "--wait", "w1", "checked"]);
    assert!(
        run.stdout
            .contains("  owner: changed the flow at Check to checked at Check\n"),
        "{}{}",
        run.stdout,
        run.stderr
    );
    assert_eq!(run.status, 10, "{}{}", run.stdout, run.stderr);

    factory.note("The build flow holds no Check; the owner names its third step with --at.");
    stand_in
        .then("Review", passed(Vec::new()))
        .then("open-pull-request", passed(Vec::new()))
        .then("wait-for-checks", passed(Vec::new()));
    let run = factory.run(&["work", "flow", "--wait", "w1", "build", "--at", "Review"]);
    assert!(
        run.stdout
            .contains("  owner: changed the flow at Check to build at Review\n"),
        "{}{}",
        run.stdout,
        run.stderr
    );
    assert_eq!(run.status, 0, "{}{}", run.stdout, run.stderr);
    assert!(stand_in.script_is_spent());
}

#[test]
fn a_consent_step_shows_the_last_report_of_each_checking_step_and_operation() {
    let factory = Factory::start("last-reports");
    set_up(&factory);
    let flow = FIX_FLOW.replace("flow fix", "flow approved")
        + "operation open-pull-request\nconsent Approve back=Build\nconsent Release back=Build\n";
    factory.write("approved.flow", &flow);
    factory.ok(&["flow", "add", "approved.flow"]);
    let stand_in = &factory.stand_in;
    let checked = StepOutcome {
        verdict: Verdict::Passed {
            report: Some("check.md".into()),
        },
        ..passed(vec![file("check.md", "The typo is gone.\n")])
    };
    let faults = vec![file("faults.md", "The typo stands twice.\n")];
    stand_in
        .then("Build", passed(Vec::new()))
        .then("Check", not_passed("faults.md", faults))
        .then("Build", passed(Vec::new()))
        .then("Check", checked)
        .then("open-pull-request", passed(Vec::new()));
    factory.note("Check sends the work back once, then passes and names its report, and the work waits at the consent step.");
    let shown = factory.exits(
        10,
        &[
            "work",
            "file",
            "bookshop",
            "--flow",
            "approved",
            "--harness",
            "stand-in",
            "--wait",
            "Fix the typo on the price page.",
        ],
    );
    let reports = "\n  last report of each checking step and operation:
    Check visit 2: steps/check.md
    open-pull-request visit 1: no report
  rounds used: 1 of 1
    Check visit 1: steps/faults.md
  branch: factory/main/w1
  files changed since the previous consent:
";
    for lines in [
        "\n  Check visit 2: passed, report steps/check.md (steps/check.md); session ",
        "\nconsent Approve shows:\n  walked since the previous consent:\n    Build visit 1: passed; session ",
        &format!("{reports}    steps/check.md\n    steps/faults.md\n"),
    ] {
        assert!(shown.contains(lines), "{lines} in {shown}");
    }

    factory.note("The owner passes Approve and adds a remark. Release shows the same reports, though no step ran since, and the remark as all that came after Approve.");
    factory.exits(10, &["consent", "--wait", "w1", "pass"]);
    factory.ok(&["work", "remark", "w1", "Publish it today."]);
    let shown = factory.ok(&["work", "show", "w1"]);
    let block = format!(
        "\nconsent Release shows:\n  walked since the previous consent:\n    owner's remark factory/remarks/1.md{reports}    factory/remarks/1.md\n"
    );
    assert!(shown.ends_with(&block), "{block} at the end of {shown}");
    assert!(stand_in.script_is_spent());
}

#[test]
fn a_remark_of_a_passed_consent_is_a_file_of_the_next_step_and_no_reason_of_its_visit() {
    let factory = Factory::start("passed-consent");
    set_up(&factory);
    factory.write(
        "release.flow",
        "flow release\nrounds 1\nsession Build class=standard\nconsent Approve back=Build\nsession Release class=fast\n",
    );
    factory.ok(&["flow", "add", "release.flow"]);
    let stand_in = &factory.stand_in;
    stand_in
        .then("Build", passed(Vec::new()))
        .then("Build", passed(Vec::new()))
        .then("Release", passed(Vec::new()));
    factory.exits(
        10,
        &[
            "work",
            "file",
            "bookshop",
            "--flow",
            "release",
            "--harness",
            "stand-in",
            "--wait",
            REQUEST,
        ],
    );

    factory.note("The owner does not pass the consent, and the remark is why Build runs again.");
    let consent = ["consent", "--wait", "w1", "--remark"];
    factory.exits(10, &[&consent[..], &["Name the price.", "fail"]].concat());
    assert_eq!(
        stand_in.last_seen("Build").reason.as_deref(),
        Some("The owner did not pass the consent step Approve and remarked:\nName the price.")
    );

    factory.note("The owner passes the consent and adds a remark, which the next step finds among its files.");
    factory.ok(&[&consent[..], &["Publish it on Monday.", "pass"]].concat());
    let release = stand_in.last_seen("Release");
    assert_eq!(release.reason, None);
    assert_eq!(
        holds(&release.folder, "factory/remarks/2.md").as_deref(),
        Some("Publish it on Monday.\n")
    );
    assert!(stand_in.script_is_spent());
}

const HOSTED_FLOW: &str = "flow hosted
rounds 3
session Build class=standard
operation open-pull-request back=Build
operation wait-for-checks back=Build
";

fn file_hosted(factory: &Factory) -> crate::support::Run {
    factory.write("hosted.flow", HOSTED_FLOW);
    factory.ok(&["flow", "add", "hosted.flow"]);
    factory.run(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "hosted",
        "--harness",
        "stand-in",
        "--repository",
        "api",
        "--wait",
        "Add price alerts.",
    ])
}

#[test]
fn outcomes_of_the_hosting_outside_the_change_stop_the_work_for_the_owner() {
    let factory = Factory::start("hosting-stops");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in.then("Build", passed(Vec::new())).then_end(
        "open-pull-request",
        StepEnd::Stopped {
            reason: StopReason::HostingRefused {
                cause: "the branch is protected (repository api)".into(),
                open: Vec::new(),
            },
            pull_requests: Vec::new(),
            pushed: Vec::new(),
        },
    );
    let run = file_hosted(&factory);
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout.contains(
            "status: stopped at open-pull-request: the hosting refused: the branch is protected (repository api)\ntakes: retry, end\n"
        ),
        "{}",
        run.stdout
    );
    assert!(run.stdout.contains("rounds used: 0 of 3"), "{}", run.stdout);
    assert_eq!(
        factory.ok(&["pending"]),
        "bookshop w1: stopped at open-pull-request: the hosting refused: the branch is protected (repository api)
    factory work retry w1
    factory work end w1
"
    );
    let back = factory.run(&["work", "back", "w1", "--to", "Build", "--remark", "Go."]);
    assert!(back.stderr.contains("no-back"), "{}", back.stderr);

    factory
        .note("The owner removes the cause and retries; the pull request is then closed by hand.");
    stand_in
        .then("open-pull-request", passed(Vec::new()))
        .then_end(
            "wait-for-checks",
            StepEnd::Stopped {
                reason: StopReason::PullRequestClosed {
                    repository: "api".into(),
                },
                pull_requests: Vec::new(),
                pushed: Vec::new(),
            },
        );
    let run = factory.run(&["work", "retry", "w1", "--wait"]);
    assert!(
        run.stdout.contains(
            "status: stopped at wait-for-checks: the pull request of api was closed without a merge\ntakes: retry, back, end\n"
        ),
        "{}",
        run.stdout
    );
    assert!(!stand_in.last_seen("open-pull-request").repositories[0].reopen);

    factory.note("The owner retries: the factory opens the pull request again, and its checks give no result.");
    stand_in.then_end(
        "wait-for-checks",
        StepEnd::Stopped {
            reason: StopReason::ChecksWithoutResult {
                cause: "the checks of api did not end within the limit of 3600 s".into(),
            },
            pull_requests: Vec::new(),
            pushed: Vec::new(),
        },
    );
    let run = factory.run(&["work", "retry", "w1", "--wait"]);
    assert!(
        run.stdout.contains(
            "status: stopped at wait-for-checks: the checks gave no result: the checks of api did not end within the limit of 3600 s\ntakes: retry, back, pass, end\n"
        ),
        "{}",
        run.stdout
    );
    let retried = stand_in.last_seen("wait-for-checks");
    assert!(
        retried.repositories[0].reopen,
        "the retry of a closed pull request opens it again"
    );
    assert_eq!(retried.visit, 2);
    assert!(
        run.stdout.contains(
            "  stopped at wait-for-checks: the pull request of api was closed without a merge\n  owner: retry at wait-for-checks\n"
        ),
        "{}",
        run.stdout
    );

    factory.note("The owner goes on with no result of the checks.");
    let run = factory.run(&["work", "pass", "w1", "--wait"]);
    assert_eq!(run.status, 0, "{}{}", run.stdout, run.stderr);
    assert!(run.stdout.contains("status: ended\n"), "{}", run.stdout);
    assert!(run.stdout.contains("rounds used: 0 of 3"), "{}", run.stdout);
    assert!(stand_in.script_is_spent());
}

#[test]
fn foreign_commits_on_the_branch_stop_the_work_and_its_end_names_what_stayed() {
    let factory = Factory::start("foreign-commits");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let stops = || {
        stand_in.then_end(
            "open-pull-request",
            StepEnd::Stopped {
                reason: StopReason::ForeignCommits {
                    repository: "api".into(),
                    branch: "factory/main/w1".into(),
                },
                pull_requests: Vec::new(),
                pushed: Vec::new(),
            },
        );
    };
    stand_in.then("Build", passed(Vec::new()));
    stops();
    let run = file_hosted(&factory);
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    let stopped = "stopped at open-pull-request: the branch factory/main/w1 in api holds commits that are not of this work\n";
    let status = format!("status: {stopped}takes: retry, end\n");
    assert!(run.stdout.contains(&status), "{}", run.stdout);
    assert!(run.stdout.contains("rounds used: 0 of 3"), "{}", run.stdout);
    assert_eq!(
        factory.ok(&["pending"]),
        format!("bookshop w1: {stopped}    factory work retry w1\n    factory work end w1\n")
    );
    let shown = factory.ok(&["--json", "work", "show", "w1"]);
    let shown: Value = serde_json::from_str(&shown).unwrap();
    let status = &shown["ok"]["status"];
    assert_eq!(status["stop"], "foreign-commits");
    assert_eq!(status["commands"], json!(["retry", "end"]));

    factory.note("The work goes neither back nor on, and a retry pushes once more.");
    let back = ["work", "back", "w1", "--to", "Build", "--remark", "Go."];
    for (command, code) in [(&back[..], "no-back"), (&["work", "pass", "w1"], "no-pass")] {
        let refused = factory.run(command);
        assert_eq!(refused.status, 1, "{}{}", refused.stdout, refused.stderr);
        assert!(refused.stderr.contains(code), "{}", refused.stderr);
        assert!(
            refused.stderr.contains("takes retry, end"),
            "{}",
            refused.stderr
        );
    }
    stops();
    let retried = factory.exits(11, &["work", "retry", "w1", "--wait"]);
    assert!(retried.contains(stopped), "{retried}");
    assert_eq!(stand_in.last_seen("open-pull-request").visit, 2);

    factory.note("The owner ends the work. What somebody else has on the hosting stays, and the view names it.");
    let left = [
        "the pull request https://github.com/owner/api/pull/3 of api stayed open: it holds commits that are not of this work",
        "the branch factory/main/w1 of api stayed: it holds commits that are not of this work",
    ];
    for sentence in left {
        stand_in.leave(sentence);
    }
    let ended = factory.exits(0, &["work", "end", "--wait", "w1"]);
    let lines = left.map(|sentence| format!("cleanup left: {sentence}\n"));
    let status = format!("status: ended by the owner\n{}", lines.concat());
    assert!(ended.contains(&status), "{ended}");
    assert!(stand_in.script_is_spent());
}

#[test]
fn a_work_shows_its_branch_and_its_pull_request_with_the_checks_of_the_recorded_commit() {
    let factory = Factory::start("pull-request-views");
    set_up(&factory);
    let flow = "flow approved
rounds 1
session Build class=standard
consent Look back=Build
operation open-pull-request back=Build
operation wait-for-checks back=Build
consent Approve back=Build
";
    factory.write("approved.flow", flow);
    factory.ok(&["flow", "add", "approved.flow"]);
    // the outcome of an operation that read these pull requests, each with whether its checks are green
    let reading = |pulls: &[(&str, u64, Option<bool>)], outcome| StepOutcome {
        pull_requests: pulls
            .iter()
            .map(|&(repository, number, green)| RecordedPullRequest {
                repository: repository.into(),
                number,
                url: format!("https://github.com/owner/{repository}/pull/{number}"),
                merged: false,
                green,
            })
            .collect(),
        ..outcome
    };
    let opened = || reading(&[("api", 7, None), ("web", 9, None)], passed(Vec::new()));
    // each Build commits in api, and in web only the first does
    let built = |commit: &str, files| StepOutcome {
        commits: [("api", commit), ("web", "3")]
            .map(|(repository, commit)| RecordedCommit {
                repository: repository.into(),
                commit: commit.repeat(40),
            })
            .into(),
        ..passed(files)
    };
    let published = |indent: &str, [api, web]: [&str; 2]| {
        format!(
            "{indent}branch: factory/main/w1
{indent}pull request: api https://github.com/owner/api/pull/7, checks {api}
{indent}pull request: web https://github.com/owner/web/pull/9, checks {web}
"
        )
    };
    let shows = |shown: &str, checks, commit: &str| {
        let lines = format!(
            " pull requests merged without a fix\n{}recorded commit: api {}\nrecorded commit: web {}\n",
            published("", checks),
            commit.repeat(40),
            "3".repeat(40)
        );
        assert!(shown.contains(&lines), "{lines} in {shown}");
    };
    // the end of what a consent step shows
    let files = |checks, files: &str| {
        format!(
            "\n    wait-for-checks visit 1: factory/checks/api.md\n{}  files changed since the previous consent:\n{files}",
            published("  ", checks)
        )
    };
    let stand_in = &factory.stand_in;

    factory.note("Before the work has a pull request its consent step shows the branch alone.");
    stand_in.then("Build", built("1", vec![file("notes.md", "To do.\n")]));
    let filing = [
        "work",
        "file",
        "bookshop",
        "--flow",
        "approved",
        "--harness",
        "claude-code",
        "--repository",
        "api",
        "--repository",
        "web",
        "--wait",
        "Add price alerts.",
    ];
    let shown = factory.exits(10, &filing);
    let block = "\n  branch: factory/main/w1\n  files changed since the previous consent:\n    steps/notes.md\n";
    assert!(shown.ends_with(block), "{block} at the end of {shown}");

    factory.note("The checks of api are red and those of web green. The next Build asks before it commits again, and it deletes its notes and leaves a draft.");
    let red = vec![file("checks/api.md", "lint failed\n")];
    let asked = StepOutcome {
        files: vec![file("draft.md", "To do again.\n")],
        removed: vec!["notes.md".into()],
        ..question("Drop the lint?", "no")
    };
    stand_in
        .then("open-pull-request", opened())
        .then(
            "wait-for-checks",
            reading(
                &[("api", 7, Some(false)), ("web", 9, Some(true))],
                not_passed("checks/api.md", red),
            ),
        )
        .then("Build", asked);
    let pass = ["consent", "--wait", "w1", "pass"];
    shows(&factory.exits(10, &pass), ["red", "green"], "1");

    factory.note("Build commits again in api alone, writes its notes again and deletes the draft. No checks of the new commit are known, and those of web stay green.");
    let notes = vec![file("notes.md", "Done.\n")];
    let mut fixed = used(built("2", notes), None, None);
    fixed.removed = vec!["draft.md".into()];
    fixed.usage.as_mut().unwrap().harness_version = Some("2.1.999".into());
    stand_in.then("Build", fixed);
    let shown = factory.exits(10, &["answer", "w1", "No.", "--wait"]);
    shows(&shown, ["unknown", "green"], "2");
    let warning = format!(
        "\nrecorded commit: web {}\nwarning: claude-code 2.1.999 is installed and the adapter was run against {}\nhistory:\n",
        "3".repeat(40),
        sessions::CLAUDE_CODE_VERSIONS.join(", ")
    );
    assert!(shown.contains(&warning), "{warning} in {shown}");
    let block = files(
        ["unknown", "green"],
        "    factory/answers/1.md\n    factory/checks/api.md\n    steps/notes.md\n    steps/draft.md deleted\n",
    );
    assert!(shown.ends_with(&block), "{block} at the end of {shown}");
    let shown = factory.ok(&["--json", "work", "show", "w1"]);
    let shown: Value = serde_json::from_str(&shown).unwrap();
    let work = &shown["ok"];
    assert_eq!(work["branch"], "factory/main/w1");
    assert_eq!(
        work["pull_requests"],
        json!([
            {"repository": "api", "url": "https://github.com/owner/api/pull/7", "checks": "unknown"},
            {"repository": "web", "url": "https://github.com/owner/web/pull/9", "checks": "green"},
        ])
    );
    let consent = &work["consent"];
    assert_eq!(
        consent["changed_files"],
        json!([
            "factory/answers/1.md",
            "factory/checks/api.md",
            "steps/notes.md"
        ])
    );
    assert_eq!(consent["deleted_files"], json!(["steps/draft.md"]));

    factory.note("The checks of the new commit are green, and the report of the red ones is gone. The owner merged the pull request of web by hand meanwhile, so the wait hands back that of api alone.");
    stand_in.then("open-pull-request", opened()).then(
        "wait-for-checks",
        reading(&[("api", 7, Some(true))], passed(Vec::new())),
    );
    let shown = factory.exits(10, &pass);
    shows(&shown, ["green", "unknown"], "2");
    let block = files(["green", "unknown"], "    factory/checks/api.md deleted\n");
    assert!(shown.ends_with(&block), "{block} at the end of {shown}");

    // the operations ask the hosting for each pull request by its number
    let waited = stand_in.last_seen("wait-for-checks");
    let numbers: Vec<_> = waited.repositories.iter().map(|r| r.pull_request).collect();
    assert_eq!(numbers, [Some(7), Some(9)]);
    assert!(stand_in.script_is_spent());
}

#[test]
fn a_closed_repository_is_shown_read_only_and_the_work_goes_on_in_the_other_alone() {
    let factory = Factory::start("closed-repository-views");
    set_up(&factory);
    let flow = "flow closing
rounds 1
session Build class=standard
operation open-pull-request back=Build
operation wait-for-checks back=Build
consent Approve back=Build
";
    factory.write("closing.flow", flow);
    factory.ok(&["flow", "add", "closing.flow"]);
    let reading = |web_merged: bool, green: Option<bool>, outcome| StepOutcome {
        pull_requests: [("api", 7, false, green), ("web", 9, web_merged, None)]
            .map(|(repository, number, merged, green)| RecordedPullRequest {
                repository: repository.into(),
                number,
                url: format!("https://github.com/owner/{repository}/pull/{number}"),
                merged,
                green,
            })
            .into(),
        ..outcome
    };
    let built = |commits: &[(&str, &str)]| StepOutcome {
        commits: commits
            .iter()
            .map(|(repository, commit)| RecordedCommit {
                repository: repository.to_string(),
                commit: commit.repeat(40),
            })
            .collect(),
        ..passed(Vec::new())
    };
    let red = || {
        not_passed(
            "checks/api.md",
            vec![file("checks/api.md", "lint failed\n")],
        )
    };
    let stand_in = &factory.stand_in;

    factory.note("The owner merges the pull request of web while the checks of api are red. The next Build commits in api alone.");
    stand_in
        .then("Build", built(&[("api", "1"), ("web", "3")]))
        .then(
            "open-pull-request",
            reading(false, None, passed(Vec::new())),
        )
        .then("wait-for-checks", reading(true, Some(false), red()))
        .then("Build", built(&[("api", "2")]))
        .then("open-pull-request", reading(true, None, passed(Vec::new())))
        .then(
            "wait-for-checks",
            reading(true, Some(true), passed(Vec::new())),
        );
    let mut filing = vec!["work", "file", "bookshop", "--flow", "closing"];
    filing.extend(["--harness", "stand-in", "--wait", REQUEST]);
    let shown = factory.exits(10, &filing);
    let repositories = "\nrepositories: api (write), web (read-only)\n";
    assert!(shown.contains(repositories), "{shown}");
    let commits = format!(
        "\nrecorded commit: api {}\nrecorded commit: web {}\n",
        "2".repeat(40),
        "3".repeat(40)
    );
    assert!(shown.contains(&commits), "{shown}");
    let shown = factory.ok(&["--json", "work", "show", "w1"]);
    let shown: Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(
        shown["ok"]["repositories"],
        json!([{"name": "api", "writable": true}, {"name": "web", "writable": false}])
    );
    let told = stand_in.last_seen("Build").repositories;
    let closed: Vec<_> = told.iter().map(|told| told.closed.is_some()).collect();
    assert_eq!(closed, [false, true]);
    assert!(stand_in.script_is_spent());

    factory.note("The work can be given web no more.");
    let refused = |arguments: &[&str], told: &str| {
        let run = factory.run(&[&["work", "repository", "w1", "web"], arguments].concat());
        assert_eq!(run.status, 1, "{}{}", run.stdout, run.stderr);
        assert!(run.stderr.contains(told), "{told} in {}", run.stderr);
    };
    let closed = "(already-writable): the pull request https://github.com/owner/web/pull/9 of work `w1` was merged, so the repository `web` is closed for it, and a further change there goes into a new work";
    refused(&[], closed);
    let holds = "(already-held): work `w1` holds the repository `web` already";
    refused(&["--read-only"], holds);
}

#[test]
fn a_work_moves_the_recorded_commit_of_each_repository_through_a_question_a_consent_and_a_way_back()
{
    let factory = Factory::start("two-repositories");
    set_up(&factory);
    let flow = "flow reviewed
rounds 1
session Build class=standard
session Review class=strong back=Build
consent Approve back=Build
";
    factory.write("reviewed.flow", flow);
    factory.ok(&["flow", "add", "reviewed.flow"]);
    let committed = |[api, web]: [&str; 2], outcome| StepOutcome {
        commits: [("api", api), ("web", web)]
            .map(|(repository, commit)| RecordedCommit {
                repository: repository.into(),
                commit: commit.repeat(40),
            })
            .into(),
        ..outcome
    };
    let stand_in = &factory.stand_in;
    // what the last session of the step was sent, by the first digit of each commit
    let sent = |step: &str| {
        let seen = stand_in.last_seen(step);
        let digit = |commit: Option<String>| commit.map(|commit| commit[..1].to_string());
        let sent = seen.repositories.into_iter();
        sent.map(|repository| {
            (
                repository.name,
                repository.writable,
                digit(repository.commit),
            )
        })
        .collect::<Vec<_>>()
    };
    let each = |api: Option<&str>, web: Option<&str>| {
        [("api", api), ("web", web)]
            .map(|(name, commit)| (name.to_string(), true, commit.map(String::from)))
    };
    let shows = |shown: &str, [api, web]: [&str; 2]| {
        let (api, web) = (api.repeat(40), web.repeat(40));
        let lines = format!("\nrecorded commit: api {api}\nrecorded commit: web {web}\n");
        assert!(shown.contains(&lines), "{lines} in {shown}");
    };

    factory.note("The owner names no repository, so the work writes to both. Build asks once it has committed in each.");
    stand_in.then("Build", committed(["1", "2"], question("a or b?", "a")));
    let mut filing = vec!["work", "file", "bookshop", "--flow", "reviewed"];
    filing.extend(["--harness", "stand-in", "--wait", REQUEST]);
    shows(&factory.exits(10, &filing), ["1", "2"]);
    assert_eq!(sent("Build"), each(None, None));

    factory.note("Review changes both and sends the work back, and Build commits in web alone.");
    let review = || vec![file("review.md", "No price is shown.\n")];
    stand_in
        .then("Build", committed(["3", "2"], passed(Vec::new())))
        .then(
            "Review",
            committed(["8", "9"], not_passed("steps/review.md", review())),
        )
        .then("Build", committed(["3", "4"], passed(Vec::new())))
        .then("Review", committed(["8", "9"], passed(Vec::new())));
    let shown = factory.exits(10, &["answer", "--wait", "w1", "a"]);
    shows(&shown, ["3", "4"]);
    assert_eq!(sent("Build"), each(Some("3"), Some("2")), "of the round");
    assert_eq!(sent("Review"), each(Some("3"), Some("4")));

    factory.note("The consent is not passed, and Build commits in api alone.");
    stand_in
        .then("Build", committed(["5", "4"], passed(Vec::new())))
        .then("Review", committed(["8", "9"], passed(Vec::new())));
    let back = ["consent", "--remark", "In euros.", "--wait", "w1", "fail"];
    let shown = factory.exits(10, &back);
    shows(&shown, ["5", "4"]);
    assert_eq!(
        sent("Build"),
        each(Some("3"), Some("4")),
        "after the consent"
    );
    let run = factory.run(&["consent", "--wait", "w1", "pass"]);
    assert_eq!(run.status, 0, "{}{}", run.stdout, run.stderr);
    shows(&run.stdout, ["5", "4"]);
    assert!(stand_in.script_is_spent());
}

#[test]
fn a_work_is_given_a_repository_wherever_it_waits_for_the_owner_and_nowhere_else() {
    let factory = Factory::start("repository-given");
    set_up(&factory);
    let adding = ["project", "repository", "bookshop", "--base", "trunk"];
    factory.ok(&[&adding[..], &["docs=github:owner/docs"]].concat());
    factory.ok(&["project", "order", "bookshop", "web", "docs", "api"]);
    let flow = "flow given
rounds 1
session Build class=standard
consent Approve back=Build
operation open-pull-request back=Build
";
    factory.write("given.flow", flow);
    factory.ok(&["flow", "add", "given.flow"]);
    let stand_in = &factory.stand_in;
    let refused = |arguments: &[&str], told: &str| {
        let run = factory.run(&[&["work", "repository"], arguments].concat());
        assert_eq!(run.status, 1, "{}{}", run.stdout, run.stderr);
        let line = format!("factory: refused {told}\n");
        assert!(run.stderr.starts_with(&line), "{line} in {}", run.stderr);
    };
    // gives the repository, and tells what the work shows then: its repositories and the last entry of its history
    let given = |arguments: &[&str]| {
        let said = factory.ok(&[&["work", "repository"], arguments].concat());
        let name = arguments.iter().find(|word| {
            let word: &str = word;
            ["api", "web", "docs"].contains(&word)
        });
        assert_eq!(said, format!("gave w1 the repository {}\n", name.unwrap()));
        let shown = factory.ok(&["work", "show", "w1"]);
        let line = |start: &str| {
            let mut lines = shown.lines().rev();
            let line = lines.find(|line| line.starts_with(start));
            line.unwrap_or_else(|| panic!("{start} in {shown}"))
                .to_string()
        };
        [line("repositories: "), line("  owner: gave ")]
    };
    // the repositories that the last turn of the step was sent, each with its base branch
    let sent = |step| {
        let repositories = stand_in.last_seen(step).repositories.into_iter();
        repositories
            .map(|sent| (sent.name, sent.writable, sent.base))
            .collect::<Vec<_>>()
    };
    let expected = |repositories: &[(&str, bool, &str)]| {
        let repositories = repositories.iter();
        repositories
            .map(|&(name, writable, base)| (name.to_string(), writable, base.to_string()))
            .collect::<Vec<_>>()
    };

    factory.note("A work that walks takes no repository. Then its Build asks.");
    stand_in.then("Build", question("a or b?", "a"));
    stand_in.hold();
    let mut filing = vec!["work", "file", "bookshop", "--flow", "given"];
    filing.extend(["--harness", "stand-in", "--repository", "api", REQUEST]);
    factory.ok(&filing);
    stand_in.wait_running("Build");
    let walks = "(not-waiting): work `w1` does not wait for the owner; it is now at Build 1";
    refused(&["w1", "web"], walks);
    refused(&["w9", "web"], "(unknown-work): no work `w9`");
    stand_in.release();
    show_until(&factory, "waiting for the owner's answer at Build");
    refused(
        &["w1", "shop"],
        "(unknown-repository): project `bookshop` has no repository `shop`",
    );
    refused(
        &["w1", "api"],
        "(already-writable): work `w1` writes to the repository `api` already",
    );
    let holds = "(already-held): work `w1` holds the repository `api` already";
    refused(&["w1", "api", "--read-only"], holds);
    assert_eq!(
        given(&["w1", "docs", "--read-only"]),
        [
            "repositories: docs (read-only), api (write)",
            "  owner: gave the repository docs (read-only) at Build"
        ]
    );
    let shown: Value =
        serde_json::from_str(&factory.ok(&["--json", "work", "show", "w1"])).unwrap();
    let entry = json!({"entry": "command", "command": "repository", "step": "Build",
        "description": "docs (read-only)"});
    assert_eq!(shown["ok"]["history"][1], entry, "{shown}");
    let holds = "(already-held): work `w1` holds the repository `docs` already";
    refused(&["w1", "--read-only", "docs"], holds);

    factory.note(
        "The answer reaches the next session of the same visit, which proposes another flow.",
    );
    let report = || vec![file("report.md", "It is a specification.\n")];
    stand_in.then("Build", proposal("report.md", report()));
    factory.exits(10, &["answer", "--wait", "w1", "a"]);
    let seen = stand_in.last_seen("Build");
    assert_eq!(seen.visit, 1);
    assert_eq!(seen.answered, ["Question: a or b?\n\nAnswer: a\n"]);
    assert_eq!(
        sent("Build"),
        expected(&[("docs", false, "trunk"), ("api", true, "main")])
    );
    assert_eq!(
        given(&["w1", "docs"]),
        [
            "repositories: docs (write), api (write)",
            "  owner: gave the repository docs (write) at Build"
        ]
    );

    factory.note("The owner declines the proposal, and Build does not pass.");
    stand_in.then("Build", not_passed("steps/report.md", report()));
    factory.exits(11, &["answer", "--wait", "w1", "Go on."]);
    assert_eq!(stand_in.last_seen("Build").answered.len(), 2);
    assert_eq!(
        given(&["w1", "web", "--read-only"]),
        [
            "repositories: web (read-only), docs (write), api (write)",
            "  owner: gave the repository web (read-only) at Build"
        ]
    );

    factory.note("The owner retries the step, which commits in both repositories.");
    let commit = |repository: &str, digit: &str| RecordedCommit {
        repository: repository.into(),
        commit: digit.repeat(40),
    };
    let built = StepOutcome {
        commits: vec![commit("docs", "2"), commit("api", "1")],
        ..passed(Vec::new())
    };
    stand_in.then("Build", built);
    factory.exits(10, &["work", "retry", "--wait", "w1"]);
    assert_eq!(
        sent("Build"),
        expected(&[
            ("web", false, "main"),
            ("docs", true, "trunk"),
            ("api", true, "main")
        ])
    );
    assert_eq!(
        given(&["w1", "web"]),
        [
            "repositories: web (write), docs (write), api (write)",
            "  owner: gave the repository web (write) at Approve"
        ]
    );

    factory.note("The pull requests and the commits stand in the order of the repositories of the work, and a work that has ended takes none.");
    let pull = |repository: &str, number| RecordedPullRequest {
        repository: repository.into(),
        number,
        url: format!("https://github.com/owner/{repository}/pull/{number}"),
        merged: false,
        green: None,
    };
    let opened = StepOutcome {
        pull_requests: vec![pull("api", 7), pull("docs", 9)],
        ..passed(Vec::new())
    };
    stand_in.then("open-pull-request", opened);
    let ended = factory.ok(&["consent", "--wait", "w1", "pass"]);
    assert_eq!(
        sent("open-pull-request"),
        expected(&[
            ("web", true, "main"),
            ("docs", true, "trunk"),
            ("api", true, "main")
        ])
    );
    let lines = format!(
        "\npull request: docs https://github.com/owner/docs/pull/9, checks unknown
pull request: api https://github.com/owner/api/pull/7, checks unknown
recorded commit: docs {}
recorded commit: api {}\n",
        "2".repeat(40),
        "1".repeat(40)
    );
    assert!(ended.contains(&lines), "{lines} in {ended}");
    let gone = "(not-waiting): work `w1` does not wait for the owner; it is now ended";
    refused(&["w1", "web"], gone);
    assert!(stand_in.script_is_spent());
}

#[test]
fn a_named_instance_stands_in_the_branch_of_its_works() {
    let started = Factory::start_instance("instance-branch", Some("trial"), &[], &[]);
    let Some(factory) = started else {
        return;
    };
    set_up(&factory);
    origin(&factory, "api", "alert.rs");
    let script = r#"git -C "$(repository api)" branch --show-current > "$scenes/branch"
printf '{"verdict":"question","questions":[{"question":"Which alert?"}]}' > "$result""#;
    factory.write("scenes/1.sh", script);
    let shown = file_hosted(&factory).stdout;
    assert!(shown.contains("\nbranch: factory/trial/w1\n"), "{shown}");
    // the order names the branch to the session, as it does to the push
    assert_eq!(read(&factory.path("scenes/branch")), "factory/trial/w1\n");
    // the store of the default instance is another
    assert!(factory.path("data/factory-trial/workspace").is_dir());
}

const MERGING_FLOW: &str = "flow merging
rounds 1
session Build class=standard
operation open-pull-request back=Build
operation wait-for-merge
";

#[test]
fn wait_for_merge_lets_the_walker_go_between_its_polls_until_the_pull_request_is_merged() {
    let factory = Factory::start("wait-for-merge");
    set_up(&factory);
    factory.write("merging.flow", MERGING_FLOW);
    factory.ok(&["flow", "add", "merging.flow"]);
    let stand_in = &factory.stand_in;
    let built = || StepOutcome {
        commits: vec![RecordedCommit {
            repository: "api".into(),
            commit: "1111111111111111111111111111111111111111".into(),
        }],
        ..passed(Vec::new())
    };
    let opened = StepOutcome {
        pull_requests: vec![RecordedPullRequest {
            repository: "api".into(),
            number: 7,
            url: "https://github.com/owner/api/pull/7".into(),
            merged: false,
            green: None,
        }],
        ..passed(Vec::new())
    };
    let not_yet = |after| StepEnd::NotYet { after };
    let file_merging = |wait: bool| {
        let mut arguments = vec![
            "work",
            "file",
            "bookshop",
            "--flow",
            "merging",
            "--harness",
            "stand-in",
            "--repository",
            "api",
        ];
        arguments.extend(wait.then_some("--wait"));
        arguments.push("Add price alerts.");
        factory.run(&arguments)
    };

    factory.note("The owner merges the pull request by hand after two polls of Wait for merge.");
    stand_in
        .then("Build", built())
        .then("open-pull-request", opened.clone())
        .then_end("wait-for-merge", not_yet(Duration::from_millis(50)))
        .then_end("wait-for-merge", not_yet(Duration::from_millis(50)))
        .then("wait-for-merge", passed(Vec::new()));
    let run = file_merging(true);
    assert_eq!(run.status, 0, "{}{}", run.stdout, run.stderr);
    assert!(run.stdout.contains("status: ended\n"), "{}", run.stdout);
    assert!(
        run.stdout
            .contains("0 red checks, 1 pull requests merged without a fix\n"),
        "{}",
        run.stdout
    );
    let polls: Vec<_> = stand_in
        .seen()
        .iter()
        .filter(|request| request.step == "wait-for-merge")
        .map(|request| (request.visit, request.waited))
        .collect();
    let [(1, first), (1, _), (1, last)] = polls[..] else {
        panic!("every poll is the same visit: {polls:?}");
    };
    assert!(
        last >= first + Duration::from_millis(100),
        "the wait counts on from one poll to the next: {polls:?}"
    );

    factory.note("A second work waits for a merge an hour away; the owner ends it meanwhile.");
    stand_in
        .then("Build", built())
        .then("open-pull-request", opened)
        .then_end("wait-for-merge", not_yet(Duration::from_secs(3600)));
    file_merging(false);
    for _ in 0..500 {
        if stand_in.script_is_spent() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(stand_in.script_is_spent());
    let show = factory.ok(&["work", "show", "w2"]);
    assert!(show.contains("status: running wait-for-merge\n"), "{show}");
    assert_eq!(
        factory.ok(&["pending"]),
        "bookshop w2: waiting at wait-for-merge for the merge of https://github.com/owner/api/pull/7\n"
    );
    let ended = factory.run(&["work", "end", "w2", "--wait"]);
    assert_eq!(ended.status, 0, "{}{}", ended.stdout, ended.stderr);
    assert_eq!(factory.ok(&["pending"]), "nothing waits for the owner\n");
    assert!(
        stand_in.cleaned("w2"),
        "the walker was let go for the cleanup"
    );

    factory.note("A third work is filed with no waiting command, and the walker comes back to its poll by itself.");
    stand_in
        .then("Build", built())
        .then("open-pull-request", passed(Vec::new()))
        .then_end("wait-for-merge", not_yet(Duration::from_millis(50)))
        .then("wait-for-merge", passed(Vec::new()));
    file_merging(false);
    // no command reaches the engine between the filing and the cleanup of the walked work
    assert!(
        stand_in.cleaned("w3"),
        "the walker never came back to wait-for-merge by itself"
    );
    let show = factory.ok(&["work", "show", "w3"]);
    assert!(show.contains("status: ended\n"), "{show}");
}

#[test]
fn merge_sends_a_conflict_back_with_no_round_and_a_retry_finishes_an_incomplete_merge() {
    let factory = Factory::start("merge");
    set_up(&factory);
    let flow = HOSTED_FLOW.replace("flow hosted", "flow on-green") + "operation merge back=Build\n";
    factory.write("on-green.flow", &flow);
    factory.ok(&["flow", "add", "on-green.flow"]);
    let stand_in = &factory.stand_in;
    let green = || {
        stand_in
            .then("Build", passed(Vec::new()))
            .then("open-pull-request", passed(Vec::new()))
            .then("wait-for-checks", passed(Vec::new()));
    };
    green();
    stand_in.then("merge", conflict_with("base-1"));
    green();
    stand_in.then_end(
        "merge",
        StepEnd::Stopped {
            reason: StopReason::MergeIncomplete {
                repository: "api".into(),
                cause: "the branch is protected (repository web)".into(),
            },
            pull_requests: Vec::new(),
            pushed: Vec::new(),
        },
    );
    let run = factory.run(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "on-green",
        "--harness",
        "stand-in",
        "--repository",
        "api",
        "--wait",
        "Add price alerts.",
    ]);
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout.contains(
            "status: stopped at merge: the merge stopped after api: the branch is protected (repository web)\ntakes: retry, end\n"
        ),
        "{}",
        run.stdout
    );
    assert!(run.stdout.contains("rounds used: 0 of 3"), "{}", run.stdout);
    assert!(run.stdout.contains("0 red checks"), "{}", run.stdout);
    assert!(
        holds(
            &stand_in.last_seen("Build").folder,
            "factory/conflicts/api.md"
        )
        .is_some()
    );

    factory.note("The owner removes the cause and retries: the merge finishes and the work ends.");
    stand_in.then("merge", passed(Vec::new()));
    let run = factory.run(&["work", "retry", "w1", "--wait"]);
    assert_eq!(run.status, 0, "{}{}", run.stdout, run.stderr);
    assert!(run.stdout.contains("status: ended\n"), "{}", run.stdout);
    let files = factory.ok(&["work", "files", "w1"]);
    assert!(
        !files.contains("factory/conflicts/"),
        "a merge that passes leaves no conflict report: {files}"
    );
    assert!(stand_in.script_is_spent());
}

fn conflict_with(commit: &str) -> StepOutcome {
    StepOutcome {
        conflicts: vec![Conflict {
            repository: "api".into(),
            base: "main".into(),
            commit: commit.into(),
        }],
        ..not_passed(
            "conflicts/api.md",
            vec![file(
                "conflicts/api.md",
                "# api: the pull request conflicts\n",
            )],
        )
    }
}

#[test]
fn a_conflict_uses_no_round_and_stops_the_work_when_it_returns_against_the_same_base() {
    let factory = Factory::start("conflict");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in
        .then("Build", passed(Vec::new()))
        .then(
            "open-pull-request",
            not_passed(
                "open-pull-request.md",
                vec![file("open-pull-request.md", "No description file.\n")],
            ),
        )
        .then("Build", passed(Vec::new()))
        .then("open-pull-request", passed(Vec::new()))
        .then(
            "wait-for-checks",
            not_passed(
                "checks/api.md",
                vec![file("checks/api.md", "lint failed\n")],
            ),
        )
        .then("Build", passed(Vec::new()))
        .then("open-pull-request", passed(Vec::new()))
        .then("wait-for-checks", conflict_with("base-1"))
        .then("Build", passed(Vec::new()))
        .then("open-pull-request", passed(Vec::new()))
        .then("wait-for-checks", conflict_with("base-1"));
    let run = file_hosted(&factory);
    assert_eq!(run.status, 11, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout.contains(
            "status: stopped at wait-for-checks: the conflict with main in api returned\ntakes: retry, back, end\n"
        ),
        "{}",
        run.stdout
    );
    assert!(
        run.stdout.contains("rounds used: 2 of 3"),
        "an Open pull request that does not pass and red checks use a round each, a conflict none: {}",
        run.stdout
    );

    let build = stand_in.last_seen("Build");
    assert_eq!(
        build.reason.as_deref(),
        Some(
            "The step wait-for-checks did not pass and sent the work back; its report is factory/conflicts/api.md in the work folder."
        )
    );
    assert!(holds(&build.folder, "factory/conflicts/api.md").is_some());
    assert_eq!(
        holds(&build.folder, "factory/checks/api.md"),
        None,
        "the log of red checks of an earlier visit left the folder"
    );
    assert_eq!(holds(&build.folder, "factory/open-pull-request.md"), None);
    let files = factory.ok(&["work", "files", "w1"]);
    assert!(files.contains("factory/conflicts/api.md"), "{files}");
    assert!(!files.contains("factory/checks/api.md"), "{files}");
    assert!(!files.contains("factory/open-pull-request.md"), "{files}");
    let earlier = factory.ok(&[
        "work",
        "read",
        "--step",
        "wait-for-checks",
        "--visit",
        "1",
        "w1",
        "factory/checks/api.md",
    ]);
    assert_eq!(
        earlier, "lint failed\n",
        "the store keeps the earlier version"
    );
    assert!(stand_in.script_is_spent());
}
