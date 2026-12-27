use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use contracts::{Request, Response};
use domain::{LimitWindow, StopReason, Usage};
use serde_json::Value;
use workflow::{StepEnd, StepOutcome};

use crate::executor::{
    hold_session, mediator_of, origin, program, show_until, show_work_until, wait_for_file,
};
use crate::hold::{seconds_ahead, utc};
use crate::support::{Factory, file, passed, read};

pub const KILO: &str = r#"{"name": "kilo", "title": "Kilo", "program": "kilo", "arguments": ["acp"],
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

// the command that files a work on the harness and waits
fn filing(harness: &str) -> [&str; 11] {
    [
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
    ]
}

fn file_on(factory: &Factory, harness: &str) -> String {
    factory.ok(&filing(harness))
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
         program: none named on this machine\n\
         sessions: 0 of 3\n\
         session limit: 3 (default 3)\n\
         classes:\n\
         \x20 strong    gemini-4-neon, effort high\n\
         \x20 standard  gemini-4-carbon, effort medium\n\
         \x20 fast      gemini-4-hydrogen, effort medium\n\
         versions: run against 1.6.2, installed unknown\n\
         limits: unknown\n"
    );
    refused(&factory, &["harness", "show", "kilo"], "unknown-harness");
    let unreachable = refused(
        &factory,
        &["harness", "program", "codex", "/opt/codex"],
        "executor-unreachable",
    );
    assert!(unreachable.contains("no executor at "), "{unreachable}");
    let unreachable: Value = serde_json::from_str(&factory.exits(1, &["check", "--json"])).unwrap();
    assert_eq!(unreachable["refused"]["code"], "executor-unreachable");
    assert_eq!(unreachable["refused"]["retry_safe"], true);
    let asked = factory.exchange(Request::CheckReadiness);
    assert!(
        matches!(&asked, Response::Refused(failure) if failure.code == "wrong-channel"),
        "{asked:?}"
    );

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
         program: none named on this machine\n\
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
    let work = factory.ok(&["work", "show", "w2"]);
    assert!(work.contains(&format!("\n{warning}history:\n")), "{work}");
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
fn what_a_session_of_a_checking_step_tells_of_its_harness_stands_under_the_checking_harness() {
    let factory = Factory::start("harness-checking");
    set_up(&factory);
    factory.write("kilo.json", KILO);
    factory.ok(&["harness", "add", "kilo.json"]);
    let checked = NOTE_FLOW.replace("note", "checked") + "session Check class=strong back=Write\n";
    factory.write("checked.flow", &checked);
    factory.ok(&["flow", "add", "checked.flow"]);
    let naming = ["project", "harness", "bookshop", "claude-code"];
    factory.ok(&[&naming[..], &["--checking", "kilo"]].concat());

    factory.note("Write runs on claude-code and Check on kilo, and both are of another version than was run against.");
    let told = |version, limits| StepOutcome {
        usage: usage(version, limits),
        ..passed(Vec::new())
    };
    factory
        .stand_in
        .then("Write", told("2.1.999", &[("five_hour", 41)]))
        .then("Check", told("1.1.0", &[("monthly", 12)]));
    let filing = ["work", "file", "bookshop", "--flow", "checked", "--wait"];
    let work = factory.ok(&[&filing[..], &["Write it down."]].concat());
    let of_claude_code = format!(
        "warning: claude-code 2.1.999 is installed and the adapter was run against {}\n",
        sessions::CLAUDE_CODE_VERSIONS.join(", ")
    );
    let of_kilo = "warning: kilo 1.1.0 is installed and the configuration was run against 1.0.0\n";
    let warnings = format!("\n{of_claude_code}{of_kilo}history:\n");
    assert!(work.contains(&warnings), "{warnings} in {work}");
    for (harness, installed, window, warning) in [
        (
            "claude-code",
            "2.1.999",
            "five_hour  41 %",
            &of_claude_code[..],
        ),
        ("kilo", "1.1.0", "monthly  12 %", of_kilo),
    ] {
        let show = factory.ok(&["harness", "show", harness]);
        assert!(
            show.contains(&format!(", installed {installed}\nlimits, read "))
                && show.contains(&format!("Z:\n  {window} used, resets "))
                && show.ends_with(&format!("2026-12-01T10:00:00Z\n{warning}")),
            "{show}"
        );
    }
}

// the harness, the model and the effort of the last session of the step, `-` for the default of the harness
fn ran_on(factory: &Factory, step: &str) -> String {
    let request = factory.stand_in.last_seen(step);
    let or_default = |setting: Option<String>| setting.unwrap_or_else(|| "-".into());
    let (model, effort) = (or_default(request.model), or_default(request.effort));
    format!("{} {model} {effort}", request.harness)
}

// what a new work on the harness ran its step of the class fast on
fn note_on(factory: &Factory, harness: &str) -> String {
    factory.stand_in.then("Write", passed(Vec::new()));
    file_on(factory, harness);
    ran_on(factory, "Write")
}

#[test]
fn a_class_the_owner_sets_holds_from_the_next_session_on_its_harness_in_a_work_that_runs_too() {
    let factory = Factory::start("harness-class");
    set_up(&factory);
    factory.write(
        "checked.flow",
        "flow checked
rounds 1
session Write class=fast
session Check class=fast back=Write
session Judge class=strong back=Write
",
    );
    factory.ok(&["flow", "add", "checked.flow"]);
    let naming = ["project", "harness", "bookshop", "claude-code"];
    factory.ok(&[&naming[..], &["--checking", "codex"]].concat());
    let stand_in = &factory.stand_in;

    factory.note("The first session of a work runs on claude-code while the owner sets the class fast of codex, its checking harness.");
    for step in ["Write", "Check", "Judge"] {
        stand_in.then(step, passed(Vec::new()));
    }
    stand_in.hold();
    let filing = ["work", "file", "bookshop", "--flow", "checked", "--wait"];
    let work = factory.begin(&[&filing[..], &["Write it down."]].concat());
    stand_in.wait_running("Write");
    let setting = ["harness", "class", "codex", "fast"];
    assert_eq!(
        factory.ok(&[&setting[..], &["gpt-6-luna", "--effort", "high"]].concat()),
        "set class fast of codex\n"
    );
    let show = factory.ok(&["harness", "show", "codex"]);
    assert!(
        show.contains(
            "
classes:
  strong    gpt-6.2-sol
  standard  gpt-6.1-terra
  fast      gpt-6-luna, effort high (overridden)
versions: "
        ),
        "{show}"
    );
    let show = factory.ok(&["harness", "show", "codex", "--json"]);
    let show: Value = serde_json::from_str(&show).unwrap();
    assert_eq!(
        show["ok"]["classes"],
        serde_json::json!([
            {"class": "strong", "model": "gpt-6.2-sol", "effort": null, "overridden": false},
            {"class": "standard", "model": "gpt-6.1-terra", "effort": null, "overridden": false},
            {"class": "fast", "model": "gpt-6-luna", "effort": "high", "overridden": true},
        ])
    );
    stand_in.release();
    let work = work.finish(&factory);
    assert_eq!(work.status, 0, "{}{}", work.stdout, work.stderr);
    assert_eq!(ran_on(&factory, "Write"), "claude-code claude-haiku-5-5 -");
    assert_eq!(ran_on(&factory, "Check"), "codex gpt-6-luna high");
    assert_eq!(ran_on(&factory, "Judge"), "codex gpt-6.2-sol -");

    factory.note(
        "A second setting replaces the first as a whole: with no effort named, none is left.",
    );
    factory.ok(&[&setting[..], &["gpt-6.1-terra"]].concat());
    assert_eq!(note_on(&factory, "codex"), "codex gpt-6.1-terra -");
    let on_another = note_on(&factory, "claude-code");
    assert_eq!(on_another, "claude-code claude-haiku-5-5 -");
}

