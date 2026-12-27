use std::fs;

use crate::support::{Factory, Run, read};

pub const BUILD_FLOW: &str = "flow build
rounds 2
session Plan class=fast skill=tiny-plan
session Build class=fast
session Review class=fast skill=tiny-review back=Build
operation open-pull-request
";

pub const ONE_STEP_FLOW: &str = "flow once
rounds 1
session Note class=fast
operation open-pull-request
";

pub const ASKING_FLOW: &str = "flow asking
rounds 2
session Note class=fast
consent Approve back=Note
";

const CLONE: &str = "state/factory/works/w1/repositories/tiny";

pub const PLAN_SKILL: &str = "---
name: tiny-plan
description: Plans a tiny change as a short checklist in the work folder.
---

Write the plan for the request to `steps/plan.md` in the work folder: a checklist of at most three lines.
The last line of the plan is exactly `-- planned with tiny-plan`.
Change nothing in any repository.
";

pub const REVIEW_SKILL: &str = "---
name: tiny-review
description: Reviews the last commit of a tiny change against its plan.
---

Read `steps/plan.md` in the work folder and the commits of the repository since its first commit.
Write what you found to `steps/review.md`, one short line per finding.
Pass when the commits do what the plan says; otherwise do not pass and name `steps/review.md` as the report.
";

pub const INSTRUCTIONS: &str = "Every commit message in this repository starts with `tiny: `.\n";

pub const STANDING_ANSWER: &str =
    "Every file you write under steps/ starts with the line `Standing answer applied.`";

// an executor that finds the login of the installed harness in the home of the person who runs the tests
pub fn start(name: &str) -> Option<Factory> {
    let home = std::env::var("HOME").unwrap();
    Factory::start_processes_with(name, &[("HOME", home)], &[])
}

pub fn prepare(factory: &Factory, harness: &str) {
    for (skill, text) in [("tiny-plan", PLAN_SKILL), ("tiny-review", REVIEW_SKILL)] {
        fs::create_dir_all(factory.path(&format!("skills/{skill}"))).unwrap();
        factory.write(&format!("skills/{skill}/SKILL.md"), text);
        factory.ok(&["skill", "add", &format!("skills/{skill}")]);
    }
    let origin = "state/factory/mirrors/github/owner/tiny.git";
    fs::create_dir_all(factory.path(origin)).unwrap();
    factory.git(origin, &["init", "--quiet", "--initial-branch=main"]);
    factory.write(&format!("{origin}/names.txt"), "Ada\nLinus\nMargaret\n");
    factory.git(origin, &["add", "--all"]);
    factory.git(origin, &["commit", "--quiet", "--message", "base"]);
    factory.write("tiny.md", INSTRUCTIONS);
    factory.write("build.flow", BUILD_FLOW);
    factory.write("once.flow", ONE_STEP_FLOW);
    factory.write("asking.flow", ASKING_FLOW);
    factory.note(&format!(
        "The owner sets up a throwaway project with its instructions and one standing answer, for works on {harness}."
    ));
    factory.ok(&[
        "project",
        "add",
        "throwaway",
        "--repository",
        "tiny=github:owner/tiny",
        "--base",
        "main",
    ]);
    factory.ok(&["flow", "add", "build.flow"]);
    factory.ok(&["flow", "add", "once.flow"]);
    factory.ok(&["flow", "add", "asking.flow"]);
    factory.ok(&["instructions", "set", "throwaway", "tiny", "tiny.md"]);
    factory.ok(&["answers", "add", "--project", "throwaway", STANDING_ANSWER]);
}

pub fn file(factory: &Factory, harness: &str, flow: &str, request: &str) -> Run {
    factory.run(&[
        "work",
        "file",
        "throwaway",
        "--flow",
        flow,
        "--harness",
        harness,
        "--repository",
        "tiny",
        "--wait",
        request,
    ])
}

pub fn logs(factory: &Factory) -> (String, String) {
    let engine = read(&factory.path("factory-engine.log"));
    let executor = read(&factory.path("factory-executor.log"));
    factory.attach("factory-engine log", &engine);
    factory.attach("factory-executor log", &executor);
    let mediator = factory.path("state/factory/works/w1/session/run/mediator.log");
    if let Ok(text) = fs::read_to_string(mediator) {
        factory.attach("mediator log of the last session", &text);
    }
    (engine, executor)
}

pub fn branch_log(factory: &Factory) -> String {
    factory.git(
        "state/factory/works/w1/repositories/tiny",
        &["log", "--format=%s", "factory/main/w1"],
    )
}

pub fn reported_context(engine: &str) -> Option<u64> {
    engine.lines().find_map(|line| {
        line.split(", ")
            .find_map(|part| {
                part.strip_prefix("context at start ")?
                    .strip_suffix(" tokens")
            })
            .and_then(|tokens| tokens.parse::<u64>().ok())
    })
}

pub fn sessions_ended(engine: &str) -> usize {
    // an operation step logs a line of the work too, so only the session lines count
    engine
        .lines()
        .filter(|line| line.starts_with("factory-engine: w1 ") && line.contains(": session of "))
        .count()
}

