use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sandbox::{Execution, Exit, Grant, Mediation};
use serde_json::{Value, json};
use sessions::{
    Acp, AcpConfiguration, AcpLaunch, AcpSession, Cause, Cut, HarnessSession, LiveQuestion,
    Observation,
};

const ROLES: &str = env!("CARGO_BIN_EXE_factory-executor");
const FAKE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake-acp/agent");
const FOLDER: &str = "/factory/folder";
const LOGIN: &str = r#"{"token":"installed login"}"#;

// token usage is declared and the class table is that of the fake agent
fn fake_agent() -> AcpConfiguration {
    AcpConfiguration::read(
        r#"{"name": "fake", "title": "Fake", "program": "agent",
            "environment": {"FAKE_SETTING": "1"},
            "login": ["login/auth.json", "data"],
            "files": {"config/fake.json": "{\"written\": true}\n"},
            "directories": ["config/empty"],
            "skills": "config/skills",
            "models": {"strong": {"model": "x/sol"}, "standard": {"model": "x/terra"}, "fast": {"model": "x/luna"}},
            "refused": ["refresh.invalid"],
            "question_tool": "question",
            "limit_errors": ["provider.quota"],
            "subagents": {"capability": "opencode/child-session-updates", "notification": "opencode/session/child_update"},
            "token_usage": true,
            "versions": ["0.4.2"]}"#,
    )
    .unwrap()
}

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

    fn lines(&self, name: &str) -> Vec<Value> {
        fs::read_to_string(self.path("folder").join(name))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn methods(&self) -> Vec<String> {
        self.lines("requests.jsonl")
            .iter()
            .filter_map(|request| request["method"].as_str().map(str::to_string))
            .collect()
    }

    fn prompts(&self) -> Vec<String> {
        self.lines("requests.jsonl")
            .iter()
            .filter_map(|request| request["params"]["prompt"][0]["text"].as_str())
            .map(str::to_string)
            .collect()
    }
}

fn root(name: &str) -> Option<Root> {
    if !sandbox::available() || !Path::new("/usr/bin/python3").is_file() {
        eprintln!("skipped: the fake ACP agent needs bubblewrap and /usr/bin/python3");
        return None;
    }
    let root = Root(std::env::temp_dir().join(format!("acp-{name}-{}", std::process::id())));
    let _ = fs::remove_dir_all(&root.0);
    for directory in [
        "home",
        "folder",
        "release",
        "private",
        "owner/login",
        "owner/data",
    ] {
        fs::create_dir_all(root.path(directory)).unwrap();
    }
    fs::copy(FAKE, root.path("release/agent")).unwrap();
    Some(root)
}

fn start(root: &Root, model: Option<&str>, effort: Option<&str>) -> std::io::Result<AcpSession> {
    start_within(root, model, effort, sessions::HANDSHAKE, sessions::SILENCE)
}

