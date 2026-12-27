use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sandbox::{Execution, Grant, SESSION_HOME};
use serde_json::{Value, json};

use crate::app_server::{AppServer, said};
use crate::harness::{
    Capability, HarnessSession, Observation, PROGRESS, Usage, ended, limited, no_login,
};
use crate::json_lines::{CAPS, JsonLines};
use crate::transcript::plain;

pub const CODEX_CAPABILITIES: &[Capability] = &[
    Capability::ModelChoice,
    Capability::LiveQuestion,
    Capability::Remark,
    Capability::TokenUsage,
    Capability::LimitState,
    Capability::SkillDiscovery,
];
pub const CODEX_VERSIONS: &[&str] = &["0.170.0"];

const RELEASE: &str = "/factory/harness/codex";
const PROGRAM: &str = "/factory/harness/codex/codex";
const SKILLS: &str = ".agents/skills";
const CONFIGURATION: &str = ".codex";
pub const CODEX_LOGIN: &str = ".codex/auth.json";
// Codex renews its login by a rename, which a file bound alone refuses: the directory is bound.
const LOGIN_DIRECTORY: &str = "/factory/login/codex";
const LOG: &str = "app-server.log";
const CONFIG: &str = "check_for_update_on_startup = false

[analytics]
enabled = false

[feedback]
enabled = false

[features]
plugins = false
remote_plugin = false
apps = false
tool_suggest = false
memories = false
";
const POLL: Duration = Duration::from_millis(200);
const STOPPING: Duration = Duration::from_secs(10);
const DRAINING: Duration = Duration::from_secs(2);
const THREADS: usize = 256;

pub struct Codex {
    pub release: PathBuf,
    pub handshake: Duration,
    pub silence: Duration,
}

pub struct CodexLaunch<'a> {
    pub first_message: &'a str,
    pub model: &'a str,
    // none: the default of the harness
    pub effort: Option<&'a str>,
    pub login: &'a Path,
    pub directory: &'a Path,
    pub home: &'a Path,
    pub private: &'a Path,
    pub skills: Option<&'a Path>,
}

pub fn codex_model(class: &str) -> Option<&'static str> {
    match class {
        "strong" => Some("gpt-6.2-sol"),
        "standard" => Some("gpt-6.1-terra"),
        "fast" => Some("gpt-6-luna"),
        _ => None,
    }
}

pub struct CodexSession {
    lines: JsonLines,
    server: AppServer,
    next_id: u64,
    turns_reported: u32,
    question_reported: Option<Value>,
    version: Option<String>,
    started: Instant,
    handshake: Duration,
    silence: Duration,
}

impl CodexSession {
    pub fn start(
        harness: &Codex,
        launch: &CodexLaunch,
        mut execution: Execution,
    ) -> io::Result<CodexSession> {
        let inside_home = Path::new(SESSION_HOME);
        let configuration = launch.home.join(CONFIGURATION);
        fs::create_dir_all(&configuration)?;
        fs::write(configuration.join("config.toml"), CONFIG)?;
        fs::create_dir_all(launch.private)?;
        execution
            .grants
            .push(Grant::read_only(&harness.release, RELEASE));
        let (Some(directory), Some(file)) = (launch.login.parent(), launch.login.file_name())
        else {
            return Err(io::Error::other("the Codex login names no file"));
        };
        execution
            .grants
            .push(Grant::writable(directory, LOGIN_DIRECTORY));
        std::os::unix::fs::symlink(
            Path::new(LOGIN_DIRECTORY).join(file),
            launch.home.join(CODEX_LOGIN),
        )?;
        if let Some(skills) = launch.skills {
            execution
                .grants
                .push(Grant::read_only(skills, inside_home.join(SKILLS)));
        }
        execution.program = PROGRAM.into();
        execution.arguments = vec!["app-server".into()];
        execution.directory = launch.directory.to_path_buf();
        Ok(CodexSession {
            lines: JsonLines::start(&execution, launch.private.join(LOG), CAPS)?,
            server: AppServer::new(THREADS),
            next_id: 0,
            turns_reported: 0,
            question_reported: None,
            version: None,
            started: Instant::now(),
            handshake: harness.handshake,
            silence: harness.silence,
        })
    }

    // The handshake, up to the first message, after the caller has the session, as in the ACP adapter.
    pub fn begin(&mut self, launch: &CodexLaunch) -> io::Result<()> {
        self.handshake(launch)
            .or_else(|error| self.lines.failed_start(error))
    }

