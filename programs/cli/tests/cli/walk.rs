use crate::support::{Factory, file, holds, not_passed, passed, question, read};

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
        "api",
        "--repository",
        "web",
    ]);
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
    let filed = factory.ok(&[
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
    ]);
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
    let answered = factory.ok(&["answer", "--keep", "project", "--wait", "w1", "Once a day."]);
    assert!(
        answered.contains("waiting for the owner's consent at Approve"),
        "{answered}"
    );
    assert!(
        answered.contains("no checking step stands before this consent"),
        "{answered}"
    );
    assert!(answered.contains("steps/mock.html"), "{answered}");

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
    let refused = factory.ok(&[
        "consent",
        "--remark",
        "Make the button green.",
        "--wait",
        "w1",
        "fail",
    ]);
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
            passed(vec![file("pull-request.md", "Add price alerts\n")]),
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
    assert!(stand_in.script_is_spent());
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
    assert_eq!(run.status, 1, "{}{}", run.stdout, run.stderr);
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
    assert_eq!(run.status, 1, "{}{}", run.stdout, run.stderr);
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
    assert_eq!(run.status, 1, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout.starts_with("sent w1 back to Plan\n"),
        "{}",
        run.stdout
    );
    assert!(run.stdout.contains("rounds used: 4 of 4"), "{}", run.stdout);
    assert!(
        run.stdout.contains("  owner: back at wait-for-checks\n  owner's remark factory/remarks/1.md\n  Plan visit 2: passed\n"),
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
    assert!(stand_in.cleaned("w1"));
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
        "rounds-without-limit",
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
    let run = factory.ok(&["work", "retry", "w1", "--wait"]);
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
    assert_eq!(factory.ok(&["work", "end", "w1"]), "ended w1\n");
    let show = factory.ok(&["work", "show", "w1"]);
    assert!(show.contains("status: ended by the owner\n"), "{show}");
    assert!(show.contains("  owner: end at Plan\n"), "{show}");
    assert_eq!(factory.ok(&["pending"]), "nothing waits for the owner\n");
    refused(&["answer", "w1", "The price page."], "no-question");
    assert!(stand_in.cleaned("w1"));
    assert!(stand_in.script_is_spent());
}