fn start_within(
    root: &Root,
    model: Option<&str>,
    effort: Option<&str>,
    handshake: Duration,
    silence: Duration,
) -> std::io::Result<AcpSession> {
    let home = root.path("home");
    let private = root.path("private");
    let owner = root.path("owner");
    fs::write(owner.join("login/auth.json"), LOGIN).unwrap();
    let launch = AcpLaunch {
        first_message: "Write the result file.",
        model,
        effort,
        owner_home: &owner,
        directory: Path::new(FOLDER),
        home: &home,
        private: &private,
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
    let mut session = AcpSession::start(
        &Acp {
            configuration: fake_agent(),
            release: root.path("release"),
            handshake,
            silence,
            rest: Duration::from_secs(2),
        },
        &launch,
        execution,
    )?;
    session.begin(&launch)?;
    Ok(session)
}

#[test]
fn a_harness_with_no_class_table_runs_on_its_default_model() {
    let Some(root) = root("default-model") else {
        return;
    };
    let mut session = start(&root, None, None).unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    assert_eq!(session.usage().model, None);
    session.stop().unwrap();
    assert_eq!(
        root.methods()[..3],
        ["initialize", "session/new", "session/prompt"]
    );
}

#[test]
fn a_session_on_an_acp_agent_takes_its_model_ends_turns_asks_and_stops() {
    let Some(root) = root("session") else {
        return;
    };
    let mut session = start(&root, Some("x/luna"), Some("medium")).unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    let usage = session.usage();
    assert_eq!(usage.tokens, Some(100));
    assert_eq!(usage.context_at_start, None);
    assert_eq!(usage.model.as_deref(), Some("x/luna medium"));
    assert_eq!(usage.harness_version.as_deref(), Some("0.4.2"));
    assert!(usage.limits.is_empty());

    session.remark("The result file is missing.").unwrap();
    assert_eq!(
        session.observe().unwrap(),
        Observation::Question(vec![LiveQuestion {
            question: "hello.txt or hi.txt?".into(),
            recommendation: Some("hello.txt".into()),
        }])
    );
    assert_eq!(
        session.usage().tokens,
        None,
        "inside a turn the sum of the turns that ended is no total of the session"
    );
    assert!(session.remark("Another remark.").is_err());
    assert_eq!(session.stop().unwrap(), Observation::Exited(Exit::Code(0)));

    assert_eq!(
        root.methods(),
        [
            "initialize",
            "session/new",
            "session/set_config_option",
            "session/set_config_option",
            "session/prompt",
            "session/prompt",
            "session/cancel",
        ]
    );
    let requests = root.lines("requests.jsonl");
    assert_eq!(
        requests[0]["params"]["clientCapabilities"]["terminal"],
        false
    );
    assert_eq!(
        requests[0]["params"]["clientCapabilities"]["_meta"],
        json!({ "opencode/child-session-updates": true })
    );
    assert_eq!(requests[1]["params"]["cwd"], FOLDER);
    assert_eq!(requests[2]["params"]["value"], "x/luna");
    assert_eq!(
        requests[3]["params"],
        json!({ "sessionId": "ses_1", "configId": "effort", "value": "medium" })
    );
    assert_eq!(
        requests[5]["params"]["prompt"][0]["text"],
        "The result file is missing."
    );
    let replies = root.lines("replies.jsonl");
    assert_eq!(
        replies[0]["result"]["outcome"],
        json!({ "outcome": "selected", "optionId": "once" })
    );
    assert_eq!(replies[1]["id"], 1);
    assert!(replies[1]["error"].is_object());
    let home = &root.lines("home.json")[0];
    assert_eq!(home["login"], LOGIN);
    assert_eq!(
        fs::read_to_string(root.path("owner/login/auth.json")).unwrap(),
        "renewed",
        "a renewal in the session is the renewal of the installed login"
    );
    assert!(root.path("owner/data/beside").is_file());
    assert_eq!(home["config"], "{\"written\": true}\n");
    assert_eq!(home["directory"], true);
    assert_eq!(home["setting"], "1");
    assert_eq!(home["cwd"], FOLDER);
    assert_eq!(root.lines("ended").len(), 1);
}

#[test]
fn a_call_of_the_question_tool_in_another_shape_is_reported_and_not_waited_out() {
    let Some(root) = root("unreadable") else {
        return;
    };
    let mut session = start(&root, Some("x/luna"), None).unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    session.remark("Ask in another shape.").unwrap();
    assert_eq!(
        session.observe().unwrap(),
        Observation::Unreadable(
            r#"the question tool `question` was called with an input the adapter cannot read: {"prompt":"hello.txt or hi.txt?"}"#
                .into()
        )
    );
    assert_eq!(session.stop().unwrap(), Observation::Exited(Exit::Code(0)));
}

#[test]
fn an_error_the_configuration_names_cuts_the_session_by_its_limit_and_any_other_ends_the_turn() {
    let Some(root) = root("limit") else {
        return;
    };
    let mut session = start(&root, Some("x/luna"), None).unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    assert_eq!(session.turn_error(), None);
    session.remark("Fail with provider.internal").unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    let said = "Internal error: The usage limit has been reached\u{1b}";
    assert_eq!(session.turn_error(), Some(said));
    session.stop().unwrap();

    let mut session = start(&root, Some("x/luna"), None).unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    session.remark("Fail with provider.quota").unwrap();
    assert_eq!(
        sessions::cut(&session.observe().unwrap_err()),
        Some(&Cut {
            reason: format!("Fake has reached its usage limit: {said}"),
            cause: Cause::Limit { resets_at: None },
        })
    );
    assert_eq!(session.stop().unwrap(), Observation::Exited(Exit::Code(0)));
}

#[test]
fn a_limit_or_a_login_an_agent_names_right_before_it_exits_is_read() {
    for (named, cause) in [
        ("provider.quota", Cause::Limit { resets_at: None }),
        ("auth_required", Cause::Login),
    ] {
        let Some(root) = root("named-exit") else {
            return;
        };
        let mut session = start(&root, Some("x/luna"), None).unwrap();
        assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
        session
            .remark(&format!("Fail with {named} and exit."))
            .unwrap();
        // the adapter looks at the session only after its end: the agent told it, and its log is whole once it is gone
        let deadline = Instant::now() + Duration::from_secs(10);
        while root.lines("ended").is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!root.lines("ended").is_empty(), "the agent runs on");
        session.log_file().unwrap();
        let cut = session.observe().unwrap_err();
        let sign = sessions::cut(&cut).map(|sign| sign.cause);
        assert_eq!(sign, Some(cause), "{cut}");
    }
}

