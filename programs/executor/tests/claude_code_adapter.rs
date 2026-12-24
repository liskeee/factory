use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sandbox::{Execution, Exit, Grant, Mediation};
use sessions::{
    Cause, ClaudeCode, ClaudeCodeSession, ClaudeLaunch, Cut, HarnessSession, Observation,
};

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

fn start(
    root: &Root,
    effort: Option<&str>,
    first_message: &str,
) -> std::io::Result<ClaudeCodeSession> {
    start_within(root, effort, first_message, sessions::SILENCE)
}

fn start_within(
    root: &Root,
    effort: Option<&str>,
    first_message: &str,
    silence: Duration,
) -> std::io::Result<ClaudeCodeSession> {
    let claude_code = ClaudeCode {
        program: root.path("claude"),
        silence,
    };
    let login = root.path("credentials.json");
    start_on(root, &claude_code, &login, effort, first_message)
}

fn start_on(
    root: &Root,
    claude_code: &ClaudeCode,
    login: &Path,
    effort: Option<&str>,
    first_message: &str,
) -> std::io::Result<ClaudeCodeSession> {
    let home = root.path("home");
    let launch = ClaudeLaunch {
        first_message,
        model: "claude-haiku-5-5",
        effort,
        login,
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
    ClaudeCodeSession::start(claude_code, &launch, execution)
}

// what the session tells next, other than that its turn goes on
fn observed(session: &mut ClaudeCodeSession) -> Observation {
    loop {
        let observation = session.observe().unwrap();
        if observation != Observation::Working {
            return observation;
        }
    }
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
        let mut session = start(&root, None, &message).unwrap();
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
fn an_effort_stands_among_the_arguments_and_none_is_left_out() {
    let script = r#"printf '%s\n' "${@:3}" > /factory/folder/arguments"#;
    for (effort, given) in [(Some("high"), &["--effort", "high"][..]), (None, &[])] {
        let Some(root) = root("effort", script) else {
            return;
        };
        let mut session = start(&root, effort, "Write the result file.").unwrap();
        assert_eq!(
            session.observe().unwrap(),
            Observation::Exited(Exit::Code(0))
        );
        let arguments = fs::read_to_string(root.path("folder/arguments")).unwrap();
        // the first two name the session
        let expected = [
            &[
                "--model",
                "claude-haiku-5-5",
                "--dangerously-skip-permissions",
            ],
            given,
            &["--", "Write the result file."],
        ]
        .concat();
        assert_eq!(arguments.lines().collect::<Vec<_>>(), expected);
    }
}

#[test]
fn an_effort_claude_code_does_not_take_ends_the_session() {
    // the status line of the session's settings writes the level in force into this file, and none for a model
    // that has none
    for status in [r#"{"effort":{"level":"medium"}}"#, r#"{"model":{}}"#] {
        let script =
            format!("printf '%s' '{status}' > \"$HOME/.claude/factory-status.json\"\nsleep 20\n");
        let Some(root) = root("refused-effort", &script) else {
            return;
        };
        let mut session = start(&root, Some("high"), "Write the result file.").unwrap();
        assert_eq!(
            session.observe().err().unwrap().to_string(),
            "Claude Code did not take the effort high"
        );
    }
}

#[test]
fn a_session_with_no_effort_goes_on_at_the_level_of_its_model() {
    // Claude Code names the level in force also where it was given none
    let script = r#"printf '{"effort":{"level":"medium"}}' > "$HOME/.claude/factory-status.json""#;
    let Some(root) = root("no-effort", script) else {
        return;
    };
    let mut session = start(&root, None, "Write the result file.").unwrap();
    assert_eq!(
        session.observe().unwrap(),
        Observation::Exited(Exit::Code(0))
    );
}

#[test]
fn the_first_readable_status_alone_judges_the_effort() {
    let script = r#"mkdir -p "$HOME/.claude/projects/-factory-folder"
echo '{"type":"system","subtype":"turn_duration"}' > "$HOME/.claude/projects/-factory-folder/$2.jsonl"
read -r
printf '{"effort":{"level":"medium"}}' > "$HOME/.claude/factory-status.json"
"#;
    let goes_on = Ok(Observation::Exited(Exit::Code(0)));
    let ended = Err("Claude Code did not take the effort high".to_string());
    // the status line empties the file before it writes, so a poll may meet it empty
    for (first, end) in [(r#"{"effort":{"level":"high"}}"#, goes_on), ("", ended)] {
        let first = format!("printf '%s' '{first}' > \"$HOME/.claude/factory-status.json\"\n");
        let Some(root) = root("first-status", &(first + script)) else {
            return;
        };
        let mut session = start(&root, Some("high"), "Write the result file.").unwrap();
        // written after the first status, so that status is read by now
        assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
        session.remark("Go on.").unwrap();
        assert_eq!(session.observe().map_err(|error| error.to_string()), end);
    }
}

// gated: one short session of the installed harness on its own login
#[test]
fn a_session_with_an_effort_does_its_work_on_the_real_claude_code() {
    let program = std::env::var_os("FACTORY_CLAUDE_CODE").filter(|value| !value.is_empty());
    let Some(program) = program else {
        eprintln!("skipped: FACTORY_CLAUDE_CODE must name the Claude Code program");
        return;
    };
    let Some(root) = root("real-effort", "") else {
        return;
    };
    let login = std::env::home_dir()
        .unwrap()
        .join(sessions::CLAUDE_CODE_LOGIN);
    let message =
        "Write the word done to the file done.txt in your working directory, then end your turn.";
    let claude_code = ClaudeCode {
        program: program.into(),
        silence: sessions::SILENCE,
    };
    let mut session = start_on(&root, &claude_code, &login, Some("low"), message).unwrap();
    assert_eq!(observed(&mut session), Observation::TurnEnded);
    let done = fs::read_to_string(root.path("folder/done.txt")).unwrap();
    assert_eq!(done.trim(), "done");
    let status = fs::read_to_string(root.path("home/.claude/factory-status.json")).unwrap();
    let status: serde_json::Value = serde_json::from_str(&status).unwrap();
    assert_eq!(status["effort"]["level"], "low");
    session.stop().unwrap();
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
    let mut session = start(&root, None, "Write the result file.").unwrap();
    assert_eq!(
        session.observe().unwrap(),
        Observation::Unreadable(
            r#"the question tool `AskUserQuestion` was called with an input the adapter cannot read: {"prompt":"hello.txt or hi.txt?"}"#
                .into()
        )
    );
}

#[test]
fn a_spent_limit_in_the_transcript_cuts_the_session_though_its_turn_ended() {
    // Claude Code writes the end of the turn right behind the entry of the limit
    let script = r#"mkdir -p "$HOME/.claude/projects/-factory-folder"
cat > "$HOME/.claude/projects/-factory-folder/$2.jsonl" << 'END'
{"type":"assistant","error":"rate_limit","apiError":"usage_limit_reached","apiErrorParams":{"rate_limit_info":{"resetsAt":1798092000}},"message":{"model":"<synthetic>","content":[{"type":"text","text":"You've hit your weekly limit · resets 7am (Europe/Warsaw)"}]}}
{"type":"system","subtype":"turn_duration"}
END
sleep 60
"#;
    let Some(root) = root("limit", script) else {
        return;
    };
    let mut session = start(&root, None, "Write the result file.").unwrap();
    assert_eq!(
        sessions::cut(&session.observe().unwrap_err()),
        Some(&Cut {
            reason: "Claude Code has reached its usage limit: You've hit your weekly limit · resets 7am (Europe/Warsaw)".into(),
            cause: Cause::Limit {
                resets_at: Some(1_798_092_000)
            },
        })
    );
}

#[test]
fn a_refused_login_in_the_transcript_cuts_the_session() {
    // Claude Code sits at its prompt after it
    let script = r#"mkdir -p "$HOME/.claude/projects/-factory-folder"
echo '{"type":"assistant","error":"authentication_failed","isApiErrorMessage":true,"message":{"model":"<synthetic>","content":[{"type":"text","text":"Login expired · Please run /login"}]}}' > "$HOME/.claude/projects/-factory-folder/$2.jsonl"
sleep 60
"#;
    let Some(root) = root("login", script) else {
        return;
    };
    let mut session = start(&root, None, "Write the result file.").unwrap();
    assert_eq!(
        sessions::cut(&session.observe().unwrap_err()),
        Some(&Cut {
            reason: "Claude Code has no working login on this machine: Login expired · Please run /login; log in with Claude Code itself".into(),
            cause: Cause::Login,
        })
    );
}

#[test]
fn a_limit_that_only_a_subagent_met_does_not_cut_the_session() {
    // the subagent wrote before the main conversation did, so the poll that finds the main transcript reads both
    let script = r#"transcript="$HOME/.claude/projects/-factory-folder/$2"
mkdir -p "$transcript/subagents"
echo '{"type":"assistant","apiError":"usage_limit_reached"}' > "$transcript/subagents/agent-a.jsonl"
echo '{"type":"system","subtype":"turn_duration"}' > "$transcript.jsonl"
sleep 60
"#;
    let Some(root) = root("subagent-limit", script) else {
        return;
    };
    let mut session = start(&root, None, "Write the result file.").unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
}

#[test]
fn a_session_starts_with_the_memory_of_claude_code_turned_off() {
    let script = r#"printf '%s' "$CLAUDE_CODE_DISABLE_AUTO_MEMORY" > /factory/folder/memory"#;
    let Some(root) = root("memory", script) else {
        return;
    };
    let mut session = start(&root, None, "Write the result file.").unwrap();
    assert_eq!(
        session.observe().unwrap(),
        Observation::Exited(Exit::Code(0))
    );
    let disabled = fs::read_to_string(root.path("folder/memory")).unwrap();
    assert_eq!(disabled, "1");
}

#[test]
fn a_turn_that_leaves_a_workflow_running_has_not_ended_and_the_agents_of_it_count_and_are_heard() {
    // the main conversation is quiet for longer than the silence limit, while an agent of the workflow works
    let script = r#"transcript="$HOME/.claude/projects/-factory-folder/$2"
workflow="$transcript/subagents/workflows/wf_1"
mkdir -p "$workflow"
echo '{"type":"system","subtype":"turn_duration","pendingWorkflowCount":1}' > "$transcript.jsonl"
for call in {1..12}; do
    sleep 0.5
    echo '{"type":"assistant","message":{"id":"m'$call'","usage":{"input_tokens":10}}}' >> "$workflow/agent-a.jsonl"
done
echo '{"type":"system","subtype":"turn_duration"}' >> "$transcript.jsonl"
sleep 60
"#;
    let Some(root) = root("workflow", script) else {
        return;
    };
    let silence = Duration::from_secs(4);
    let mut session = start_within(&root, None, "Write the result file.", silence).unwrap();
    assert_eq!(observed(&mut session), Observation::TurnEnded);
    assert_eq!(session.usage().tokens, Some(120));
}

#[test]
fn the_call_of_a_compaction_counts_and_a_call_told_without_its_tokens_leaves_the_total_unknown() {
    // as Claude Code 2.1.357 writes them: these calls stand in no transcript, and its own total comes as it ends
    let script = r#"transcript="$HOME/.claude/projects/-factory-folder/$2"
calls="$transcript/subagents/model-calls/calls.jsonl.record"
mkdir -p "$transcript/subagents/model-calls"
echo '{"type":"attachment","attachment":{"type":"model_call","source":"compact","came":{"requestId":"r1","isAborted":false,"isAnswered":true,"usage":{"input_tokens":1,"output_tokens":20,"cache_read_input_tokens":300,"cache_creation_input_tokens":4000}}}}' > "$calls"
cat > "$transcript.jsonl" << 'END'
{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":10000}}}
{"type":"system","subtype":"compact_boundary"}
{"type":"system","subtype":"turn_duration"}
END
read -r
stty raw
echo '{"type":"attachment","attachment":{"type":"model_call","source":"WebSearch","came":{"requestId":"r2","isAborted":false,"isAnswered":true}}}' >> "$calls"
echo '{"type":"system","subtype":"turn_duration"}' >> "$transcript.jsonl"
# the key that stops it
head -c 1 > /dev/null
echo '{"type":"cost-state","modelUsage":{"claude-haiku-5-5":{"inputTokens":50000,"outputTokens":6}}}' >> "$transcript.jsonl"
"#;
    let Some(root) = root("compaction", script) else {
        return;
    };
    let mut session = start(&root, None, "Write the result file.").unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    assert_eq!(session.usage().tokens, Some(14_321));
    session.remark("Go on.").unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    assert_eq!(session.usage().tokens, None);
    assert_eq!(session.stop().unwrap(), Observation::Exited(Exit::Code(0)));
    assert_eq!(session.usage().tokens, Some(50_006));
}

#[test]
fn a_session_past_a_cap_has_an_unknown_total() {
    // what stands behind the record with no end is not read
    let script = r#"mkdir -p "$HOME/.claude/projects/-factory-folder"
{
    echo '{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":10}}}'
    head -c 10000001 /dev/zero | tr '\0' x
} > "$HOME/.claude/projects/-factory-folder/$2.jsonl"
sleep 60
"#;
    let Some(root) = root("cap", script) else {
        return;
    };
    let mut session = start(&root, None, "Write the result file.").unwrap();
    assert!(sessions::over_limit(&session.observe().unwrap_err()).is_some());
    assert_eq!(session.usage().tokens, None);
}

#[test]
fn a_killed_claude_code_gives_its_signal_and_nothing_of_its_terminal() {
    let script = "printf 'out of memory'\nkill -KILL $$\n";
    let Some(root) = root("killed", script) else {
        return;
    };
    let mut session = start(&root, None, "Write the result file.").unwrap();
    assert_eq!(
        session.observe().unwrap(),
        Observation::Exited(Exit::Signal(9))
    );
    assert_eq!(session.log_file(), None);
}