pub fn asks_twice_and_finishes_after_two_answers(factory: &Factory, harness: &str) {
    factory.note("The owner files a one-step work whose session leaves an uncommitted file and asks two questions one after the other.");
    let asked = file(
        factory,
        harness,
        "asking",
        "Work in the repository tiny. Unless draft.txt already exists there, create it holding one line, \
         the output of `date +%s%N`, and do not commit it yet. Then ask the owner with your question tool \
         whether the greeting file is named hello.txt or hi.txt, recommending hello.txt. After the owner's \
         answer to that, ask the owner with your question tool whether the greeting is `hello` or `hi`, \
         recommending `hello`. With both answers, create the greeting file holding the greeting as its \
         only line, and commit it together with draft.txt.",
    );
    let (_, executor) = logs(factory);
    let pending = factory.ok(&["pending"]);
    assert!(
        pending.contains("hello.txt"),
        "{pending}\n{}{}\n{executor}",
        asked.stdout,
        asked.stderr
    );
    let draft = read(&factory.path(&format!("{CLONE}/draft.txt")));
    factory.attach(
        "the clone after the first question",
        &factory.git(CLONE, &["status", "--short"]),
    );
    for greeting in ["hello.txt", "hi.txt"] {
        assert!(
            !factory.path(&format!("{CLONE}/{greeting}")).exists(),
            "the session went ahead of the answer and wrote {greeting}\n{executor}"
        );
    }
    factory.note("The owner answers the first question, and a fresh session asks the second.");
    factory.run(&["answer", "w1", "hello.txt", "--wait"]);
    factory.ok(&["pending"]);
    factory.note("The owner answers the second question against the recommendation, and a fresh session finishes.");
    let answered = factory.run(&["answer", "w1", "hi", "--wait"]);
    let (engine, executor) = logs(factory);
    factory.attach(
        "first message of the last session",
        &read(&factory.path("state/factory/works/w1/session/first-message.md")),
    );
    assert!(
        answered
            .stdout
            .contains("waiting for the owner's consent at Approve"),
        "{}{}\n{engine}\n{executor}",
        answered.stdout,
        answered.stderr
    );
    assert_eq!(sessions_ended(&engine), 3, "{engine}");
    // a session may also ask through the result file, so how each question came is recorded and not required
    factory.attach(
        "questions asked live, of two",
        &executor
            .matches("ended the session: it asked a live question")
            .count()
            .to_string(),
    );
    assert_eq!(
        factory
            .git(CLONE, &["show", "factory/main/w1:hello.txt"])
            .trim(),
        "hi"
    );
    assert_eq!(
        factory.git(CLONE, &["show", "factory/main/w1:draft.txt"]),
        draft,
        "the file left uncommitted before the first question is the one the last session committed"
    );
}

pub fn a_remark_of_the_owner_is_in_the_first_message(factory: &Factory, harness: &str) {
    factory
        .note("The owner files a one-step work and sends it back from the consent with a remark.");
    file(
        factory,
        harness,
        "asking",
        "Create hello.txt in the repository tiny holding the line `hello`, and commit it.",
    );
    let remark = "Add a second line `remarked` to hello.txt.";
    let sent = factory.run(&["consent", "--remark", remark, "--wait", "w1", "fail"]);
    let (engine, executor) = logs(factory);
    let message = read(&factory.path("state/factory/works/w1/session/first-message.md"));
    factory.attach("first message of the session after the remark", &message);
    assert!(
        message.contains(&format!(
            "The owner did not pass the consent step Approve and remarked:\n{remark}\n"
        )),
        "{message}"
    );
    assert!(
        sent.stdout
            .contains("waiting for the owner's consent at Approve"),
        "{}{}\n{engine}\n{executor}",
        sent.stdout,
        sent.stderr
    );
    assert_eq!(sessions_ended(&engine), 2, "{engine}");
    assert_eq!(
        factory.git(CLONE, &["show", "factory/main/w1:hello.txt"]),
        "hello\nremarked\n"
    );
}

pub fn a_session_hands_over_on_the_effort_the_owner_set(
    factory: &Factory,
    harness: &str,
    model: &str,
) {
    factory.note("The owner sets the effort low for the class fast and files a one-step work.");
    factory.ok(&[
        "harness", "class", harness, "fast", model, "--effort", "low",
    ]);
    let run = file(
        factory,
        harness,
        "once",
        "Write the word hello to steps/hello.md. Change nothing in any repository.",
    );
    let (engine, executor) = logs(factory);
    assert!(
        run.stdout.contains("stopped at open-pull-request"),
        "{}{}\n{engine}\n{executor}",
        run.stdout,
        run.stderr
    );
    assert_eq!(sessions_ended(&engine), 1, "{engine}");
    let hello = factory.ok(&["work", "read", "w1", "steps/hello.md"]);
    assert!(hello.contains("hello"), "{hello}");
}

// asks the program alone, with no session, no login and no network
pub fn the_check_tells_the_version_of_the_installed_program(factory: &Factory, harness: &str) {
    let check = factory.ok(&["check"]);
    let told = check.split_once(&format!("  {harness}: "));
    assert!(
        told.is_some_and(|(_, told)| told.starts_with(|c: char| c.is_ascii_digit())),
        "{check}"
    );
}