#[test]
fn a_required_login_cuts_a_start_or_a_session_and_no_other_error_of_a_start_does() {
    let Some(root) = root("login") else {
        return;
    };
    let sign = Cut {
        reason: "Fake has no working login on this machine: Authentication required; log in with Fake itself".into(),
        cause: Cause::Login,
    };
    let mut session = start(&root, None, None).unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    session.remark("Fail with auth_required").unwrap();
    assert_eq!(sessions::cut(&session.observe().unwrap_err()), Some(&sign));
    assert_eq!(session.stop().unwrap(), Observation::Exited(Exit::Code(0)));

    let refused_with = |code: i32, message: &str| {
        let error = json!({ "code": code, "message": message });
        fs::write(root.path("release/session-error.json"), error.to_string()).unwrap();
        start(&root, None, None).err().unwrap()
    };
    let refused = refused_with(-32000, "Authentication required");
    assert_eq!(sessions::cut(&refused), Some(&sign));
    // the code with which OpenCode answers where it has no login at all
    let said = "No models are available. ".repeat(13);
    let refused = refused_with(-32603, &said);
    assert_eq!(sessions::cut(&refused), None);
    assert_eq!(
        refused.to_string(),
        format!("Fake refused the session: {}", &said[..300])
    );
}

#[test]
fn a_login_an_agent_refuses_at_its_start_is_read_also_where_it_is_killed_right_after() {
    let Some(root) = root("login-killed") else {
        return;
    };
    // the refusal stands behind other output, so the agent is gone before the adapter reads it
    let script = r#"#!/bin/sh
read -r request
echo '{"id":1,"result":{"protocolVersion":1}}'
read -r request
yes '{}' | head -n 2000
echo '{"id":2,"error":{"code":-32000,"message":"Authentication required"}}'
kill -KILL $$
"#;
    fs::write(root.path("release/agent"), script).unwrap();
    let refused = start(&root, None, None).err().expect("the kill is told");
    let sign = sessions::cut(&refused).map(|sign| sign.cause);
    assert_eq!(sign, Some(Cause::Login), "{refused}");
}

// the processor time this thread has used, in ticks of 10 ms
fn processor_ticks() -> u64 {
    let stat = fs::read_to_string("/proc/thread-self/stat").unwrap();
    let fields: Vec<&str> = stat
        .rsplit(')')
        .next()
        .unwrap()
        .split_whitespace()
        .collect();
    fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap()
}

#[test]
fn the_stop_of_a_session_past_a_cap_waits_for_its_end_and_does_not_spin() {
    let Some(root) = root("past-a-cap") else {
        return;
    };
    let mut session = start(&root, Some("x/luna"), None).unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    session.remark("Write a line over the limit.").unwrap();
    let over = session.observe().unwrap_err();
    assert!(sessions::over_limit(&over).is_some(), "{over}");
    // the agent lives on for a second, which the stop waits out
    let (ticks, began) = (processor_ticks(), Instant::now());
    assert_eq!(session.stop().unwrap(), Observation::Exited(Exit::Code(0)));
    let (ticks, waited) = (processor_ticks() - ticks, began.elapsed());
    assert!(
        ticks * 40 < waited.as_millis() as u64,
        "the stop used {ticks} ticks of the processor in {waited:?}"
    );
}

#[test]
fn a_model_the_agent_does_not_take_ends_the_start_before_any_prompt() {
    let Some(root) = root("refused") else {
        return;
    };
    let refused = start(&root, Some("x/refused"), None).err().unwrap();
    assert_eq!(refused.to_string(), "Fake did not take the model x/refused");
    assert!(!root.methods().contains(&"session/prompt".to_string()));
}

#[test]
fn an_acp_agent_that_does_not_answer_its_start_in_time_ends_the_start() {
    let Some(root) = root("no-answer") else {
        return;
    };
    fs::write(root.path("release/agent"), "#!/bin/sh\nexec sleep 20\n").unwrap();
    let handshake = Duration::from_secs(1);
    let late = start_within(&root, None, None, handshake, sessions::SILENCE).err();
    assert_eq!(
        late.unwrap().to_string(),
        "Fake did not answer the start in time"
    );
}

#[test]
fn an_acp_agent_that_sends_nothing_for_the_silence_limit_is_silent() {
    let Some(root) = root("silent") else {
        return;
    };
    let silence = Duration::from_secs(1);
    let model = Some("x/luna");
    let mut session = start_within(&root, model, None, sessions::HANDSHAKE, silence).unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    // the fake waits for the next prompt and sends nothing meanwhile
    assert_eq!(session.observe().unwrap(), Observation::Silent);
    assert_eq!(session.stop().unwrap(), Observation::Exited(Exit::Code(0)));
}

