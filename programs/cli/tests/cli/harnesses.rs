use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use contracts::{Request, Response};
use domain::{LimitWindow, StopReason, Usage};
use serde_json::Value;
use workflow::{StepEnd, StepOutcome};

use crate::executor::{hold_session, mediator_of, origin, program, show_until, show_work_until};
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
         \x20 fast      gemini-4-hydrogen, effort medium\n\
         \x20 standard  gemini-4-carbon, effort medium\n\
         \x20 strong    gemini-4-neon, effort high\n\
         versions: run against 1.5.23, installed unknown\n\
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

// the executor of the scenario runs with its own home, which holds the login of the fake agent
fn start_with_fake_agent(name: &str) -> Option<Factory> {
    // in the root the factory makes for the scenario, so it goes with it
    let home = std::env::temp_dir().join(format!("factory-{name}-{}/home", std::process::id()));
    let factory =
        Factory::start_processes_with(name, &[("HOME", home.display().to_string())], &[])?;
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
    let Some(factory) = start_with_fake_agent("harness-program") else {
        return;
    };
    factory.write("kilo.json", KILO);
    factory.ok(&["harness", "add", "kilo.json"]);

    factory.note("A name that is no harness and a place that holds no program are refused.");
    refused(
        &factory,
        &["harness", "program", "Kilo", "/opt"],
        "unknown-harness",
    );
    std::fs::create_dir_all(factory.path("codex/0.170.0")).unwrap();
    let missing = refused(
        &factory,
        &["harness", "program", "codex", "codex/0.170.0"],
        "program-missing",
    );
    let release = factory.path("codex/0.170.0").display().to_string();
    assert!(
        missing.contains(&format!("{release} holds no codex")),
        "{missing}"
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
    // Codex takes its login through a link into a directory that holds nothing else
    std::fs::create_dir(factory.path("home/.codex")).unwrap();
    let link = factory.path("home/.codex/auth.json");
    std::os::unix::fs::symlink("../login/auth.json", link).unwrap();
    factory.ok(&["harness", "program", harness, "bin"]);
    Some(factory)
}

// a work whose session waits for the answer of its harness to the start; the harness refuses it once `go` is there
fn start_with_a_held_start(name: &str, harness: &str) -> Option<Factory> {
    let factory = start_with_script(
        name,
        harness,
        r#"for i in $(seq 600); do [ -e go ] && break; sleep 0.05; done
echo '{"jsonrpc":"2.0","id":1,"error":{"code":-32603,"message":"no"}}'"#,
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
    for (harness, title, second) in [
        ("fake", "Fake", "the session"),
        ("codex", "Codex", "to read its account"),
    ] {
        // every session tells its version and reads the second request; then the first exits, the second refuses the
        // request behind much other output and exits at once, and the third is killed
        let script = r#"read -r request
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentInfo":{"version":"9.9.9"},"userAgent":"fake/9.9.9"}}'
grep -q '"id":2'
[ -e steps/exited ] || { touch steps/exited; exit 3; }
if [ ! -e steps/refused ]; then
  touch steps/refused
  yes '{}' | head -n 2000
  echo '{"jsonrpc":"2.0","id":2,"error":{"code":-32603,"message":"no"}}'
  exit 1
fi
printf 'out of memory' >&2
kill -KILL $$"#;
        let Some(factory) = start_with_script("dead-start", harness, script) else {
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
                "cannot start {title}: {title} ended before it answered {second}: exit status 3; session fast, first, "
            ),
            format!("cannot start {title}: {title} refused {second}"),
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
fn a_model_the_harness_does_not_take_stops_the_work_after_two_fresh_starts() {
    let Some(factory) = start_with_fake_agent("harness-refused-model") else {
        return;
    };
    // the harness runs a session of the class fast on the model
    let add = |model: &str| {
        let models = format!(
            r#""models": {{"strong": {{"model": "x/sol"}}, "standard": {{"model": "x/terra"}}, "fast": {{"model": "{model}"}}}}, "login""#
        );
        factory.write("fake.json", &FAKE.replace("\"login\"", &models));
        factory.ok(&["harness", "add", "fake.json"]);
    };
    add("x/refused");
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

    factory.note("The owner puts another model in the configuration and answers `retry`.");
    add("x/luna");
    let asked = factory.exits(10, &["work", "retry", "--wait", "w1"]);
    assert!(
        asked.contains("; session fast x/luna, owner command, "),
        "{asked}"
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