#[test]
fn a_class_the_owner_set_stays_in_the_store_until_the_owner_withdraws_it() {
    let factory = Factory::start("harness-class-store");
    set_up(&factory);
    let shows = |fast: &str| {
        let show = factory.ok(&["harness", "show", "antigravity"]);
        assert!(show.contains(&format!("\n  fast      {fast}\n")), "{show}");
    };
    // the records of the command, to which the same command adds none; the cleanup of a work may record meanwhile
    let twice = |words: &[&str], said: &str| {
        let command = [&["harness", "class", "antigravity", "fast"], words].concat();
        let [first, second] = [(); 2].map(|()| {
            assert_eq!(factory.ok(&command), said);
            let log = read(&factory.path("data/factory/workspace/events.jsonl"));
            let of_the_command = |line: &&str| line.contains("harness-class-set");
            log.lines().filter(of_the_command).collect::<String>()
        });
        assert_eq!(first, second);
        first
    };
    let set = "set class fast of antigravity\n";

    factory.note("An entry equal to that of the configuration is one of the owner all the same.");
    twice(&["gemini-4-hydrogen", "--effort", "medium"], set);
    shows("gemini-4-hydrogen, effort medium (overridden)");

    factory.note(
        "The entry of the owner carries no effort, though that of the configuration has one.",
    );
    let recorded = twice(&["gemini-4-neon"], set);
    assert!(
        recorded.contains(
            r#"{"event":"harness-class-set","harness":"antigravity","class":"fast","entry":{"model":"gemini-4-neon","effort":null}}"#
        ),
        "{recorded}"
    );
    shows("gemini-4-neon (overridden)");
    let ran = note_on(&factory, "antigravity");
    assert_eq!(ran, "antigravity gemini-4-neon -");

    factory.note("--default withdraws it, and changes nothing where there is nothing to withdraw.");
    let returned = "returned class fast of antigravity to its default\n";
    let recorded = twice(&["--default"], returned);
    assert!(
        recorded.contains(
            r#"{"event":"harness-class-set","harness":"antigravity","class":"fast","entry":null}"#
        ),
        "{recorded}"
    );
    shows("gemini-4-hydrogen, effort medium");
    let ran = note_on(&factory, "antigravity");
    assert_eq!(ran, "antigravity gemini-4-hydrogen medium");
}

#[test]
fn a_class_set_on_a_harness_with_no_class_table_is_the_only_one_with_a_model() {
    let factory = Factory::start("harness-class-alone");
    set_up(&factory);
    factory.write("kilo.json", KILO);
    factory.ok(&["harness", "add", "kilo.json"]);
    let both = NOTE_FLOW.replace("note", "both") + "session Judge class=strong\n";
    factory.write("both.flow", &both);
    let choosing =
        NOTE_FLOW.replace("note", "choosing") + "session Judge class=fast requires=model-choice\n";
    factory.write("choosing.flow", &choosing);
    factory.ok(&["flow", "add", "both.flow"]);
    factory.ok(&["flow", "add", "choosing.flow"]);
    let filing = |flow| {
        let filing = ["work", "file", "bookshop", "--harness", "kilo", "--wait"];
        [&filing[..], &["--flow", flow, "Write it down."]].concat()
    };

    let set = [
        "harness", "class", "kilo", "fast", "kilo-1", "--effort", "low",
    ];
    assert_eq!(factory.ok(&set), "set class fast of kilo\n");
    let show = factory.ok(&["harness", "show", "kilo"]);
    assert!(
        show.contains("\nclasses:\n  fast  kilo-1, effort low (overridden)\nversions: "),
        "{show}"
    );
    let stand_in = &factory.stand_in;
    stand_in.then("Write", passed(Vec::new()));
    stand_in.then("Judge", passed(Vec::new()));
    factory.ok(&filing("both"));
    assert_eq!(ran_on(&factory, "Write"), "kilo kilo-1 low");
    assert_eq!(ran_on(&factory, "Judge"), "kilo - -");

    factory.note("What the harness can do stays what its configuration declares, which names no class table.");
    let lacks = refused(&factory, &filing("choosing"), "capability-missing");
    assert!(
        lacks.contains("step `Judge` requires `model-choice`, which the harness `kilo` lacks"),
        "{lacks}"
    );

    factory.ok(&["harness", "class", "--default", "kilo", "fast"]);
    let show = factory.ok(&["harness", "show", "kilo"]);
    assert!(
        show.contains("\nclasses: the default model of the harness\n"),
        "{show}"
    );
}

#[test]
fn a_class_with_no_model_or_with_a_word_the_harness_cannot_take_is_refused() {
    let factory = Factory::start("harness-class-refused");
    set_up(&factory);
    let recorded = || factory.changes();
    let before = recorded();
    let wanted = "expected a model or --default";
    for (words, usage) in [
        (&["codex", "fast"][..], wanted),
        (&["codex", "fast", "--effort", "high"], wanted),
        (
            &["codex", "fast", "gpt-6-luna", "--default"],
            "unexpected `gpt-6-luna`",
        ),
        (
            &["codex", "fast", "--default", "--effort", "high"],
            "--effort does not go with --default",
        ),
        (
            &["codex", "fast", "gpt-6-luna", "--effort"],
            "unexpected `--effort`",
        ),
        (&["codex", "--default"], "expected a class"),
    ] {
        let run = factory.run(&[&["harness", "class"], words].concat());
        assert_eq!(run.status, 2, "{words:?}: {}{}", run.stdout, run.stderr);
        let usage = format!("factory: {usage}\n");
        assert!(run.stderr.starts_with(&usage), "{words:?}: {}", run.stderr);
    }
    for (words, refusal, field) in [
        (
            &["kilo", "fast", "kilo-1"][..],
            "(unknown-harness): no harness `kilo`",
            "harness",
        ),
        (
            &["kilo", "fast", "--default"],
            "(unknown-harness): no harness `kilo`",
            "harness",
        ),
        (
            &["codex", "huge", "gpt-6-luna"],
            "(unknown-class): no model class `huge`",
            "class",
        ),
        (
            &["codex", "Fast", "--default"],
            "(unknown-class): no model class `Fast`",
            "class",
        ),
        (
            &["codex", "fast", " "],
            "(empty-text): the model of a class needs a text",
            "model",
        ),
        (
            &["codex", "fast", "gpt-6-luna", "--effort", ""],
            "(empty-text): the effort of a class needs a text",
            "effort",
        ),
        (
            &["stand-in", "fast", "any", "--effort", "low"],
            "(effort-unsupported): the harness `stand-in` takes no effort",
            "effort",
        ),
        // every problem of a command is told at once
        (
            &["kilo", "huge", " ", "--effort", ""],
            "(refused): no harness `kilo`; no model class `huge`; the model of a class needs a text; the effort of a class needs a text",
            "harness",
        ),
        (
            &["stand-in", "huge", "any", "--effort", "low"],
            "(refused): no model class `huge`; the harness `stand-in` takes no effort",
            "class",
        ),
    ] {
        let run = factory.run(&[&["harness", "class"], words].concat());
        assert_eq!(run.status, 1, "{words:?}: {}{}", run.stdout, run.stderr);
        let refusal = format!("factory: refused {refusal}\n  {field}: ");
        assert!(
            run.stderr.starts_with(&refusal),
            "{words:?}: {}",
            run.stderr
        );
    }
    assert_eq!(recorded(), before);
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
            cause: None,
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

// the fake ACP agent of the executor's tests, which asks a question at its second prompt
const FAKE: &str = r#"{"name": "fake", "title": "Fake", "program": "agent",
  "login": ["login/auth.json", "data"],
  "files": {"config/fake.json": "{}"}, "question_tool": "question", "versions": ["0.4.2"]}
"#;
const FAKE_AGENT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../executor/tests/fake-acp");
const FAKE_CODEX: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../executor/tests/fake-codex");

// the home of the scenario holds the login of the fake agent
fn start_with_fake_agent(name: &str) -> Option<Factory> {
    start_with_fake_agent_on(name, &[])
}

