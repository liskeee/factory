use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sandbox::{Execution, Exit, Grant, Mediation};
use serde_json::{Value, json};
use sessions::{
    Cause, Codex, CodexLaunch, CodexSession, Cut, HarnessSession, Limit, LiveQuestion, Observation,
};

const ROLES: &str = env!("CARGO_BIN_EXE_factory-executor");
const FAKE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake-codex/codex");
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

    fn lines(&self, name: &str) -> Vec<Value> {
        fs::read_to_string(self.path("folder").join(name))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

fn root(name: &str, refused: Option<&str>) -> Option<Root> {
    if !sandbox::available() || !Path::new("/usr/bin/python3").is_file() {
        eprintln!("skipped: the fake app-server needs bubblewrap and /usr/bin/python3");
        return None;
    }
    let root = Root(std::env::temp_dir().join(format!("codex-{name}-{}", std::process::id())));
    let _ = fs::remove_dir_all(&root.0);
    for directory in ["home", "folder", "release", "private", "owner/login"] {
        fs::create_dir_all(root.path(directory)).unwrap();
    }
    fs::copy(FAKE, root.path("release/codex")).unwrap();
    if let Some(refused) = refused {
        fs::write(root.path("release/refuse-login"), refused).unwrap();
    }
    Some(root)
}

fn start(root: &Root, effort: Option<&str>) -> std::io::Result<CodexSession> {
    start_within(root, effort, sessions::HANDSHAKE, sessions::SILENCE)
}

fn start_within(
    root: &Root,
    effort: Option<&str>,
    handshake: Duration,
    silence: Duration,
) -> std::io::Result<CodexSession> {
    let login = root.path("owner/login/auth.json");
    fs::write(
        &login,
        r#"{"tokens":{"access_token":"first","refresh_token":"r"}}"#,
    )
    .unwrap();
    let codex = Codex {
        release: root.path("release"),
        handshake,
        silence,
    };
    start_on(root, &codex, &login, effort, "Write the result file.")
}

fn start_on(
    root: &Root,
    codex: &Codex,
    login: &Path,
    effort: Option<&str>,
    first_message: &str,
) -> std::io::Result<CodexSession> {
    let home = root.path("home");
    let private = root.path("private");
    let launch = CodexLaunch {
        first_message,
        model: "gpt-6-luna",
        effort,
        login,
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
    let mut session = CodexSession::start(codex, &launch, execution)?;
    if let Err(refused) = session.begin(&launch) {
        // as the executor does; the fake then records all it was sent before it ends
        session.stop().unwrap();
        return Err(refused);
    }
    Ok(session)
}

// what the session tells next, other than that its turn goes on
fn observed(session: &mut CodexSession) -> Observation {
    loop {
        let observation = session.observe().unwrap();
        if observation != Observation::Working {
            return observation;
        }
    }
}

#[test]
fn a_session_on_the_app_server_ends_turns_takes_remarks_asks_and_stops() {
    let Some(root) = root("session", None) else {
        return;
    };
    let mut session = start(&root, None).unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    let usage = session.usage();
    assert_eq!(usage.tokens, Some(150));
    assert_eq!(usage.context_at_start, Some(50));
    assert_eq!(usage.model.as_deref(), Some("gpt-6-luna"));

    session.remark("The result file is missing.").unwrap();
    assert_eq!(
        session.observe().unwrap(),
        Observation::Question(vec![LiveQuestion {
            question: "hello.txt or hi.txt?".into(),
            recommendation: Some("hello.txt".into()),
        }])
    );
    let usage = session.usage();
    assert_eq!(usage.tokens, Some(180));
    assert_eq!(usage.context_at_start, Some(50));
    assert!(usage.limits.contains(&Limit {
        window: "seven_day".into(),
        used_percent: 31,
        resets_at: 1_795_600_000,
    }));
    assert_eq!(session.stop().unwrap(), Observation::Exited(Exit::Code(0)));

    let requests = root.lines("requests.jsonl");
    let methods: Vec<&str> = requests
        .iter()
        .filter_map(|request| request["method"].as_str())
        .collect();
    assert_eq!(
        methods,
        [
            "initialize",
            "initialized",
            "account/read",
            "thread/start",
            "account/rateLimits/read",
            "turn/start",
            "turn/start",
            "turn/interrupt",
        ]
    );
    assert_eq!(
        fs::read_to_string(root.path("owner/login/auth.json")).unwrap(),
        r#"{"tokens": {"access_token": "renewed", "refresh_token": "r"}}"#,
        "a renewal in the session, renamed over the login through the link, is kept on the host"
    );
    assert!(root.path("home/.codex/auth.json").is_symlink());
    assert_eq!(fs::read_dir(root.path("owner/login")).unwrap().count(), 1);
    assert_eq!(requests[3]["params"]["approvalPolicy"], "never");
    assert_eq!(requests[3]["params"]["sandbox"], "danger-full-access");
    assert_eq!(requests[3]["params"]["config"], Value::Null);
    assert_eq!(
        requests[6]["params"]["input"][0]["text"],
        "The result file is missing."
    );
    let replies = root.lines("replies.jsonl");
    let ids: Vec<&Value> = replies.iter().map(|reply| &reply["id"]).collect();
    assert_eq!(ids, [&Value::from(50)]);
    assert!(replies.iter().all(|reply| reply["error"].is_object()));
    assert_eq!(root.lines("ended").len(), 1);
    let home = fs::read_to_string(root.path("home/.codex/config.toml")).unwrap();
    assert!(home.contains("check_for_update_on_startup = false"));
}

#[test]
fn an_effort_is_set_on_the_thread_of_the_session() {
    let Some(root) = root("effort", None) else {
        return;
    };
    let mut session = start(&root, Some("high")).unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    assert_eq!(
        root.lines("requests.jsonl")[3]["params"]["config"],
        json!({ "model_reasoning_effort": "high" })
    );
}

#[test]
fn an_effort_codex_does_not_take_ends_the_start_before_any_turn() {
    // the fake Codex lists the model with the first effort, and does not list it at all for the second
    for effort in ["dropped", "dropped-unlisted"] {
        let Some(root) = root("refused-effort", None) else {
            return;
        };
        let refused = start(&root, Some(effort)).err().unwrap();
        assert_eq!(
            refused.to_string(),
            format!("Codex did not take the effort {effort}")
        );
        let requests = root.lines("requests.jsonl");
        assert_eq!(requests.last().unwrap()["method"], "model/list");
    }
}

#[test]
fn an_effort_the_model_does_not_take_ends_the_start_before_any_turn_and_names_those_it_takes() {
    // the fake Codex reads the first effort back as another and the others as given, and lists the model with none for
    // the last
    for (effort, takes) in [
        ("ultra", "low, medium, high"),
        ("bogus", "low, medium, high"),
        ("unsupported", "no effort"),
    ] {
        let Some(root) = root("wrong-effort", None) else {
            return;
        };
        let refused = start(&root, Some(effort)).err().unwrap();
        assert_eq!(
            refused.to_string(),
            format!("Codex did not take the effort {effort}: gpt-6-luna takes {takes}")
        );
        let requests = root.lines("requests.jsonl");
        assert_eq!(requests.last().unwrap()["method"], "model/list");
    }
}

#[test]
fn a_session_on_a_model_codex_does_not_list_goes_on_with_its_effort() {
    let Some(root) = root("unlisted-model", None) else {
        return;
    };
    let mut session = start(&root, Some("unlisted")).unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
}

// gated: one short session of the installed harness on its own login
#[test]
fn a_session_with_an_effort_does_its_work_on_the_real_codex() {
    let release = std::env::var_os("FACTORY_CODEX").filter(|value| !value.is_empty());
    let Some(release) = release else {
        eprintln!("skipped: FACTORY_CODEX must name the Codex release directory");
        return;
    };
    let Some(root) = root("real-effort", None) else {
        return;
    };
    let login = std::env::home_dir().unwrap().join(sessions::CODEX_LOGIN);
    let login = login.canonicalize().unwrap();
    // the session may write in this directory, so it must hold the login and its lock alone, as the executor asks
    let file = login.file_name().unwrap();
    let mut lock = file.to_os_string();
    lock.push(".lock");
    for entry in fs::read_dir(login.parent().unwrap()).unwrap() {
        let name = entry.unwrap().file_name();
        assert!(name == file || name == lock, "{name:?} is beside the login");
    }
    let codex = Codex {
        release: release.into(),
        handshake: sessions::HANDSHAKE,
        silence: sessions::SILENCE,
    };
    let message =
        "Write the word done to the file done.txt in your working directory, then end your turn.";
    let mut session = start_on(&root, &codex, &login, Some("low"), message).unwrap();
    assert_eq!(observed(&mut session), Observation::TurnEnded);
    let done = fs::read_to_string(root.path("folder/done.txt")).unwrap();
    assert_eq!(done.trim(), "done");
    session.stop().unwrap();
}

// the sign of a login that does not work, with what Codex said of it
fn no_login(said: &str) -> Cut {
    Cut {
        reason: format!(
            "Codex has no working login on this machine: {said}log in with Codex itself"
        ),
        cause: Cause::Login,
    }
}

#[test]
fn a_codex_with_no_working_login_cuts_the_start() {
    let Some(root) = root("refused", Some("account")) else {
        return;
    };
    let refused = start(&root, None).err().unwrap();
    assert_eq!(sessions::cut(&refused), Some(&no_login("")));
    let methods: Vec<String> = root
        .lines("requests.jsonl")
        .iter()
        .filter_map(|request| request["method"].as_str().map(str::to_string))
        .collect();
    assert!(
        !methods.contains(&"thread/start".to_string()),
        "{methods:?}"
    );
}

// what the fake Codex says of its login, without the period that ends it
const SENTENCE: &str = "Your access token could not be refreshed because your refresh token was already used. Please log out and sign in again";

#[test]
fn a_codex_that_refuses_to_read_its_account_says_why_in_its_own_sentence() {
    let Some(root) = root("refused-read", Some("error")) else {
        return;
    };
    let refused = start(&root, None).err().unwrap();
    let said = format!("Codex refused to read its account: {SENTENCE}; ");
    assert_eq!(sessions::cut(&refused), Some(&no_login(&said)));
}

#[test]
fn a_turn_failed_as_unauthorized_ends_the_session_as_a_login_that_does_not_work() {
    let Some(root) = root("refused-turn", Some("turn")) else {
        return;
    };
    let mut session = start(&root, None).unwrap();
    let refused = session.observe().err().unwrap();
    let said = format!("{SENTENCE}; ");
    assert_eq!(sessions::cut(&refused), Some(&no_login(&said)));
    assert_eq!(session.stop().unwrap(), Observation::Exited(Exit::Code(0)));
}

#[test]
fn the_error_of_a_spent_limit_cuts_the_session_and_any_other_ends_the_turn() {
    let Some(root) = root("limit", None) else {
        return;
    };
    let mut session = start(&root, None).unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    assert_eq!(session.turn_error(), None);
    session.remark("Fail with serverOverloaded").unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    assert_eq!(session.turn_error(), Some("You've hit your usage limit."));

    session.remark("Fail with usageLimitExceeded").unwrap();
    assert_eq!(
        sessions::cut(&session.observe().unwrap_err()),
        Some(&Cut {
            reason: "Codex has reached its usage limit: You've hit your usage limit.".into(),
            cause: Cause::Limit { resets_at: None },
        })
    );
    assert_eq!(session.stop().unwrap(), Observation::Exited(Exit::Code(0)));
    // the report of the session carries the reset with the window that is spent
    let spent = Limit {
        window: "five_hour".into(),
        used_percent: 100,
        resets_at: 4_102_444_800,
    };
    let limits = session.usage().limits;
    assert!(limits.contains(&spent), "{limits:?}");
}

#[test]
fn a_limit_or_a_login_codex_names_right_before_it_exits_is_read() {
    for (named, cause) in [
        ("usageLimitExceeded", Cause::Limit { resets_at: None }),
        ("unauthorized", Cause::Login),
    ] {
        let Some(root) = root("named-exit", None) else {
            return;
        };
        let mut session = start(&root, None).unwrap();
        assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
        session
            .remark(&format!("Fail with {named} and exit."))
            .unwrap();
        // the adapter looks at the session only after its end: the fake told it, and its log is whole once it is gone
        let deadline = Instant::now() + Duration::from_secs(10);
        while root.lines("ended").is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!root.lines("ended").is_empty(), "the fake runs on");
        session.log_file().unwrap();
        let cut = session.observe().unwrap_err();
        let sign = sessions::cut(&cut).map(|sign| sign.cause);
        assert_eq!(sign, Some(cause), "{cut}");
    }
}

#[test]
fn an_app_server_that_does_not_answer_its_start_in_time_ends_the_start() {
    let answers_the_first = r#"read -r request; echo '{"id":1,"result":{}}'"#;
    for (answers, late) in [
        ("", "the start"),
        (answers_the_first, "to read its account"),
    ] {
        let Some(root) = root("no-answer", None) else {
            return;
        };
        let script = format!("#!/bin/sh\n{answers}\ncat > /dev/null\n");
        fs::write(root.path("release/codex"), script).unwrap();
        let ended = start_within(&root, None, Duration::from_secs(1), sessions::SILENCE).err();
        let ended = ended.unwrap();
        assert_eq!(
            ended.to_string(),
            format!("Codex did not answer {late} in time")
        );
        assert_eq!(sessions::cut(&ended), None);
    }
}

#[test]
fn a_turn_codex_refuses_to_start_has_ended_with_its_sentence() {
    let Some(root) = root("no-turn", None) else {
        return;
    };
    // the fake sends nothing after the refusal
    let silence = Duration::from_secs(2);
    let mut session = start_within(&root, None, sessions::HANDSHAKE, silence).unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    session.remark("Be refused.").unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    assert_eq!(session.turn_error(), Some("thread not found"));
}

#[test]
fn a_session_past_a_cap_has_an_unknown_total() {
    let Some(root) = root("cap", None) else {
        return;
    };
    let mut session = start(&root, None).unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    // the update of its tokens stands before the line that ends the reading
    session.remark("Write too much.").unwrap();
    assert!(sessions::over_limit(&session.observe().unwrap_err()).is_some());
    assert_eq!(session.usage().tokens, None);
}

#[test]
fn an_app_server_that_sends_nothing_for_the_silence_limit_is_silent() {
    let Some(root) = root("silent", None) else {
        return;
    };
    let silence = Duration::from_secs(1);
    let mut session = start_within(&root, None, sessions::HANDSHAKE, silence).unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    // the fake waits for the next turn and sends nothing meanwhile
    assert_eq!(session.observe().unwrap(), Observation::Silent);
    assert_eq!(session.stop().unwrap(), Observation::Exited(Exit::Code(0)));
}

#[test]
fn a_codex_session_whose_end_is_asked_for_comes_back_and_is_asked_to_end() {
    let Some(root) = root("asked", None) else {
        return;
    };
    let mut session = start(&root, None).unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    // asked from another thread while the adapter waits for a word of the harness
    let killer = session.killer();
    let asks = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        killer.ask();
    });
    let begun = std::time::Instant::now();
    assert_eq!(session.observe().unwrap(), Observation::StopAsked);
    asks.join().unwrap();
    assert!(begun.elapsed() < Duration::from_secs(5));
    assert_eq!(session.stop().unwrap(), Observation::Exited(Exit::Code(0)));
}

#[test]
fn a_killed_app_server_gives_its_signal_and_its_error_output_to_the_last_word() {
    let Some(root) = root("killed", None) else {
        return;
    };
    fs::write(root.path("private/app-server.log"), "an earlier session").unwrap();
    let mut session = start(&root, None).unwrap();
    assert_eq!(session.observe().unwrap(), Observation::TurnEnded);
    session.remark("Be killed.").unwrap();
    assert_eq!(
        session.observe().unwrap(),
        Observation::Exited(Exit::Signal(9))
    );
    let log = fs::read_to_string(session.log_file().unwrap()).unwrap();
    assert_eq!(log, "out of memory");
}
