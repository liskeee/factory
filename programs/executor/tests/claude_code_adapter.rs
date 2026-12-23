use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use sandbox::{Execution, Exit, Grant, Mediation};
use sessions::{ClaudeCode, ClaudeCodeSession, ClaudeLaunch, HarnessSession, Observation};

const ROLES: &str = env!("CARGO_BIN_EXE_factory-executor");
const FOLDER: &str = "/factory/folder";

struct Root(PathBuf);

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Root {
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

// a script stands in for Claude Code: these tests look at how the adapter starts it and at what it reads from its home
fn root(name: &str, script: &str) -> Option<Root> {
    if !sandbox::available() {
        eprintln!("skipped: the stand-in for Claude Code needs bubblewrap");
        return None;
    }
    let root = Root(std::env::temp_dir().join(format!("claude-{name}-{}", std::process::id())));
    let _ = fs::remove_dir_all(&root.0);
    for directory in ["home", "folder", "private"] {
        fs::create_dir_all(root.path(directory)).unwrap();
    }
    let program = root.path("claude");
    fs::write(&program, format!("#!/usr/bin/env bash\n{script}")).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(root.path("credentials.json"), "{}").unwrap();
    Some(root)
}

fn start(root: &Root, first_message: &str) -> std::io::Result<ClaudeCodeSession> {
    let home = root.path("home");
    let launch = ClaudeLaunch {
        first_message,
        model: "claude-haiku-5-5",
        login: &root.path("credentials.json"),
        directory: Path::new(FOLDER),
        added: &[],
        home: &home,
        private: &root.path("private"),
        skills: None,
    };
    let execution = Execution {
        grants: vec![Grant::writable(root.path("folder"), FOLDER)],
        home: Some(home.clone()),
        mediation: Some(Mediation {
            roles: ROLES.into(),
            runtime: root.path("run"),
            refused: Vec::new(),
        }),
        ..Execution::default()
    };
    let claude_code = ClaudeCode {
        program: root.path("claude"),
        silence: sessions::SILENCE,
    };
    ClaudeCodeSession::start(&claude_code, &launch, execution)
}

#[test]
fn a_first_message_too_long_for_one_argument_waits_for_the_session_in_a_file() {
    // the script keeps the file of the first message, where there is one, and its last argument
    let script = r#"cp "$HOME/.claude/factory-first-message.md" /factory/folder/file 2>/dev/null
printf '%s' "${@: -1}" > /factory/folder/argument
"#;
    // Linux takes one argument of 131 071 bytes and refuses a longer one
    for (bytes, in_a_file) in [(131_071, false), (131_072, true)] {
        let Some(root) = root("long-message", script) else {
            return;
        };
        let message = "a".repeat(bytes);
        let mut session = start(&root, &message).unwrap();
        assert_eq!(
            session.observe().unwrap(),
            Observation::Exited(Exit::Code(0))
        );
        let argument = fs::read_to_string(root.path("folder/argument")).unwrap();
        let file = fs::read_to_string(root.path("folder/file")).ok();
        if in_a_file {
            assert!(file == Some(message), "the file holds the whole message");
            assert!(
                argument.contains("/home/session/.claude/factory-first-message.md"),
                "{argument}"
            );
        } else {
            assert!(
                argument == message && file.is_none(),
                "the message is the argument"
            );
        }
    }
}

#[test]
fn a_call_of_the_question_tool_in_another_shape_is_observed_as_unreadable() {
    // the hook of the session's settings writes the call of the question tool into this file
    let script = r#"printf '%s' '{"hook_event_name":"PreToolUse","tool_name":"AskUserQuestion","tool_input":{"prompt":"hello.txt or hi.txt?"},"tool_use_id":"t1"}' > "$HOME/.claude/factory-question.json"
sleep 60
"#;
    let Some(root) = root("unreadable", script) else {
        return;
    };
    let mut session = start(&root, "Write the result file.").unwrap();
    assert_eq!(
        session.observe().unwrap(),
        Observation::Unreadable(
            r#"the question tool `AskUserQuestion` was called with an input the adapter cannot read: {"prompt":"hello.txt or hi.txt?"}"#
                .into()
        )
    );
}

#[test]
fn a_killed_claude_code_gives_its_signal_and_nothing_of_its_terminal() {
    let script = "printf 'out of memory'\nkill -KILL $$\n";
    let Some(root) = root("killed", script) else {
        return;
    };
    let mut session = start(&root, "Write the result file.").unwrap();
    assert_eq!(
        session.observe().unwrap(),
        Observation::Exited(Exit::Signal(9))
    );
    assert_eq!(session.log_file(), None);
}