// the same with settings of the executor
fn start_with_fake_agent_on(name: &str, executor: &[(&str, String)]) -> Option<Factory> {
    let factory = Factory::start_processes_with(name, executor, &[])?;
    // the executor reads its home only when a session starts
    std::fs::create_dir_all(factory.path("home/login")).unwrap();
    std::fs::create_dir_all(factory.path("home/data")).unwrap();
    factory.write("home/login/auth.json", "{}");
    origin(&factory, "api", "alert.rs");
    set_up(&factory);
    Some(factory)
}

#[test]
fn the_owner_names_the_program_of_a_harness_on_this_machine_and_an_added_harness_runs() {
    let Some(mut factory) = start_with_fake_agent("harness-program") else {
        return;
    };
    factory.write("kilo.json", KILO);
    factory.ok(&["harness", "add", "kilo.json"]);

    factory.note("A name that is no harness and a place that holds no program are refused.");
    // the executor refuses it in the form of the engine
    let of_the_engine = factory.exits(1, &["harness", "show", "Kilo", "--json"]);
    assert!(
        of_the_engine.contains(r#""problems":[{"code":"unknown-harness","#),
        "{of_the_engine}"
    );
    assert_eq!(
        factory.exits(1, &["harness", "program", "Kilo", "/opt", "--json"]),
        of_the_engine
    );
    std::fs::create_dir_all(factory.path("codex/0.170.0")).unwrap();
    let missing = refused(
        &factory,
        &["harness", "program", "codex", "codex/0.170.0"],
        "program-missing",
    );
    let release = factory.path("codex/0.170.0").display().to_string();
    assert_eq!(
        missing,
        format!(
            "factory: refused (program-missing): {release} holds no codex\n  path: {release} holds no codex (program-missing)\n"
        )
    );
    refused(
        &factory,
        &["harness", "program", "kilo", "nowhere"],
        "program-missing",
    );
    let home = refused(
        &factory,
        &["harness", "program", "kilo", "home"],
        "program-missing",
    );
    assert!(
        home.contains("/home is the home directory or a directory above it\n"),
        "{home}"
    );

    factory.note("The owner names the release directory of Codex by a relative path; the executor keeps it made absolute.");
    factory.write("codex/0.170.0/codex", "");
    assert_eq!(
        factory.ok(&["harness", "program", "codex", "codex/0.170.0"]),
        format!("set the program of codex to {release}\n")
    );
    assert_eq!(
        read(&factory.path("state/factory/harness-programs/codex")),
        format!("{release}\n")
    );
    factory.note("The views of a harness show the location also while no executor runs.");
    factory.kill("factory-executor");
    let show = factory.ok(&["harness", "show", "codex"]);
    assert!(
        show.contains(&format!("state: ready\nprogram: {release}\n")),
        "{show}"
    );
    let json: Value =
        serde_json::from_str(&factory.ok(&["harness", "show", "codex", "--json"])).unwrap();
    assert_eq!(json["ok"]["program"], release.as_str());
    assert!(
        factory
            .ok(&["harness", "show", "opencode"])
            .contains("program: none named on this machine\n")
    );
    let json: Value = serde_json::from_str(&factory.ok(&["harness", "list", "--json"])).unwrap();
    let listed = |harness: &str| {
        let views = json["ok"]["harnesses"].as_array().unwrap();
        let view = views.iter().find(|view| view["harness"] == harness);
        view.unwrap()["program"].clone()
    };
    assert_eq!(listed("codex"), release.as_str());
    assert_eq!(listed("opencode"), Value::Null);
    factory.start_again("factory-executor");

    factory.note("The owner adds the fake ACP agent, names the directory that holds it, and a work runs on it.");
    factory.write("fake.json", FAKE);
    factory.ok(&["harness", "add", "fake.json"]);
    let agent = format!("{FAKE_AGENT}/agent");
    let wrong = refused(
        &factory,
        &["harness", "program", "fake", &agent],
        "program-missing",
    );
    assert!(wrong.contains("is no directory"), "{wrong}");
    factory.ok(&["harness", "program", "fake", FAKE_AGENT]);
    let asked = factory.exits(
        10,
        &[
            "work",
            "file",
            "bookshop",
            "--flow",
            "note",
            "--harness",
            "fake",
            "--read-only",
            "api",
            "--wait",
            "Write it down.",
        ],
    );
    assert!(asked.contains("hello.txt or hi.txt?"), "{asked}");
    let home = read(&factory.path("state/factory/works/w1/folder/home.json"));
    let home: Value = serde_json::from_str(home.lines().next().unwrap()).unwrap();
    assert_eq!(home["path"], "/usr/local/bin:/usr/bin:/bin");
}

#[test]
fn a_work_on_a_harness_with_no_program_named_waits_with_no_session_and_walks_on_once_it_is_named() {
    let Some(factory) = start_with_fake_agent("harness-unnamed") else {
        return;
    };
    factory.write("fake.json", FAKE);
    factory.ok(&["harness", "add", "fake.json"]);

    factory.note(
        "The owner files a work on the fake agent and has not named its program on this machine.",
    );
    let waiting = factory.exits(12, &filing("fake"));
    assert!(
        waiting.contains(
            "status: waiting for an executor at Write: no location of the program of fake is named on this machine: name it with `factory harness program fake <path>`\nrounds used: "
        ),
        "{waiting}"
    );
    let harness = factory.ok(&["harness", "show", "fake"]);
    assert!(harness.contains("sessions: 0 of 3\n"), "{harness}");
    let events = || read(&factory.path("data/factory/workspace/events.jsonl"));
    assert!(!events().contains("session-started"), "{}", events());

    factory.note(
        "A location written by hand names the whole home directory, and the work goes on waiting.",
    );
    let home = factory.path("home").display().to_string();
    std::fs::create_dir(factory.path("state/factory/harness-programs")).unwrap();
    factory.write("state/factory/harness-programs/fake", &format!("{home}\n"));
    show_until(
        &factory,
        &format!(
            "status: waiting for an executor at Write: the program of fake: {home} is the home directory or a directory above it\nrounds used: "
        ),
    );
    assert!(!events().contains("session-started"), "{}", events());

    factory.note("The owner names the program, and the work walks on with no other command.");
    factory.ok(&["harness", "program", "fake", FAKE_AGENT]);
    let show = show_until(
        &factory,
        "status: waiting for the owner's answer at Write\n",
    );
    assert!(show.contains("; session fast, first, "), "{show}");
    assert_eq!(events().matches("session-started").count(), 1, "{show}");
}

#[test]
fn a_harness_whose_login_is_missing_is_held_with_no_session_and_its_work_starts_after_the_resume() {
    let Some(factory) = start_with_fake_agent("harness-no-login") else {
        return;
    };
    factory.write("fake.json", FAKE);
    factory.ok(&["harness", "add", "fake.json"]);
    factory.ok(&["harness", "program", "fake", FAKE_AGENT]);
    let login = factory.path("home/login/auth.json");
    std::fs::remove_file(&login).unwrap();

    factory.note("The owner files a work on the fake agent, whose login is not on this machine.");
    let waiting = factory.exits(12, &filing("fake"));
    let reason = format!(
        "Fake has no login at {} on this machine: log in with Fake itself",
        login.display()
    );
    let waits =
        format!("status: waiting for fake to be resumed at Write: {reason}\nrounds used: 0 of 1\n");
    assert!(waiting.contains(&waits), "{waiting}");
    assert!(!waiting.contains("\nsession: "), "{waiting}");
    assert!(waiting.ends_with("\nhistory:\n"), "{waiting}");
    let events = || read(&factory.path("data/factory/workspace/events.jsonl"));
    assert!(!events().contains("session-started"), "{}", events());
    let folder = factory.path("state/factory/works/w1/folder");
    assert!(!folder.exists(), "the agent was started");
    let held = format!("harness fake: held: {reason}\n    factory harness resume fake\n");
    assert_eq!(factory.ok(&["pending"]), held);

    factory.note("The owner logs in and resumes the harness, and the work walks on.");
    factory.write("home/login/auth.json", "{}");
    factory.ok(&["harness", "resume", "fake"]);
    let show = show_until(
        &factory,
        "status: waiting for the owner's answer at Write\n",
    );
    assert!(show.contains("; session fast, first, "), "{show}");
    assert_eq!(events().matches("session-started").count(), 1, "{show}");
}

#[test]
fn a_work_on_a_harness_with_no_program_named_runs_on_the_harness_the_owner_puts_it_on() {
    let Some(factory) = start_with_fake_agent("harness-changed") else {
        return;
    };
    factory.write("fake.json", FAKE);
    factory.ok(&["harness", "add", "fake.json"]);
    factory.write(
        "scenes/1.sh",
        r#"printf '{"verdict":"passed"}' > "$result""#,
    );

    factory.note("The owner files a work on the fake agent, whose program is not named on this machine, and puts it on the stand-in harness.");
    let waiting = factory.exits(12, &filing("fake"));
    assert!(
        waiting.contains("status: waiting for an executor at Write: "),
        "{waiting}"
    );
    factory.ok(&["work", "harness", "w1", "stand-in"]);
    let show = show_until(&factory, "status: ended\n");
    assert!(
        show.contains(
            "history:\n  owner: changed the harness at Write to stand-in\n  Write visit 1: passed; session fast, first, "
        ),
        "{show}"
    );
}

#[test]
fn an_added_harness_with_no_place_for_skills_finds_its_skill_where_the_first_message_names_it() {
    let Some(factory) = start_with_fake_agent("harness-skills") else {
        return;
    };
    factory.write("fake.json", FAKE);
    factory.ok(&["harness", "add", "fake.json"]);
    factory.ok(&["harness", "program", "fake", FAKE_AGENT]);
    factory.add_skills(&["write"]);
    factory.write(
        "skilled.flow",
        "flow skilled\nrounds 1\nsession Write class=fast skill=write\n",
    );
    factory.ok(&["flow", "add", "skilled.flow"]);

    factory.note("The configuration of the fake agent names no place for skills, so the first message names the path of the skill.");
    factory.exits(
        10,
        &[
            "work",
            "file",
            "bookshop",
            "--flow",
            "skilled",
            "--harness",
            "fake",
            "--read-only",
            "api",
            "--wait",
            "Write it down.",
        ],
    );
    let message = read(&factory.path("state/factory/works/w1/session/first-message.md"));
    assert!(
        message.contains("Read the skill at /factory/skills/write/SKILL.md before you start"),
        "{message}"
    );
    let home = read(&factory.path("state/factory/works/w1/folder/home.json"));
    let home: Value = serde_json::from_str(home.lines().next().unwrap()).unwrap();
    assert_eq!(
        home["skills"],
        serde_json::json!(["/factory/skills/write/SKILL.md"])
    );
}

// the harness, `fake` or `codex`, is the script
fn start_with_script(name: &str, harness: &str, script: &str) -> Option<Factory> {
    let factory = start_with_fake_agent(&format!("{harness}-{name}"))?;
    for file in ["agent", "codex"] {
        program(&factory, file, script);
    }
    factory.write("fake.json", FAKE);
    factory.ok(&["harness", "add", "fake.json"]);
    log_in_to_codex(&factory);
    factory.ok(&["harness", "program", harness, "bin"]);
    Some(factory)
}

// Codex takes its login through a link into a directory that holds nothing else
fn log_in_to_codex(factory: &Factory) {
    std::fs::create_dir(factory.path("home/.codex")).unwrap();
    let link = factory.path("home/.codex/auth.json");
    std::os::unix::fs::symlink("../login/auth.json", link).unwrap();
}

// A work whose session waits for the answer of its harness to the start. The harness refuses it once `go` is there, and
// ends by itself a second after its input closed.
fn start_with_a_held_start(name: &str, harness: &str) -> Option<Factory> {
    let factory = start_with_script(
        name,
        harness,
        r#"(for i in $(seq 600); do [ -e go ] && break; sleep 0.05; done
echo '{"jsonrpc":"2.0","id":1,"error":{"code":-32603,"message":"no"}}') &
while read -r _; do :; done
sleep 1"#,
    )?;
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
        "Write it down.",
    ]);
    let started = (0..500).any(|_| {
        thread::sleep(Duration::from_millis(20));
        factory.path("state/factory/works/w1/folder/ran").exists()
    });
    assert!(started, "{}", factory.ok(&["work", "show", "w1"]));
    Some(factory)
}

