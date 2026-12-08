use domain::{LimitWindow, StopReason, Usage};
use serde_json::Value;
use workflow::StepEnd;

use crate::support::{Factory, file, passed};

const KILO: &str = r#"{"name": "kilo", "title": "Kilo", "program": "kilo", "arguments": ["acp"],
  "login": [".local/share/kilo/auth.json"], "versions": ["1.0.0"]}
"#;

const NOTE_FLOW: &str = "flow note
rounds 1
session Write class=fast
";

fn refused(factory: &Factory, arguments: &[&str], code: &str) -> String {
    let run = factory.run(arguments);
    assert_eq!(run.status, 1, "{}", run.stdout);
    assert!(run.stderr.contains(&format!("({code})")), "{}", run.stderr);
    run.stderr
}

fn set_up(factory: &Factory) {
    factory.write("note.flow", NOTE_FLOW);
    factory.ok(&[
        "project",
        "add",
        "bookshop",
        "--repository",
        "api=github:owner/api",
        "--base",
        "main",
    ]);
    factory.ok(&["flow", "add", "note.flow"]);
}

fn file_on(factory: &Factory, harness: &str) -> String {
    factory.ok(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "note",
        "--harness",
        harness,
        "--read-only",
        "api",
        "--wait",
        "Write it down.",
    ])
}

fn usage(version: &str, limits: &[(&str, u32)]) -> Option<Usage> {
    Some(Usage {
        model: Some("claude-haiku-5-5".into()),
        harness_version: Some(version.into()),
        tokens: Some(100),
        context_at_start: None,
        limits: limits
            .iter()
            .map(|(window, used_percent)| LimitWindow {
                window: window.to_string(),
                used_percent: *used_percent,
                resets_at: 1_796_119_200,
            })
            .collect(),
    })
}

#[test]
fn the_owner_adds_a_harness_by_configuration_and_sees_every_harness() {
    let factory = Factory::start("harnesses");
    set_up(&factory);

    factory.note("The factory starts with its built-in harnesses, none of them used.");
    assert_eq!(
        factory.ok(&["harness", "list"]),
        "claude-code  ready  0 of 3  limits unknown\n\
         codex        ready  0 of 3  limits unknown\n\
         opencode     ready  0 of 3  limits unknown\n\
         antigravity  ready  0 of 3  limits unknown\n\
         stand-in     ready  0 of 3  limits unknown\n"
    );
    assert_eq!(
        factory.ok(&["harness", "show", "antigravity"]),
        "harness antigravity (built in)\n\
         state: ready\n\
         sessions: 0 of 3\n\
         session limit: 3 (default 3)\n\
         classes:\n\
         \x20 fast      gemini-3.8-flash, effort medium\n\
         \x20 standard  gemini-4-argon, effort medium\n\
         \x20 strong    gemini-4-neon, effort high\n\
         versions: run against 1.5.18, installed unknown\n\
         limits: unknown\n"
    );
    refused(&factory, &["harness", "show", "kilo"], "unknown-harness");

    factory.note(
        "A configuration that takes a built-in name or breaks the bounds of a login is refused.",
    );
    factory.write("opencode.json", &KILO.replace("\"kilo\"", "\"opencode\""));
    let taken = refused(
        &factory,
        &["harness", "add", "opencode.json"],
        "harness-exists",
    );
    assert!(
        taken.contains("the name `opencode` belongs to a harness built into the factory"),
        "{taken}"
    );
    factory.write(
        "broken.json",
        &KILO.replace(
            r#"[".local/share/kilo/auth.json"]"#,
            r#"["/etc/kilo", ".ssh"], "session_limit": 0"#,
        ),
    );
    let broken = refused(
        &factory,
        &["harness", "add", "broken.json"],
        "harness-invalid",
    );
    assert!(
        broken.contains("the login path `/etc/kilo` is not a path inside the home directory")
            && broken.contains("the login path `.ssh` overlaps `.ssh/config`")
            && broken.contains("the session limit is a whole number from 1"),
        "{broken}"
    );
    factory.write(
        "unknown.json",
        &KILO.replace("\"title\"", "\"capabilities\": [], \"title\""),
    );
    let unknown = refused(
        &factory,
        &["harness", "add", "unknown.json"],
        "harness-invalid",
    );
    assert!(
        unknown.contains("unknown field `capabilities`"),
        "{unknown}"
    );

    factory.note("The owner adds Kilo; a work names it, and its order carries the configuration.");
    factory.write("kilo.json", KILO);
    assert_eq!(
        factory.ok(&["harness", "add", "kilo.json"]),
        "added harness kilo\n"
    );
    assert!(
        factory
            .ok(&["harness", "list"])
            .ends_with("kilo         ready  0 of 3  limits unknown\n")
    );
    assert_eq!(
        factory.ok(&["harness", "show", "kilo"]),
        "harness kilo (added by the owner)\n\
         state: ready\n\
         sessions: 0 of 3\n\
         session limit: 3 (default 3)\n\
         classes: the default model of the harness\n\
         versions: run against 1.0.0, installed unknown\n\
         limits: unknown\n"
    );
    refused(
        &factory,
        &["project", "harness", "bookshop", "nowhere"],
        "unknown-harness",
    );
    refused(
        &factory,
        &[
            "work",
            "file",
            "bookshop",
            "--flow",
            "note",
            "--harness",
            "nowhere",
            "Write it down.",
        ],
        "unknown-harness",
    );
    factory.ok(&["project", "harness", "bookshop", "kilo"]);
    factory
        .stand_in
        .then("Write", passed(vec![file("note.md", "A note.\n")]));
    file_on(&factory, "kilo");
    let request = factory.stand_in.last_seen("Write");
    assert_eq!(request.harness, "kilo");
    assert_eq!(request.configuration.as_deref(), Some(KILO));

    factory.note("A second configuration of the same name replaces the first as a whole.");
    factory.write("kilo.json", &KILO.replace("1.0.0", "1.1.0"));
    factory.ok(&["harness", "add", "kilo.json"]);
    assert!(
        factory
            .ok(&["harness", "show", "kilo"])
            .contains("versions: run against 1.1.0, installed unknown\n")
    );
}

