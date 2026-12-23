use std::os::unix::fs::PermissionsExt;
use std::thread;
use std::time::{Duration, Instant};

use domain::{LimitWindow, StopReason, Usage};
use serde_json::Value;
use workflow::StepEnd;

use crate::executor::{hold_session, origin, program};
use crate::support::{Factory, file, passed, read};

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

// a work whose session waits for the answer of its harness to the start; the harness refuses it once `go` is there
fn start_with_a_held_start(name: &str, harness: &str) -> Option<Factory> {
    let factory = start_with_fake_agent(&format!("{harness}-{name}"))?;
    for file in ["agent", "codex"] {
        program(
            &factory,
            file,
            r#"for i in $(seq 600); do [ -e go ] && break; sleep 0.05; done
echo '{"jsonrpc":"2.0","id":1,"error":{"code":-32603,"message":"no"}}'"#,
        );
    }
    factory.write("fake.json", FAKE);
    factory.ok(&["harness", "add", "fake.json"]);
    // Codex takes its login through a link into a directory that holds nothing else
    std::fs::create_dir(factory.path("home/.codex")).unwrap();
    let link = factory.path("home/.codex/auth.json");
    std::os::unix::fs::symlink("../login/auth.json", link).unwrap();
    factory.ok(&["harness", "program", harness, "bin"]);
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