#[test]
fn a_work_ends_at_once_while_its_harness_has_not_answered_its_start() {
    for harness in ["fake", "codex"] {
        let Some(factory) = start_with_a_held_start("held-start", harness) else {
            return;
        };
        factory.note("The owner ends the work before its harness answered.");
        let ending = Instant::now();
        let ended = factory.exits(0, &["work", "end", "--wait", "w1"]);
        assert!(!ended.contains("cleanup left"), "{ended}");
        assert!(!factory.path("state/factory/works/w1").exists());
        // the harness would answer after 30 s, and the executor waits 60 s for an answer
        let took = ending.elapsed();
        assert!(took < Duration::from_secs(20), "{harness} took {took:?}");
    }
}

#[test]
fn an_interrupt_asks_a_harness_that_has_not_answered_its_start_to_end() {
    for harness in ["fake", "codex"] {
        let Some(factory) = start_with_a_held_start("held-interrupt", harness) else {
            return;
        };
        let begun = Instant::now();
        assert_eq!(
            factory.ok(&["engine", "interrupt"]),
            "ended the session of w1 at Write\n"
        );
        // the executor would wait 60 s for the answer, and a harness that is not asked is gone at once
        let took = begun.elapsed();
        let asked = Duration::from_secs(1)..Duration::from_secs(10);
        assert!(asked.contains(&took), "{harness} took {took:?}");
        show_until(
            &factory,
            "a session did not finish: the owner interrupted the session; session fast, first, ",
        );
    }
}

#[test]
fn a_harness_that_refuses_its_start_and_cannot_be_confirmed_as_ended_ends_the_executor() {
    // side by side, since the executor looks for the end of each session for 5 seconds
    thread::scope(|scope| {
        for harness in ["fake", "codex"] {
            scope.spawn(move || a_refused_start_that_cannot_be_confirmed_as_ended(harness));
        }
    });
}

fn a_refused_start_that_cannot_be_confirmed_as_ended(harness: &str) {
    let Some(mut factory) = start_with_a_held_start("unconfirmed", harness) else {
        return;
    };
    if !hold_session(&factory, "w1") {
        return;
    }

    factory.note("The harness refuses its start, and a process of its session cannot go away.");
    factory.write("state/factory/works/w1/folder/go", "");
    // the refusal is read before the end, which spares the session the 10 seconds it has to end by itself
    thread::sleep(Duration::from_millis(500));
    let ended = factory.exits(0, &["work", "end", "--wait", "w1"]);
    assert!(
        ended.contains("cleanup left: the files of the work stayed on the executor"),
        "{harness}: {ended}"
    );
    let log = read(&factory.path("factory-executor.log"));
    assert!(
        log.contains("factory-executor: an execution could not be confirmed as ended; the executor takes no more work: work w1: the session: unresolved execution: processes of pid namespace "),
        "{log}"
    );
    assert_eq!(factory.kill("factory-executor"), Some(10));
}

#[test]
fn a_mediator_lost_before_the_harness_answers_its_start_starts_the_step_fresh() {
    let Some(factory) = start_with_a_held_start("lost-mediator", "fake") else {
        return;
    };
    factory.note("The network mediator of the session is killed before the harness answered.");
    let mediator = mediator_of(&factory.root).unwrap().to_string();
    let killed = Command::new("kill").args(["-KILL", &mediator]).status();
    assert!(killed.unwrap().success());
    show_until(
        &factory,
        "a session did not finish: the network mediator of the session was lost, so the session was ended; session fast, first, ",
    );
    show_until(&factory, "session: Write visit 1, fast, fresh start, ");
    // an executor killed while it launches the fresh session would leave a process behind
    factory.exits(0, &["work", "end", "--wait", "w1"]);
}