#[test]
fn an_acp_session_whose_end_is_asked_for_comes_back_and_is_asked_to_end() {
    let Some(root) = root("asked") else {
        return;
    };
    let mut session = start(&root, Some("x/luna"), None).unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    // asked from another thread while the adapter waits for a word of the harness
    let killer = session.killer();
    let asks = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        killer.ask();
    });
    let begun = Instant::now();
    assert_eq!(session.observe().unwrap(), Observation::StopAsked);
    asks.join().unwrap();
    assert!(begun.elapsed() < Duration::from_secs(5));
    assert_eq!(session.stop().unwrap(), Observation::Exited(Exit::Code(0)));
}

#[test]
fn a_turn_that_ends_while_a_subagent_runs_counts_once_all_have_ended_and_the_session_went_on() {
    let Some(root) = root("subagents") else {
        return;
    };
    let mut session = start(&root, None, None).unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    session.remark("Start a subagent.").unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    assert_eq!(
        session.usage().tokens,
        Some(130),
        "a turn that does not count still spent its tokens"
    );
    let ended = "No subagent you started is at work now. If one still waits for something it runs in the background, wait for its report in this turn. Otherwise go on with your task, or end your turn if it is done.";
    assert_eq!(
        root.prompts(),
        ["Write the result file.", "Start a subagent.", ended, ended]
    );
    assert!(
        root.lines("early").is_empty(),
        "the harness was prompted while it worked"
    );
    assert_eq!(session.stop().unwrap(), Observation::Exited(Exit::Code(0)));
}

#[test]
fn a_session_whose_subagent_stays_open_is_silent_after_the_silence_limit() {
    let Some(root) = root("open-subagent") else {
        return;
    };
    let silence = Duration::from_secs(1);
    let mut session = start_within(&root, None, None, sessions::HANDSHAKE, silence).unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    session.remark("Start a subagent that never ends.").unwrap();
    assert_eq!(session.observe().unwrap(), Observation::Silent);
    assert_eq!(
        session.usage().tokens,
        None,
        "the subagent still spends, so the sum of the turns is no total of the session"
    );
    assert_eq!(session.stop().unwrap(), Observation::Exited(Exit::Code(0)));
    assert_eq!(root.prompts().len(), 2);
    assert_eq!(
        root.methods().last().map(String::as_str),
        Some("session/cancel")
    );
}

#[test]
fn a_session_that_waits_for_its_subagents_tells_a_question_its_end_and_a_spent_limit_at_once() {
    let question = Observation::Question(vec![LiveQuestion {
        question: "hello.txt or hi.txt?".into(),
        recommendation: Some("hello.txt".into()),
    }]);
    for (scene, told) in [
        ("that never ends and ask", Some(question.clone())),
        (
            "that never ends and exit",
            Some(Observation::Exited(Exit::Code(0))),
        ),
        ("that never ends and spend the limit", None),
        // in the turn the harness starts by itself, before the adapter prompts it
        ("and ask about its report", Some(question.clone())),
        ("and ask once prompted", Some(question)),
    ] {
        let Some(root) = root("told-at-once") else {
            return;
        };
        let silence = Duration::from_secs(10);
        let mut session = start_within(&root, None, None, sessions::HANDSHAKE, silence).unwrap();
        assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
        session
            .remark(&format!("Start a subagent {scene}."))
            .unwrap();
        match (session.observe(), told) {
            (Ok(observed), Some(told)) => assert_eq!(observed, told, "{scene}"),
            (Err(cut), None) => {
                let sign = sessions::cut(&cut).map(|sign| sign.cause);
                assert_eq!(sign, Some(Cause::Limit { resets_at: None }), "{cut}");
            }
            (observed, _) => panic!("{scene}: {observed:?}"),
        }
        assert!(root.lines("early").is_empty(), "{scene}");
        session.stop().unwrap();
    }
}

#[test]
fn a_subagent_past_a_cap_ends_the_session() {
    let Some(root) = root("subagent-cap") else {
        return;
    };
    let silence = Duration::from_secs(10);
    let mut session = start_within(&root, None, None, sessions::HANDSHAKE, silence).unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    session
        .remark("Start a subagent with an id over the limit.")
        .unwrap();
    let over = session.observe().unwrap_err();
    assert_eq!(
        sessions::over_limit(&over).map(|over| over.limit),
        Some(128)
    );
    assert_eq!(session.stop().unwrap(), Observation::Exited(Exit::Code(0)));
}
