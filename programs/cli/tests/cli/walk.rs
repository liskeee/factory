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

    factory.note("The owner lists, reads and exports the work folder.");
    let files = factory.ok(&["work", "files", "w1"]);
    assert!(files.contains("steps/mock.html"), "{files}");
    assert!(files.contains("Mock round 1"), "{files}");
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
        ended.contains("Review round 1: not passed, report steps/review.md"),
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
    assert_eq!(second_build.round, 2);
    assert_eq!(
        holds(&second_build.folder, "steps/review.md").as_deref(),
        Some("The alert email has no unsubscribe link.\n")
    );

    let files = factory.ok(&["work", "files", "w2"]);
    assert!(files.contains("Review round 2"), "{files}");
    assert!(files.contains("factory/checks.log"), "{files}");
    let first_review = factory.ok(&[
        "work",
        "read",
        "--step",
        "Review",
        "--round",
        "1",
        "w2",
        "steps/review.md",
    ]);
    assert_eq!(first_review, "The alert email has no unsubscribe link.\n");
    assert!(stand_in.script_is_spent());
}

#[test]
fn red_checks_stop_the_work_at_the_round_limit() {
    let factory = Factory::start("rounds");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in.then("Plan", passed(Vec::new()));
    for _ in 0..3 {
        stand_in
            .then("Build", passed(Vec::new()))
            .then("Review", passed(Vec::new()))
            .then("open-pull-request", passed(Vec::new()))
            .then(
                "wait-for-checks",
                not_passed("checks.log", vec![file("checks.log", "lint failed\n")]),
            );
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
            .contains("stopped at wait-for-checks: the round limit is reached"),
        "{}",
        run.stdout
    );
    assert!(run.stdout.contains("rounds used: 3 of 3"), "{}", run.stdout);
    let pending = factory.ok(&["pending", "--project", "bookshop"]);
    assert!(
        pending.contains("w1: stopped at wait-for-checks"),
        "{pending}"
    );
    assert!(pending.contains("factory work retry w1"), "{pending}");
    assert!(stand_in.script_is_spent());

    factory.note("The owner gives the work one more round, and its checks pass.");
    stand_in
        .then("Build", passed(Vec::new()))
        .then("Review", passed(Vec::new()))
        .then("open-pull-request", passed(Vec::new()))
        .then("wait-for-checks", passed(Vec::new()));
    let run = factory.run(&["work", "retry", "w1", "--wait"]);
    assert_eq!(run.status, 0, "{}{}", run.stdout, run.stderr);
    assert!(run.stdout.contains("status: ended"), "{}", run.stdout);
    assert!(run.stdout.contains("rounds used: 3 of 4"), "{}", run.stdout);
    assert!(
        run.stdout.contains("Build round 4: passed"),
        "{}",
        run.stdout
    );
    assert!(stand_in.script_is_spent());
    let run = factory.run(&["work", "retry", "w1"]);
    assert!(run.stderr.contains("no-retry"), "{}", run.stderr);
}
