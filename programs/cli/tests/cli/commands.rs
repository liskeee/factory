use std::process::Command;

use crate::support::Factory;

#[test]
fn a_bare_invocation_prints_help_without_an_engine() {
    let output = Command::new(env!("CARGO_BIN_EXE_factory"))
        .env(
            "XDG_RUNTIME_DIR",
            std::env::temp_dir().join("factory-no-engine"),
        )
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("factory pending"));
}

#[test]
fn an_absent_engine_is_one_json_failure() {
    let output = Command::new(env!("CARGO_BIN_EXE_factory"))
        .args(["--json", "pending"])
        .env(
            "XDG_RUNTIME_DIR",
            std::env::temp_dir().join("factory-no-engine"),
        )
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(stdout.lines().count(), 1);
    assert!(
        stdout.contains(r#""code":"engine-unreachable""#),
        "{stdout}"
    );
}

#[test]
fn a_refused_filing_names_every_problem_at_once() {
    let factory = Factory::start("refusal");
    factory.ok(&[
        "project",
        "add",
        "bookshop",
        "--repository",
        "api=github:owner/api",
        "--base",
        "main",
    ]);
    let run = factory.run(&[
        "--json",
        "work",
        "file",
        "bookshop",
        "--flow",
        "missing",
        "--harness",
        "stand-in",
        "--earlier",
        "w9",
        "--repository",
        "mobile",
        "A request.",
    ]);
    assert_eq!(run.status, 1);
    assert_eq!(run.stdout.lines().count(), 1);
    for code in ["unknown-flow", "unknown-work", "unknown-repository"] {
        assert!(
            run.stdout.contains(&format!(r#""code":"{code}""#)),
            "{}",
            run.stdout
        );
    }
}

#[test]
fn a_work_cannot_name_an_earlier_work_that_has_not_ended() {
    let factory = Factory::start("earlier");
    factory.write(
        "one.flow",
        "flow one\nrounds 1\nsession Build class=standard\n",
    );
    factory.ok(&[
        "project",
        "add",
        "bookshop",
        "--repository",
        "api=github:owner/api",
        "--base",
        "main",
    ]);
    factory.ok(&["flow", "add", "--project", "bookshop", "one.flow"]);
    factory
        .stand_in
        .then("Build", crate::support::question("Which?", "this one"));
    factory.exits(
        10,
        &[
            "work",
            "file",
            "bookshop",
            "--flow",
            "one",
            "--harness",
            "stand-in",
            "--wait",
            "First.",
        ],
    );
    let run = factory.run(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "one",
        "--harness",
        "stand-in",
        "--earlier",
        "w1",
        "Second.",
    ]);
    assert_eq!(run.status, 1);
    assert!(run.stderr.contains("earlier-not-ended"), "{}", run.stderr);
}

#[test]
fn the_owner_withdraws_a_standing_answer() {
    let factory = Factory::start("answers");
    factory.ok(&["answers", "add", "Keep texts true."]);
    factory.ok(&["answers", "remove", "1"]);
    assert!(
        !factory
            .ok(&["answers", "list"])
            .contains("Keep texts true.")
    );
}

#[test]
fn a_project_that_forbids_merge_refuses_a_flow_that_merges_and_keeps_the_waiting_variant() {
    let factory = Factory::start("forbid-merge");
    factory.write(
        "merging.flow",
        "flow merging\nrounds 1\nsession Build class=fast\noperation open-pull-request\noperation merge\n",
    );
    factory.write(
        "waiting.flow",
        "flow waiting\nrounds 1\nsession Build class=fast\noperation open-pull-request\noperation wait-for-merge\n",
    );
    factory.ok(&[
        "project",
        "add",
        "client",
        "--repository",
        "api=github:owner/api",
        "--base",
        "main",
        "--forbid",
        "merge",
    ]);
    let unknown = factory.run(&[
        "project",
        "add",
        "other",
        "--repository",
        "api=github:owner/api",
        "--base",
        "main",
        "--forbid",
        "deploy",
    ]);
    assert_eq!(unknown.status, 1, "{}", unknown.stdout);
    assert!(
        unknown.stderr.contains("`deploy` is not an operation"),
        "{}",
        unknown.stderr
    );
    let refused = factory.run(&["flow", "add", "merging.flow", "--project", "client"]);
    assert_eq!(refused.status, 1);
    assert!(
        refused.stderr.contains("project `client` forbids `merge`"),
        "{}",
        refused.stderr
    );
    factory.ok(&["flow", "add", "merging.flow"]);
    factory.ok(&["flow", "add", "waiting.flow", "--project", "client"]);
    let filed = factory.run(&[
        "work",
        "file",
        "client",
        "--flow",
        "merging",
        "--harness",
        "stand-in",
        "A request.",
    ]);
    assert_eq!(filed.status, 1);
    assert!(
        filed.stderr.contains("project `client` forbids `merge`"),
        "{}",
        filed.stderr
    );
    factory.ok(&[
        "work",
        "file",
        "client",
        "--flow",
        "waiting",
        "--harness",
        "stand-in",
        "A request.",
    ]);
}