#[test]
fn a_harness_of_another_version_runs_with_a_warning_and_shows_its_last_limit_state() {
    let factory = Factory::start("harness-versions");
    set_up(&factory);
    let installed = sessions::CLAUDE_CODE_VERSIONS[0];

    factory.note("A session on the version the adapter was run against gives no warning.");
    let mut outcome = passed(vec![file("note.md", "A note.\n")]);
    outcome.usage = usage(installed, &[]);
    factory.stand_in.then("Write", outcome);
    file_on(&factory, "claude-code");
    assert!(!factory.ok(&["work", "show", "w1"]).contains("warning:"));

    factory.note("A session on another version runs and leaves a warning and the limit state.");
    let mut outcome = passed(vec![file("note.md", "Another note.\n")]);
    outcome.usage = usage("2.1.999", &[("five_hour", 41), ("seven_day", 12)]);
    factory.stand_in.then("Write", outcome);
    file_on(&factory, "claude-code");
    let warning = format!(
        "warning: claude-code 2.1.999 is installed and the adapter was run against {installed}\n"
    );
    assert!(factory.ok(&["work", "show", "w2"]).ends_with(&warning));
    let show = factory.ok(&["harness", "show", "claude-code"]);
    assert!(
        show.contains(&format!(
            "versions: run against {installed}, installed 2.1.999\nlimits, read "
        )) && show.contains("  five_hour  41 % used, resets 2026-12-01T10:00:00Z\n")
            && show.ends_with(&warning),
        "{show}"
    );
    let list = factory.ok(&["harness", "list"]);
    assert!(
        list.starts_with("claude-code  ready  0 of 3  five_hour 41 %, seven_day 12 %, read "),
        "{list}"
    );

    let json: Value = serde_json::from_str(&factory.ok(&["work", "show", "w2", "--json"])).unwrap();
    assert_eq!(
        json["ok"]["history"][0]["session"]["harness_version"],
        "2.1.999"
    );
    let json: Value =
        serde_json::from_str(&factory.ok(&["harness", "show", "claude-code", "--json"])).unwrap();
    let harness = &json["ok"];
    assert_eq!(harness["reply"], "harness");
    assert_eq!(harness["version_installed"], "2.1.999");
    assert_eq!(harness["limits"]["windows"][1]["window"], "seven_day");
    assert_eq!(harness["classes"][0]["overridden"], false);
}

#[test]
fn a_question_the_adapter_cannot_read_stops_the_work_for_the_owner() {
    let factory = Factory::start("unreadable-question");
    set_up(&factory);
    let problem = "the question tool `question` was called with an input the adapter cannot read: {\"prompt\":\"hi.txt?\"}";
    factory.stand_in.then_end(
        "Write",
        StepEnd::Unfinished {
            reason: problem.into(),
            known: false,
            usage: usage("1.0.0", &[]),
            stop: Some(StopReason::UnreadableQuestion),
        },
    );
    let run = factory.run(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "note",
        "--harness",
        "stand-in",
        "--read-only",
        "api",
        "--wait",
        "Write it down.",
    ]);
    assert_eq!(run.status, 11, "{}", run.stdout);
    let show = factory.ok(&["work", "show", "w1"]);
    assert!(
        show.contains(&format!(
            "status: stopped at Write: the harness asked a question the adapter cannot read: {problem}\ntakes: retry, back, end\n"
        )),
        "{show}"
    );
    assert!(
        show.contains("stopped at Write: the harness asked a question the adapter cannot read\n"),
        "{show}"
    );
    let json: Value = serde_json::from_str(&factory.ok(&["work", "show", "w1", "--json"])).unwrap();
    assert_eq!(json["ok"]["status"]["stop"], "unreadable-question");
}