#[test]
fn a_harness_that_exits_during_its_start_starts_fresh_and_one_killed_then_stops_the_work() {
    // Codex is asked for its account before its thread
    let account = r#"grep -q '"id":2'
echo '{"id":2,"result":{"account":{}}}'"#;
    for (harness, title, before, id, asked) in [
        ("fake", "Fake", "", "2", "the session"),
        ("codex", "Codex", account, "3", "the thread"),
    ] {
        // every session tells its version and reads the request; then the first exits, the second refuses the
        // request behind much other output and exits at once, and the third is killed
        let script = r#"read -r request
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentInfo":{"version":"9.9.9"},"userAgent":"fake/9.9.9"}}'
BEFORE
grep -q '"id":ID'
[ -e steps/exited ] || { touch steps/exited; exit 3; }
if [ ! -e steps/refused ]; then
  touch steps/refused
  yes '{}' | head -n 2000
  echo '{"jsonrpc":"2.0","id":ID,"error":{"code":-32603,"message":"no\u001b"}}'
  exit 1
fi
printf 'out of memory' >&2
kill -KILL $$"#;
        let script = script.replace("BEFORE", before).replace("ID", id);
        let Some(factory) = start_with_script("dead-start", harness, &script) else {
            return;
        };
        let stopped = factory.exits(11, &filing(harness));
        assert!(
            stopped.contains(
                "status: stopped at Write: the session ended with no known reason: SIGKILL: out of memory\ntakes: retry, back, end\n"
            ),
            "{stopped}"
        );
        let ended = [
            format!(
                "cannot start {title}: {title} ended before it answered {asked}: exit status 3; session fast, first, "
            ),
            format!(
                "cannot start {title}: {title} refused {asked}: no\\u{{1b}}; session fast, fresh start, "
            ),
            "SIGKILL: out of memory; session fast, fresh start, ".into(),
        ];
        assert_eq!(stopped.matches("did not finish").count(), 3, "{stopped}");
        for end in ended {
            let end = format!("  Write visit 1: a session did not finish: {end}");
            assert!(stopped.contains(&end), "{end} in {stopped}");
        }
        let show = factory.ok(&["work", "show", "w1", "--json"]);
        let show: Value = serde_json::from_str(&show).unwrap();
        let first = &show["ok"]["history"][0]["session"];
        assert_eq!(
            first["harness_version"], "9.9.9",
            "the usage comes with the report of a start that failed: {show}"
        );
    }
}

#[test]
fn a_harness_that_refuses_its_login_at_its_start_is_held_after_that_one_session() {
    for (harness, title, said) in [
        ("fake", "Fake", "no"),
        ("codex", "Codex", "Codex refused to read its account: no"),
    ] {
        // the second request is `session/new` or `account/read`
        let script = r#"read -r request
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentInfo":{"version":"9.9.9"},"userAgent":"fake/9.9.9"}}'
grep -q '"id":2'
echo '{"jsonrpc":"2.0","id":2,"error":{"code":-32000,"message":"no"}}'
cat > /dev/null"#;
        let Some(factory) = start_with_script("login-start", harness, script) else {
            return;
        };
        let waiting = factory.exits(12, &filing(harness));
        let reason = format!(
            "{title} has no working login on this machine: {said}; log in with {title} itself"
        );
        for told in [
            format!("status: waiting for {harness} to be resumed at Write: {reason}\n"),
            format!("  Write visit 1: a session did not finish: {reason}; session fast, first, "),
        ] {
            assert!(waiting.contains(&told), "{told} in {waiting}");
        }
        assert_eq!(waiting.matches("did not finish").count(), 1, "{waiting}");
        let show = factory.ok(&["work", "show", "w1", "--json"]);
        let show: Value = serde_json::from_str(&show).unwrap();
        let session = &show["ok"]["history"][0]["session"];
        assert_eq!(session["harness_version"], "9.9.9", "{show}");
    }
}

#[test]
fn a_model_the_harness_does_not_take_stops_the_work_after_two_fresh_starts() {
    let Some(factory) = start_with_fake_agent("harness-refused-model") else {
        return;
    };
    let models = r#""models": {"strong": {"model": "x/sol"}, "standard": {"model": "x/terra"}, "fast": {"model": "x/refused"}}, "login""#;
    factory.write("fake.json", &FAKE.replace("\"login\"", models));
    factory.ok(&["harness", "add", "fake.json"]);
    factory.ok(&["harness", "program", "fake", FAKE_AGENT]);

    factory.note("The class of the step names a model that the fake agent does not take.");
    let stopped = factory.exits(11, &filing("fake"));
    let refused = "cannot start Fake: Fake did not take the model x/refused";
    assert!(
        stopped.contains(&format!(
            "status: stopped at Write: the step did not finish after 2 fresh starts: {refused}\ntakes: retry, back, end\n"
        )),
        "{stopped}"
    );
    let sessions: Vec<&str> = stopped
        .lines()
        .filter_map(|line| line.strip_prefix("  Write visit 1: a session did not finish: "))
        .collect();
    let reasons = ["first", "fresh start", "fresh start"];
    assert_eq!(sessions.len(), reasons.len(), "{stopped}");
    for (session, reason) in sessions.iter().zip(reasons) {
        // no session ran on the model, so none names it
        let refused = format!("{refused}; session fast, {reason}, ");
        assert!(session.starts_with(&refused), "{stopped}");
    }
    let harness = factory.ok(&["harness", "show", "fake"]);
    assert!(
        harness.contains("versions: run against 0.4.2, installed 0.4.2\n"),
        "what the sessions told of the harness came with their reports: {harness}"
    );
    let pending = factory.ok(&["pending"]);
    for command in ["retry", "back", "end"] {
        let command = format!("factory work {command} w1");
        assert!(pending.contains(&command), "{command} in {pending}");
    }

    factory.note("The owner sets another model for the class and answers `retry`.");
    factory.ok(&["harness", "class", "fake", "fast", "x/luna"]);
    let asked = factory.exits(10, &["work", "retry", "--wait", "w1"]);
    assert!(
        asked.contains("; session fast x/luna, owner command, "),
        "{asked}"
    );
}

// what the fake harness was asked with the method in the sessions of the work, in order
fn requests_of(factory: &Factory, work: &str, method: &str) -> Vec<Value> {
    let requests = format!("state/factory/works/{work}/folder/requests.jsonl");
    read(&factory.path(&requests))
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|request| request["method"] == method)
        .map(|request| request["params"].clone())
        .collect()
}

#[test]
fn a_class_the_owner_sets_while_the_machine_prepares_a_session_holds_for_that_session() {
    let Some(factory) = start_with_fake_agent("harness-class-preparing") else {
        return;
    };
    factory.write("fake.json", FAKE);
    factory.ok(&["harness", "add", "fake.json"]);
    factory.ok(&["harness", "program", "fake", FAKE_AGENT]);
    // the install of a toolchain holds the preparation until the test lets it go
    program(
        &factory,
        "mise",
        r#"touch scenes/installing
for i in $(seq 600); do [ -e scenes/go ] && break; sleep 0.05; done
mkdir -p "$MISE_DATA_DIR/installs/fake/1.0/bin""#,
    );
    factory.ok(&["project", "toolchains", "bookshop", "fake@1.0"]);

    factory.note("The owner sets a model and an effort while the machine prepares the first session of a work.");
    let work = factory.begin(&filing("fake"));
    wait_for_file(&factory, "installing");
    factory.ok(&[
        "harness", "class", "fake", "fast", "x/luna", "--effort", "low",
    ]);
    factory.write("scenes/go", "");
    let asked = work.finish(&factory).stdout;
    assert!(
        asked.contains("; session fast x/luna low, first, "),
        "{asked}"
    );
    let set = requests_of(&factory, "w1", "session/set_config_option");
    let set: Vec<&Value> = set.iter().map(|option| &option["value"]).collect();
    assert_eq!(set, ["x/luna", "low"]);
}

