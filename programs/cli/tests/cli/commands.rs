use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::os::unix::ffi::OsStrExt;
use std::process::{Command, Stdio};

use crate::support::{Factory, file, passed};

// the CLI where no engine listens: a command it takes fails with status 1 and changes nothing
fn without_engine() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_factory"));
    command.env(
        "XDG_RUNTIME_DIR",
        std::env::temp_dir().join("factory-no-engine"),
    );
    command
}

#[test]
fn a_bare_invocation_prints_help_without_an_engine() {
    let output = without_engine().output().unwrap();
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("factory pending"));
    assert!(
        help.contains(
            "\n  factory check                            the readiness of this machine\n"
        ),
        "{help}"
    );
}

#[test]
fn an_absent_engine_is_one_json_failure() {
    let output = without_engine()
        .args(["--json", "pending"])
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
    let [_, stderr] = factory(&["project", "flow", "bookshop", "fix", "--checking", "codex"]);
    assert!(
        stderr.starts_with("factory: --checking goes with project harness\n"),
        "{stderr}"
    );
}

#[test]
fn an_argument_that_is_not_utf_8_is_a_usage_error() {
    let run = |last: &[&str]| {
        let output = without_engine()
            .args(["work", "remark", "w1", "See the file.", "--attach"])
            .arg(OsStr::from_bytes(b"raport-\xb3.txt"))
            .args(last)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        [output.stdout, output.stderr].map(|text| String::from_utf8(text).unwrap())
    };
    let [stdout, stderr] = run(&[]);
    assert_eq!(stdout, "");
    assert!(
        stderr
            .starts_with("factory: the argument `raport-\u{fffd}.txt` is not UTF-8\n\nfactory - "),
        "{stderr}"
    );
    let [stdout, stderr] = run(&["--json"]);
    assert_eq!(
        stdout,
        "{\"refused\":{\"code\":\"usage\",\"description\":\"the argument `raport-\u{fffd}.txt` is not UTF-8\",\"retry_safe\":false,\"problems\":[]}}\n"
    );
    assert_eq!(stderr, "");
}

#[test]
fn an_option_a_command_does_not_take_and_a_flag_given_twice_are_usage_errors() {
    for (line, surplus) in [
        (
            &["flow", "default", "fix", "--project", "bookshop"][..],
            "--project",
        ),
        (
            &["answers", "remove", "1", "--project", "bookshop"],
            "--project",
        ),
        (
            &["project", "harness", "bookshop", "codex", "--checking"],
            "--checking",
        ),
        (
            &[
                "project",
                "harness",
                "bookshop",
                "codex",
                "--checking",
                "kilo",
                "--checking",
                "kilo",
            ],
            "--checking",
        ),
        (&["work", "end", "w1", "--wait", "--wait"], "--wait"),
        (&["work", "list", "--all", "--all"], "--all"),
        (
            &["work", "files", "w1", "--unfinished", "--unfinished"],
            "--unfinished",
        ),
        (&["--json", "work", "show", "w1", "--json"], "--json"),
        (&["check", "--wait"], "--wait"),
        (&["check", "codex"], "codex"),
    ] {
        let output = without_engine().args(line).output().unwrap();
        let written = [output.stdout, output.stderr].concat();
        let written = String::from_utf8_lossy(&written);
        // status 1 is a command that was taken and found no engine
        assert_eq!(output.status.code(), Some(2), "{line:?}: {written}");
        assert!(
            written.contains(&format!("unexpected `{surplus}`")),
            "{line:?}: {written}"
        );
    }
}

#[test]
fn a_failed_write_to_standard_output_fails_the_command_and_a_reader_that_is_gone_does_not() {
    let factory = Factory::start("standard-output");
    factory.write(
        "one.flow",
        "flow one\nrounds 1\nsession Build class=standard\n",
    );
    factory.ok(&["flow", "add", "one.flow"]);
    factory.ok(&[
        "project",
        "add",
        "bookshop",
        "--repository",
        "api=github:owner/api",
        "--base",
        "main",
    ]);
    factory.stand_in.then(
        "Build",
        passed(vec![
            file("log.txt", "a line\n"),
            file("tail.txt", "no end of line"),
        ]),
    );
    let filing = [
        "work",
        "file",
        "bookshop",
        "--flow",
        "one",
        "--harness",
        "stand-in",
        "--wait",
        "A request.",
    ];
    factory.ok(&filing);
    let run = |line: &[&str], stdout: Stdio| {
        let output = factory.command(line).stdout(stdout).output().unwrap();
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };

    let full = || Stdio::from(OpenOptions::new().write(true).open("/dev/full").unwrap());
    let failed = "factory: refused (client-failed): standard output: No space left on device (os error 28)\n";
    for line in [
        &["work", "read", "w1", "steps/log.txt"][..],
        &["work", "read", "w1", "steps/tail.txt"],
        &["work", "show", "w1"],
        &["work", "export", "w1", "out"],
        &[],
    ] {
        assert_eq!(run(line, full()), (Some(1), failed.to_string()), "{line:?}");
    }
    // with --json the failure has nowhere to go, and the status alone tells of it
    for line in [
        &["--json", "work", "show", "w1"][..],
        &["--json", "work", "export", "w1", "out"],
    ] {
        assert_eq!(run(line, full()), (Some(1), String::new()), "{line:?}");
    }
    // a waiting command writes the view it returns with
    factory.stand_in.then("Build", passed(Vec::new()));
    let waiting = [&["--json"][..], &filing].concat();
    assert_eq!(run(&waiting, full()), (Some(1), String::new()));

    let gone = || {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        Stdio::from(writer)
    };
    for (line, status) in [
        (&["work", "show", "w1"][..], 0),
        (&["--json", "work", "show", "w1"], 0),
        (&["--json", "work", "show", "w9"], 1),
        (&["--json", "work", "shout"], 2),
        (&[], 0),
    ] {
        assert_eq!(run(line, gone()), (Some(status), String::new()), "{line:?}");
    }
}

#[test]
fn a_failed_write_to_standard_error_leaves_the_command_its_status() {
    for (line, status) in [(&["work", "shout"][..], 2), (&["pending"], 1)] {
        let full = OpenOptions::new().write(true).open("/dev/full").unwrap();
        let output = without_engine().args(line).stderr(full).output().unwrap();
        assert_eq!(output.status.code(), Some(status), "{line:?}");
    }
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
    // the lines of the problems that cannot be written leave the refusal its status
    let full = OpenOptions::new().write(true).open("/dev/full").unwrap();
    let unwritten = factory
        .command(&["work", "file", "bookshop", "A request."])
        .stderr(full)
        .status()
        .unwrap();
    assert_eq!(unwritten.code(), Some(1));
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

#[test]
fn a_scenario_that_passed_leaves_no_root() {
    // no work is filed: an idle engine writes nothing once `start` returned, so nothing comes back into the root
    let factory = Factory::start("leaves-no-root");
    let root = factory.root.clone();
    drop(factory);
    assert!(!root.exists(), "{} stayed", root.display());
}