    fn handshake(&mut self, launch: &CodexLaunch) -> io::Result<()> {
        let initialize = self.request(
            "initialize",
            json!({
                "clientInfo": { "name": "factory", "title": null, "version": env!("CARGO_PKG_VERSION") },
                "capabilities": { "experimentalApi": true, "requestAttestation": false },
            }),
        )?;
        let initialize = self.answer(initialize, "the start")?;
        self.version = harness_version(&initialize);
        self.lines.send(&json!({ "method": "initialized" }))?;
        let account = self.request("account/read", json!({ "refreshToken": false }))?;
        let label = "to read its account";
        let account = self.response(account, label)?;
        // shortcut: every error is the sign by part 4, so one for another cause, such as a network that is down, holds
        // Codex too; tell them apart once the sentence or the code of such an error is seen
        if account["result"]["account"].is_null() {
            let said = account.get("error").map(|error| refused(label, error));
            return Err(no_login("Codex", said.as_deref()));
        }
        let thread = self.request(
            "thread/start",
            json!({
                "cwd": launch.directory,
                "approvalPolicy": "never",
                "sandbox": "danger-full-access",
                "model": launch.model,
                "config": launch.effort.map(|effort| json!({ "model_reasoning_effort": effort })),
            }),
        )?;
        let thread = self.answer(thread, "the thread")?;
        let thread = &thread["result"];
        if let Some(effort) = launch.effort {
            let not_taken = format!("Codex did not take the effort {effort}");
            // Codex 0.170.0 turns an `ultra` that the model lacks into its default and reads any other word back as
            // given, which then runs as another or fails the turn: the list tells what the model takes in both
            let models = json!({ "includeHidden": true, "limit": 100 });
            let models = self.request("model/list", models)?;
            let models = self.answer(models, "the list of its models")?;
            // shortcut: an effort on a model that this one page of 100 does not name goes on as given, and nobody is
            // told where Codex runs it as another; read the next pages too once a model in use is missing here
            if let Some(efforts) = efforts(&models, launch.model)
                && !efforts.contains(&effort)
            {
                let takes = match efforts.is_empty() {
                    true => "no effort".into(),
                    false => efforts.join(", "),
                };
                let model = launch.model;
                return Err(io::Error::other(format!(
                    "{not_taken}: {model} takes {takes}"
                )));
            }
            if thread["reasoningEffort"] != effort {
                return Err(io::Error::other(not_taken));
            }
        }
        self.server.thread = Some(
            thread["thread"]["id"]
                .as_str()
                .ok_or_else(|| io::Error::other("Codex started a thread with no id"))?
                .to_string(),
        );
        self.server.model = thread["model"]
            .as_str()
            .filter(|model| plain(model))
            .map(str::to_string);
        self.request("account/rateLimits/read", Value::Null)?;
        self.turn(launch.first_message)
    }

    fn request(&mut self, method: &str, params: Value) -> io::Result<u64> {
        self.next_id += 1;
        let id = self.next_id;
        self.server.await_response(id);
        let mut message = json!({ "id": id, "method": method });
        if !params.is_null() {
            message["params"] = params;
        }
        self.lines.send(&message)?;
        Ok(id)
    }

    fn answer(&mut self, id: u64, label: &str) -> io::Result<Value> {
        let response = self.response(id, label)?;
        match response.get("error") {
            Some(error) => Err(io::Error::other(refused(label, error))),
            None => Ok(response),
        }
    }

    // also one that is an error
    fn response(&mut self, id: u64, label: &str) -> io::Result<Value> {
        let deadline = Instant::now() + self.handshake;
        loop {
            if let Some(response) = self.server.responses.remove(&id) {
                return Ok(response);
            }
            self.lines.still_starts()?;
            if Instant::now() > deadline {
                return Err(io::Error::other(format!(
                    "Codex did not answer {label} in time"
                )));
            }
            if let Some(end) = self.lines.isolated.try_wait()? {
                // the answer may still stand behind other output
                self.pump_until_closed()?;
                if self.server.responses.contains_key(&id) {
                    continue;
                }
                return Err(io::Error::other(format!(
                    "Codex ended before it answered {label}: {}",
                    end.exit
                )));
            }
            self.pump(POLL)?;
        }
    }

    fn turn(&mut self, text: &str) -> io::Result<()> {
        let thread = self.server.thread.clone();
        let input = json!([{ "type": "text", "text": text, "text_elements": [] }]);
        let request = match self.server.turn.clone() {
            Some(turn) => self.request(
                "turn/steer",
                json!({ "threadId": thread, "input": input, "expectedTurnId": turn }),
            ),
            None => self.request("turn/start", json!({ "threadId": thread, "input": input })),
        }?;
        self.server.turn_request = Some(request);
        Ok(())
    }

    fn take(&mut self, message: Option<Value>) -> io::Result<bool> {
        let Some(message) = message else {
            return Ok(false);
        };
        match self.server.take(&message) {
            Ok(Some(reply)) => {
                let _ = self.lines.send(&reply);
                Ok(true)
            }
            Ok(None) => Ok(true),
            Err(over) => Err(self.lines.fail(over)),
        }
    }

    fn pump(&mut self, wait: Duration) -> io::Result<()> {
        let message = self.lines.next(wait)?;
        self.take(message).map(drop)
    }

    fn pump_available(&mut self) -> io::Result<()> {
        for _ in 0..self.lines.per_poll() {
            let message = self.lines.available()?;
            if !self.take(message)? {
                return Ok(());
            }
        }
        Ok(())
    }

