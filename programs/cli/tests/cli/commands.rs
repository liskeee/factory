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
fn a_usage_error_with_json_is_one_failure_on_standard_output() {
    let factory = |arguments: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_factory"))
            .args(arguments)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        [output.stdout, output.stderr].map(|text| String::from_utf8(text).unwrap())
    };
    let [stdout, stderr] = factory(&["work", "shout", "--json"]);
    assert_eq!(
        stdout,
        "{\"refused\":{\"code\":\"usage\",\"description\":\"unknown action `work shout`\",\"retry_safe\":false,\"problems\":[]}}\n"
    );
    assert_eq!(stderr, "");
    let [stdout, stderr] = factory(&["work", "shout"]);
    assert_eq!(stdout, "");
    assert!(
        stderr.starts_with("factory: unknown action `work shout`\n\nfactory - "),
        "{stderr}"
    );
    let [_, stderr] = factory(&["work", "read", "w1", "f", "--step", "Plan", "--unfinished"]);
    assert!(
        stderr.starts_with("factory: --unfinished does not go with --step\n"),
        "{stderr}"
    );
}

#[test]
fn the_works_are_listed_in_the_order_of_filing_and_the_ended_ones_only_with_all() {
    let factory = Factory::start("work-list");
    factory.write(
        "one.flow",
        "flow one\nrounds 1\nsession Build class=standard\n",
    );
    factory.ok(&["flow", "add", "one.flow"]);
    for project in ["bookshop", "client"] {
        factory.ok(&[
            "project",
            "add",
            project,
            "--repository",
            "api=github:owner/api",
            "--base",
            "main",
        ]);
    }
    let file = |project: &str| {
        factory.run(&[
            "work",
            "file",
            project,
            "--flow",
            "one",
            "--harness",
            "stand-in",
            "--wait",
            "A request.",
        ])
    };
    assert_eq!(factory.ok(&["work", "list"]), "");
    factory
        .stand_in
        .then(
            "Build",
            crate::support::passed(vec![crate::support::file("plan.md", "plan\n")]),
        )
        .then("Build", crate::support::question("Which?", "this one"))
        .then("Build", crate::support::question("Which?", "this one"));
    assert_eq!(file("bookshop").status, 0);
    assert_eq!(file("bookshop").status, 10);
    assert_eq!(file("client").status, 10);

    let second = "w2  bookshop  one  stand-in  waiting for the owner's answer at Build\n";
    let third = "w3  client  one  stand-in  waiting for the owner's answer at Build\n";
    assert_eq!(factory.ok(&["work", "list"]), format!("{second}{third}"));
    assert_eq!(
        factory.ok(&["work", "list", "--all"]),
        format!("w1  bookshop  one  stand-in  ended\n{second}{third}")
    );
    assert_eq!(factory.ok(&["work", "list", "--project", "client"]), third);
    let json = factory.ok(&["work", "list", "--project", "client", "--json"]);
    assert_eq!(
        json,
        "{\"ok\":{\"reply\":\"works\",\"works\":[{\"work\":\"w3\",\"project\":\"client\",\"flow\":\"one\",\"harness\":\"stand-in\",\"parent\":null,\"status\":{\"state\":\"waiting-answer\",\"step\":\"Build\",\"questions\":[{\"question\":\"Which?\",\"recommendation\":\"this one\"}]}}]}}\n"
    );
    let unknown = factory.run(&["work", "list", "--project", "clinet"]);
    assert_eq!(unknown.status, 1);
    assert!(
        unknown.stderr.contains("unknown-project"),
        "{}",
        unknown.stderr
    );

    assert_eq!(
        factory.ok(&["work", "read", "w1", "steps/plan.md", "--json"]),
        "{\"ok\":{\"reply\":\"content\",\"content\":\"cGxhbgo=\"}}\n"
    );
    let exported: serde_json::Value =
        serde_json::from_str(&factory.ok(&["work", "export", "w1", "out", "--json"])).unwrap();
    assert_eq!(
        exported,
        serde_json::json!({"ok": {"reply": "export", "files": [
            {"path": "factory/request.md", "bytes": 10},
            {"path": "steps/plan.md", "bytes": 5},
        ]}})
    );
    assert_eq!(
        crate::support::read(&factory.path("out/steps/plan.md")),
        "plan\n"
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