#[test]
fn claude_code_and_codex_start_on_the_model_and_the_effort_the_owner_set() {
    let Some(factory) = start_with_fake_agent("harness-class-launch") else {
        return;
    };
    let set = |harness: &str, model: &str, effort: &str| {
        let entry = [harness, "fast", model, "--effort", effort];
        factory.ok(&[&["harness", "class"], &entry[..]].concat());
    };

    // the script keeps its arguments in the file `ran`, and its end stops the work
    program(&factory, "claude", "kill -KILL $$");
    std::fs::create_dir(factory.path("home/.claude")).unwrap();
    factory.write("home/.claude/.credentials.json", "{}");
    factory.ok(&["harness", "program", "claude-code", "bin/claude"]);
    set("claude-code", "claude-opus-5-5", "max");
    factory.exits(11, &filing("claude-code"));
    let ran = read(&factory.path("state/factory/works/w1/folder/ran"));
    assert!(ran.contains(" --model claude-opus-5-5 "), "{ran}");
    assert!(ran.contains(" --effort max -- "), "{ran}");

    log_in_to_codex(&factory);
    factory.write("home/login/auth.json", r#"{"tokens": {}}"#);
    factory.ok(&["harness", "program", "codex", FAKE_CODEX]);
    set("codex", "gpt-6.2-sol", "ultra");
    factory.exits(10, &filing("codex"));
    let started = requests_of(&factory, "w2", "thread/start");
    assert_eq!(started[0]["model"], "gpt-6.2-sol");
    let config = serde_json::json!({ "model_reasoning_effort": "ultra" });
    assert_eq!(started[0]["config"], config);

    factory.note("An effort that the model does not take stops the work, and the reason names those it takes.");
    set("codex", "gpt-6-luna", "ultra");
    let stopped = factory.exits(11, &filing("codex"));
    let refused = "cannot start Codex: Codex did not take the effort ultra: gpt-6-luna takes low, medium, high";
    assert!(
        stopped.contains(&format!(" after 2 fresh starts: {refused}\ntakes: ")),
        "{stopped}"
    );
}

#[test]
fn the_reason_of_a_killed_harness_ends_with_the_last_words_of_its_log_escaped() {
    let Some(factory) = start_with_fake_agent("harness-killed") else {
        return;
    };
    factory.write("fake.json", FAKE);
    factory.ok(&["harness", "add", "fake.json"]);
    factory.ok(&["harness", "program", "fake", FAKE_AGENT]);

    factory.note("The fake agent writes its last words to its error output and is killed.");
    let stopped = factory.exits(
        11,
        &[
            "work",
            "file",
            "bookshop",
            "--flow",
            "note",
            "--harness",
            "fake",
            "--read-only",
            "api",
            "--wait",
            "Be killed.",
        ],
    );
    assert!(
        stopped.contains(
            "status: stopped at Write: the session ended with no known reason: SIGKILL: out of memory\\u{a}\\u{1b}[31mgiving up\ntakes: retry, back, end\n"
        ),
        "{stopped}"
    );
}

#[test]
fn a_work_waits_for_the_limit_its_configuration_names_and_any_other_error_stands_in_the_reason() {
    let Some(factory) = start_with_fake_agent("harness-limit") else {
        return;
    };
    let named = r#""limit_errors": ["provider.quota"], "login""#;
    factory.write("fake.json", &FAKE.replace(r#""login""#, named));
    factory.write("plain.json", &FAKE.replace(r#""fake""#, r#""plain""#));
    for harness in ["fake", "plain"] {
        factory.ok(&["harness", "add", &format!("{harness}.json")]);
        factory.ok(&["harness", "program", harness, FAKE_AGENT]);
    }
    let fail_on = |harness, request| {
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
            request,
        ]);
    };

    factory.note("Every prompt of a session ends in the error that its harness gives at a spent limit, and the configuration names it.");
    fail_on("fake", "Fail with provider.quota");
    let show = show_until(
        &factory,
        "status: waiting for the limit of fake to pass at Write\n",
    );
    let cut = "  Write visit 1: a session did not finish: Fake has reached its usage limit: Internal error: The usage limit has been reached\\u{1b}; session fast, first, ";
    assert_eq!(show.matches(cut).count(), 1, "{show}");
    assert!(!show.contains("fresh start"), "{show}");
    let requests = read(&factory.path("state/factory/works/w1/folder/requests.jsonl"));
    assert_eq!(requests.matches("session/prompt").count(), 1, "{requests}");

    factory.note("A configuration that does not name it: the turn ended, and the owner reads what the harness said.");
    fail_on("plain", "Fail with provider.quota");
    fail_on("plain", "Fail with provider.quota and exit.");
    for (work, reason) in [
        (
            "w2",
            "the session ended its turn with no result file after the reminder",
        ),
        ("w3", "the session exited with status 0 and no result file"),
    ] {
        let stopped = show_work_until(&factory, work, "status: stopped at Write: ");
        let told = format!(
            "status: stopped at Write: the step did not finish after 2 fresh starts: {reason}: Internal error: The usage limit has been reached\\u{{1b}}\n"
        );
        assert!(stopped.contains(&told), "{stopped}");
    }
}

#[test]
fn a_harness_that_refuses_its_login_on_a_prompt_is_held_and_its_session_gets_no_reminder() {
    let Some(factory) = start_with_fake_agent("harness-login") else {
        return;
    };
    factory.write("fake.json", FAKE);
    factory.ok(&["harness", "add", "fake.json"]);
    factory.ok(&["harness", "program", "fake", FAKE_AGENT]);

    factory.note("The first prompt of the session ends in the error that ACP gives to a login.");
    let mut failing = filing("fake");
    failing[10] = "Fail with auth_required";
    let waiting = factory.exits(12, &failing);
    let reason = "Fake has no working login on this machine: Authentication required; log in with Fake itself";
    for told in [
        format!("status: waiting for fake to be resumed at Write: {reason}\nrounds used: 0 of 1\n"),
        format!("  Write visit 1: a session did not finish: {reason}; session fast, first, "),
    ] {
        assert!(waiting.contains(&told), "{told} in {waiting}");
    }
    assert_eq!(waiting.matches("did not finish").count(), 1, "{waiting}");
    assert_eq!(requests_of(&factory, "w1", "session/prompt").len(), 1);
    let start = &requests_of(&factory, "w1", "initialize")[0];
    assert_eq!(start["clientCapabilities"]["_meta"], Value::Null);
    let harness = factory.ok(&["harness", "show", "fake"]);
    assert!(
        harness.contains("versions: run against 0.4.2, installed 0.4.2\n"),
        "what the session told of the harness came with its report: {harness}"
    );
    let held = format!("harness fake: held: {reason}\n    factory harness resume fake\n");
    assert_eq!(factory.ok(&["pending"]), held);
}

#[test]
fn a_session_that_waits_for_its_subagents_is_reminded_only_once_they_have_ended() {
    let Some(factory) = start_with_fake_agent("harness-subagents") else {
        return;
    };
    let news = r#""subagents": {"capability": "opencode/child-session-updates", "notification": "opencode/session/child_update"}, "versions""#;
    factory.write("fake.json", &FAKE.replace("\"versions\"", news));
    factory.ok(&["harness", "add", "fake.json"]);
    factory.ok(&["harness", "program", "fake", FAKE_AGENT]);
    let reminded = |work: &str| {
        let reminder = format!("{work} Write visit 1: reminded of the result file");
        read(&factory.path("factory-executor.log"))
            .matches(&reminder)
            .count()
    };
    // the work folder, which holds what the agent was asked, goes with the end of a work, so the consent keeps it
    factory.write(
        "approved.flow",
        "flow approved\nrounds 1\nsession Write class=fast\nconsent Approve back=Write\n",
    );
    factory.ok(&["flow", "add", "approved.flow"]);
    let mut request = filing("fake");
    request[4] = "approved";

    factory.note("The session ends two turns while a subagent runs and writes its result after the last one: nobody reminds it.");
    request[10] = "Start a subagent and wait for it.";
    let show = factory.exits(10, &request);
    assert!(show.contains("Write visit 1: passed"), "{show}");
    assert_eq!(reminded("w1"), 0);
    assert_eq!(requests_of(&factory, "w1", "session/prompt").len(), 3);

    factory.note("The session ends its turn with every subagent ended and no result file: it is reminded as before.");
    request[10] = "Start a subagent and forget the result file.";
    let show = factory.exits(10, &request);
    assert!(show.contains("Write visit 1: passed"), "{show}");
    assert_eq!(reminded("w2"), 1);
    let prompts = requests_of(&factory, "w2", "session/prompt");
    assert_eq!(prompts.len(), 4);
    let last = prompts[3]["prompt"][0]["text"].as_str().unwrap();
    assert!(
        last.starts_with("Your turn ended and the result file is missing."),
        "{last}"
    );
}

#[test]
fn a_work_on_codex_or_claude_code_waits_until_the_reset_of_the_limit_that_cut_its_session() {
    let Some(factory) = start_with_script("limit", "codex", "") else {
        return;
    };
    // the fake app-server of the executor's tests, which renews its login
    let fake = concat!(env!("CARGO_MANIFEST_DIR"), "/../executor/tests/fake-codex");
    factory.write("home/login/auth.json", r#"{"tokens": {}}"#);
    factory.ok(&["harness", "program", "codex", fake]);
    let resets_at = seconds_ahead(3 * 86_400);
    // a script stands in for Claude Code and writes the entry of a spent limit into its transcript
    let script = r#"mkdir -p "$HOME/.claude/projects/-factory-folder"
cat > "$HOME/.claude/projects/-factory-folder/$2.jsonl" << 'END'
{"type":"assistant","error":"rate_limit","apiError":"usage_limit_reached","apiErrorParams":{"rate_limit_info":{"resetsAt":RESET}},"message":{"model":"<synthetic>","content":[{"type":"text","text":"You've hit your weekly limit · resets 1am (Europe/Warsaw)"}]}}
END"#;
    let script = script.replace("RESET", &resets_at.to_string());
    program(&factory, "claude", &script);
    std::fs::create_dir(factory.path("home/.claude")).unwrap();
    factory.write("home/.claude/.credentials.json", "{}");
    factory.ok(&["harness", "program", "claude-code", "bin/claude"]);

    for (work, harness, cut) in [
        (
            "w1",
            "codex",
            "Codex has reached its usage limit: You've hit your usage limit.",
        ),
        (
            "w2",
            "claude-code",
            "Claude Code has reached its usage limit: You've hit your weekly limit · resets 1am (Europe/Warsaw)",
        ),
    ] {
        factory.note(&format!("The limit of {harness} is spent."));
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
            &format!("Fail with usageLimitExceeded until {resets_at}"),
        ]);
        let waits = format!(
            "status: waiting for the limit of {harness} to pass at Write, resets {}\n",
            utc(resets_at)
        );
        let show = show_work_until(&factory, work, &waits);
        let cut = format!("  Write visit 1: a session did not finish: {cut}; session fast");
        assert_eq!(show.matches(&cut).count(), 1, "{show}");
        assert!(!show.contains("fresh start"), "{show}");
    }
    let log = read(&factory.path("factory-executor.log"));
    assert!(!log.contains("reminded"), "{log}");
}

#[test]
fn a_session_on_codex_or_claude_code_shows_its_running_total_while_its_turn_goes_on() {
    let Some(factory) = start_with_script("running-total", "codex", "") else {
        return;
    };
    // the fake app-server of the executor's tests, which renews its login
    factory.write("home/login/auth.json", r#"{"tokens": {}}"#);
    factory.ok(&["harness", "program", "codex", FAKE_CODEX]);
    // a script stands in for Claude Code
    let script = r#"mkdir -p "$HOME/.claude/projects/-factory-folder"
echo '{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":900}}}' > "$HOME/.claude/projects/-factory-folder/$2.jsonl"
sleep 60"#;
    program(&factory, "claude", script);
    std::fs::create_dir(factory.path("home/.claude")).unwrap();
    factory.write("home/.claude/.credentials.json", "{}");
    factory.ok(&["harness", "program", "claude-code", "bin/claude"]);

    factory
        .note("Neither session ends its turn, and the owner reads how many tokens each has used.");
    for harness in ["codex", "claude-code"] {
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
            "Work on.",
        ]);
    }
    // no total goes out sooner
    thread::sleep(Duration::from_secs(10));
    show_work_until(&factory, "w1", " s, 700 tokens so far\n");
    show_work_until(&factory, "w2", " s, 900 tokens so far\n");
    let log = read(&factory.path("factory-executor.log"));
    assert!(!log.contains("running total"), "{log}");
}

#[test]
fn sessions_on_claude_code_meet_at_the_lock_of_their_login_and_a_lost_executor_leaves_none_there() {
    let Some(mut factory) = start_with_fake_agent("claude-login-lock") else {
        return;
    };
    // a script stands in for Claude Code: it takes the lock of the login or meets that of another, and works on
    let script = r#"cd "${CLAUDE_SECURESTORAGE_CONFIG_DIR:-$HOME/.claude}"
mkdir .oauth_refresh.lock && lock=taken || lock=met
echo $lock >> /factory/folder/steps/lock
sleep 60"#;
    program(&factory, "claude", script);
    std::fs::create_dir(factory.path("home/.claude")).unwrap();
    factory.write("home/.claude/.credentials.json", "{}");
    factory.ok(&["harness", "program", "claude-code", "bin/claude"]);
    // what the session of the work told of the lock, the first or the one after it
    let told = |factory: &Factory, work: &str, session: usize| {
        let file = factory.path(&format!("state/factory/works/{work}/folder/steps/lock"));
        for _ in 0..500 {
            thread::sleep(Duration::from_millis(20));
            let told = std::fs::read_to_string(&file).unwrap_or_default();
            if let Some(lock) = told.lines().nth(session) {
                return lock.to_string();
            }
        }
        panic!("session {session} of {work} never told of the lock");
    };

    factory.note("The sessions of two works run at once, and the first holds the lock.");
    for (work, lock) in [("w1", "taken"), ("w2", "met")] {
        factory.ok(&[
            "work",
            "file",
            "bookshop",
            "--flow",
            "note",
            "--harness",
            "claude-code",
            "--read-only",
            "api",
            "Write it down.",
        ]);
        assert_eq!(told(&factory, work, 0), lock);
    }

    factory.note("The executor is lost with both sessions, and both works start fresh.");
    factory.kill("factory-executor");
    factory.start_again("factory-executor");
    let mut fresh = ["w1", "w2"].map(|work| told(&factory, work, 1));
    fresh.sort();
    assert_eq!(fresh, ["met", "taken"]);
}

#[test]
fn a_session_refused_on_a_login_that_was_replaced_outside_it_starts_fresh_and_holds_nothing() {
    let Some(factory) = start_with_fake_agent("claude-login-replaced") else {
        return;
    };
    // a script stands in for Claude Code: once `go` is there it is refused on the first login and sits at its prompt
    // until a key stops it, and on another login it does its work
    let script = r#"if [ "$(cat "$HOME/.claude/.credentials.json")" = first ]; then
  touch steps/began
  for i in $(seq 600); do [ -e go ] && break; sleep 0.05; done
  mkdir -p "$HOME/.claude/projects/-factory-folder"
  echo '{"type":"assistant","error":"authentication_failed","isApiErrorMessage":true,"message":{"model":"<synthetic>","content":[{"type":"text","text":"Login expired · Please run /login"}]}}' > "$HOME/.claude/projects/-factory-folder/$2.jsonl"
  stty raw
  head -c 1 > /dev/null
else
  printf '{"verdict":"passed"}' > /factory/result/result.json
fi"#;
    program(&factory, "claude", script);
    std::fs::create_dir(factory.path("home/.claude")).unwrap();
    let login = factory.path("home/.claude/.credentials.json");
    std::fs::write(&login, "first").unwrap();
    factory.ok(&["harness", "program", "claude-code", "bin/claude"]);

    factory.note("The Claude Code of the owner renews the login while a session runs on it: a staged file, renamed over the login.");
    let work = factory.begin(&filing("claude-code"));
    let folder = factory.path("state/factory/works/w1/folder");
    let began = (0..500).any(|_| {
        thread::sleep(Duration::from_millis(20));
        folder.join("steps/began").exists()
    });
    assert!(began, "{}", factory.ok(&["work", "show", "w1"]));
    factory.write("home/.claude/staged", "renewed");
    std::fs::rename(factory.path("home/.claude/staged"), login).unwrap();
    std::fs::write(folder.join("go"), "").unwrap();

    let ended = work.finish(&factory);
    assert_eq!(ended.status, 0, "{}{}", ended.stdout, ended.stderr);
    for told in [
        "  Write visit 1: a session did not finish: the login of the harness on this machine was replaced while the session ran, and the one it began with was refused; session fast, first, ",
        "  Write visit 1: passed (steps/began); session fast, fresh start, ",
    ] {
        assert!(ended.stdout.contains(told), "{told} in {}", ended.stdout);
    }
    assert_eq!(factory.ok(&["pending"]), "nothing waits for the owner\n");
}

#[test]
fn the_screen_of_a_killed_claude_code_reaches_neither_the_owner_nor_the_store() {
    let Some(factory) = start_with_fake_agent("harness-killed-screen") else {
        return;
    };
    // a script stands in for Claude Code
    factory.write(
        "claude",
        "#!/usr/bin/env bash\nprintf 'DATABASE_PASSWORD=hunter2'\nkill -KILL $$\n",
    );
    let executable = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(factory.path("claude"), executable).unwrap();
    std::fs::create_dir_all(factory.path("home/.claude")).unwrap();
    factory.write("home/.claude/.credentials.json", "{}");
    factory.ok(&["harness", "program", "claude-code", "claude"]);

    factory.note("Claude Code is killed with a secret on its screen, which no reason quotes.");
    let stopped = factory.exits(
        11,
        &[
            "work",
            "file",
            "bookshop",
            "--flow",
            "note",
            "--harness",
            "claude-code",
            "--read-only",
            "api",
            "--wait",
            "Write it down.",
        ],
    );
    assert!(
        stopped.contains(
            "status: stopped at Write: the session ended with no known reason: SIGKILL\ntakes: retry, back, end\n"
        ),
        "{stopped}"
    );
    let store = factory.git("data/factory/workspace", &["log", "--all", "-p"]);
    assert!(!store.contains("hunter2"), "{store}");
}

#[test]
fn an_added_harness_gets_its_tools_installed_and_on_path() {
    if std::env::var_os("FACTORY_MISE").is_none_or(|value| value.is_empty()) {
        eprintln!(
            "skipped: FACTORY_MISE must be set; the executor downloads a harness tool with mise"
        );
        return;
    }
    let Some(factory) = start_with_fake_agent("harness-tools") else {
        return;
    };
    factory.write(
        "fake.json",
        &FAKE.replace("\"login\"", "\"tools\": [\"node@22.23.5\"], \"login\""),
    );
    factory.ok(&["harness", "add", "fake.json"]);
    factory.ok(&["harness", "program", "fake", FAKE_AGENT]);
    factory.exits(
        10,
        &[
            "work",
            "file",
            "bookshop",
            "--flow",
            "note",
            "--harness",
            "fake",
            "--read-only",
            "api",
            "--wait",
            "Write it down.",
        ],
    );
    let home = read(&factory.path("state/factory/works/w1/folder/home.json"));
    let home: Value = serde_json::from_str(home.lines().next().unwrap()).unwrap();
    assert_eq!(
        home["path"],
        "/factory/harness-tools/node/bin:/usr/local/bin:/usr/bin:/bin"
    );
    assert!(
        factory
            .path("state/factory/toolchains/installs/node/22.23.5/bin/node")
            .exists()
    );
}

#[test]
fn a_tool_of_a_harness_that_cannot_be_installed_stops_the_work_before_its_session() {
    let root = std::env::temp_dir().join(format!(
        "factory-harness-tool-missing-{}",
        std::process::id()
    ));
    let path = format!("{}:/usr/bin:/bin", root.join("bin").display());
    let Some(factory) = start_with_fake_agent_on("harness-tool-missing", &[("PATH", path)]) else {
        return;
    };
    // an install that fails may leave the directory of the version behind
    program(
        &factory,
        "mise",
        r#"mkdir -p "$MISE_DATA_DIR/installs/lens/9.9/bin"
[ -e scenes/mended ] || { echo 'mise ERROR no lens 9.9' >&2; exit 1; }"#,
    );
    let tools = FAKE.replace("\"login\"", "\"tools\": [\"lens@9.9\"], \"login\"");
    factory.write("fake.json", &tools);
    factory.ok(&["harness", "add", "fake.json"]);
    factory.ok(&["harness", "program", "fake", FAKE_AGENT]);

    factory.note("mise cannot install the tool that the harness needs, so no session starts.");
    let refused = "status: stopped at Write: the install of lens@9.9 failed: mise ERROR no lens 9.9\ntakes: retry, end\n";
    let stopped = factory.exits(11, &filing("fake"));
    assert!(stopped.contains(refused), "{stopped}");
    let stopped = factory.exits(11, &["work", "retry", "w1", "--wait"]);
    assert!(stopped.contains(refused), "{stopped}");
    assert!(!stopped.contains("did not finish"), "{stopped}");
    assert!(!factory.path("state/factory/works/w1/session").exists());

    factory.note("The tool can be installed now, and the work walks on in its first session.");
    factory.write("scenes/mended", "");
    let asked = factory.exits(10, &["work", "retry", "w1", "--wait"]);
    assert!(asked.contains("hello.txt or hi.txt?"), "{asked}");
    let ran = read(&factory.path("ran"));
    assert_eq!(ran.matches("mise install --yes lens@9.9\n").count(), 3);
}

#[test]
fn the_tools_of_a_harness_stand_on_path_after_the_toolchains() {
    let Some(factory) = start_with_fake_agent("harness-tools-order") else {
        return;
    };
    // made beforehand, so that mise is not asked; by name the tool of the harness would sort first
    for installed in ["of-the-project/1.0", "of-the-harness/2.0"] {
        let bin = format!("state/factory/toolchains/installs/{installed}/bin");
        std::fs::create_dir_all(factory.path(&bin)).unwrap();
    }
    factory.ok(&["project", "toolchains", "bookshop", "of-the-project@1.0"]);
    factory.write(
        "fake.json",
        &FAKE.replace(
            "\"login\"",
            "\"tools\": [\"of-the-harness@2.0\"], \"login\"",
        ),
    );
    factory.ok(&["harness", "add", "fake.json"]);
    factory.ok(&["harness", "program", "fake", FAKE_AGENT]);
    factory.exits(
        10,
        &[
            "work",
            "file",
            "bookshop",
            "--flow",
            "note",
            "--harness",
            "fake",
            "--read-only",
            "api",
            "--wait",
            "Write it down.",
        ],
    );
    let home = read(&factory.path("state/factory/works/w1/folder/home.json"));
    let home: Value = serde_json::from_str(home.lines().next().unwrap()).unwrap();
    assert_eq!(
        home["path"],
        "/factory/toolchains/of-the-project/bin:/factory/harness-tools/of-the-harness/bin:/usr/local/bin:/usr/bin:/bin"
    );
}