    fn pump_until_closed(&mut self) -> io::Result<()> {
        let deadline = Instant::now() + DRAINING;
        loop {
            let message = self.lines.until(deadline)?;
            if !self.take(message)? {
                return Ok(());
            }
        }
    }
}

impl HarnessSession for CodexSession {
    fn observe(&mut self) -> io::Result<Observation> {
        let begun = Instant::now();
        loop {
            self.lines.check()?;
            if let Some(said) = &self.server.login_refused {
                return Err(no_login("Codex", Some(said)));
            }
            // the error names no reset: that of a spent window the adapter knows travels with the usage of the report
            if let Some(said) = &self.server.limited {
                let reason = format!("Codex has reached its usage limit: {said}");
                return Err(limited(reason, None));
            }
            if self.server.turns_ended > self.turns_reported {
                self.turns_reported += 1;
                return Ok(Observation::TurnEnded);
            }
            if let Some((id, question)) = &self.server.question
                && self.question_reported.as_ref() != Some(id)
            {
                let question = question.clone();
                self.question_reported = Some(id.clone());
                return Ok(Observation::Question(question));
            }
            if let Some(end) = self.lines.isolated.try_wait()? {
                self.pump_until_closed()?;
                // the turn that names the limit or the login may have stood behind other output
                if self.server.limited.is_some() || self.server.login_refused.is_some() {
                    continue;
                }
                return Ok(ended(end));
            }
            if self.lines.isolated.stop_asked() {
                return Ok(Observation::StopAsked);
            }
            if self.lines.quiet() > self.silence {
                return Ok(Observation::Silent);
            }
            if begun.elapsed() >= PROGRESS {
                return Ok(Observation::Working);
            }
            self.pump(POLL)?;
        }
    }

    fn remark(&mut self, text: &str) -> io::Result<()> {
        self.turn(text)
    }

    fn stop(&mut self) -> io::Result<Observation> {
        if let (Some(thread), Some(turn)) = (self.server.thread.clone(), self.server.turn.clone()) {
            let _ = self.request(
                "turn/interrupt",
                json!({ "threadId": thread, "turnId": turn }),
            );
        }
        self.lines.close_input();
        let deadline = Instant::now() + STOPPING;
        while Instant::now() < deadline {
            if let Some(end) = self.lines.isolated.try_wait()? {
                return Ok(ended(end));
            }
            let _ = self.pump(POLL);
        }
        self.lines.isolated.kill()?;
        Ok(ended(self.lines.isolated.wait()?))
    }

    fn killer(&self) -> sandbox::Killer {
        self.lines.isolated.killer()
    }

    fn log_file(&mut self) -> Option<PathBuf> {
        self.lines.log_file()
    }

    fn turn_error(&self) -> Option<&str> {
        self.server.failure.as_deref()
    }

    fn usage(&mut self) -> Usage {
        let _ = self.pump_available();
        // a reader that failed takes no further update of the tokens, which leaves the sum short
        let whole = self.server.thread.is_some() && self.lines.check().is_ok();
        Usage {
            tokens: whole.then(|| self.server.tokens()),
            context_at_start: self.server.context_at_start,
            model: self.server.model.clone(),
            harness_version: self.version.clone(),
            seconds: self.started.elapsed().as_secs(),
            limits: self.server.limits.clone(),
        }
    }
}

// The efforts the answer to `model/list` names for the model; `None` where it does not name the model.
fn efforts<'a>(models: &'a Value, model: &str) -> Option<Vec<&'a str>> {
    let mut listed = models["result"]["data"].as_array()?.iter();
    let listed = listed.find(|listed| listed["model"] == model)?;
    let efforts = listed["supportedReasoningEfforts"].as_array()?.iter();
    let efforts = efforts.filter_map(|option| option["reasoningEffort"].as_str());
    Some(efforts.filter(|effort| plain(effort)).collect())
}

fn refused(label: &str, error: &Value) -> String {
    format!("Codex refused {label}: {}", said(error))
}

// Codex names itself in `userAgent` as `<client>/<version> (<platform>)`.
fn harness_version(initialize: &Value) -> Option<String> {
    let agent = initialize["result"]["userAgent"].as_str()?;
    let (_, rest) = agent.split_once('/')?;
    let version = rest.split(' ').next()?;
    crate::harness::plain_version(version).then(|| version.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_class_names_a_model() {
        assert_eq!(codex_model("strong"), Some("gpt-6.2-sol"));
        assert_eq!(codex_model("standard"), Some("gpt-6.1-terra"));
        assert_eq!(codex_model("fast"), Some("gpt-6-luna"));
        assert_eq!(codex_model("huge"), None);
    }

    #[test]
    fn the_version_is_read_from_the_user_agent() {
        let initialize = json!({ "result": { "userAgent": "factory/0.170.0 (Debian 13.0.0; x86_64) ghostty (factory; 0)" } });
        assert_eq!(harness_version(&initialize).as_deref(), Some("0.170.0"));
        assert_eq!(harness_version(&json!({ "result": {} })), None);
    }
}
