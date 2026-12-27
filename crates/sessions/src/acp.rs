use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sandbox::{Execution, Grant, SESSION_HOME};
use serde_json::{Value, json};

use crate::app_server::{ECHOED_ID_BYTES, REFUSAL, live_question, said, unreadable_question};
use crate::configuration::AcpConfiguration;
use crate::harness::{
    Capability, HarnessSession, LiveQuestion, Observation, OverLimit, Usage, ended, limited,
    no_login,
};
use crate::json_lines::{CAPS, JsonLines};

const PROTOCOL_VERSION: u64 = 1;
const HARNESS: &str = "/factory/harness";
const POLL: Duration = Duration::from_millis(200);
const STOPPING: Duration = Duration::from_secs(10);
const DRAINING: Duration = Duration::from_secs(2);
const ID_BYTES: usize = 128;
const CHILDREN: usize = 256;
const OPEN_CHILDREN: &str = "the open subagents of the session";
const CHILD_ID: &str = "the id of a subagent of the session";
const LOGIN_REQUIRED: i64 = -32000;
// OpenCode starts a turn by itself with what a subagent brought and tells its end to nobody. A prompt joins that turn,
// or starts one, and its answer is the end the adapter can see. A subagent whose own command runs on in the background
// is told as ended too, and runs again once the command is done.
const GO_ON: &str = "No subagent you started is at work now. If one still waits for something it runs in the background, wait for its report in this turn. Otherwise go on with your task, or end your turn if it is done.";
const BETWEEN_TURNS: &str = "the harness takes a remark only between turns";

pub struct Acp {
    pub configuration: AcpConfiguration,
    pub release: PathBuf,
    pub handshake: Duration,
    pub silence: Duration,
    pub rest: Duration,
}

pub struct AcpLaunch<'a> {
    pub first_message: &'a str,
    // none: the session runs on the default model of the harness
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub owner_home: &'a Path,
    pub directory: &'a Path,
    pub home: &'a Path,
    pub private: &'a Path,
    pub skills: Option<&'a Path>,
}

#[derive(Debug, Default)]
struct Agent {
    session: Option<String>,
    prompt: Option<u64>,
    turns_ended: u32,
    login_refused: Option<String>,
    // the names of the errors that say the limit is spent, and the sentence of the one that came
    limit_errors: Vec<String>,
    limited: Option<String>,
    // the sentence of the last turn that ended, where it ended in an error
    failure: Option<String>,
    tokens: Option<u64>,
    question_tool: Option<String>,
    // the method of the notification that tells the state of a subagent, where the configuration names one
    child_update: Option<String>,
    question_call: Option<String>,
    question: Option<(String, Vec<LiveQuestion>)>,
    unreadable: Option<String>,
    responses: BTreeMap<u64, Value>,
    awaited: Vec<u64>,
    // the subagents that have not ended, at any depth, of an agent that tells of them
    // shortcut: OpenCode tells of no command that runs in the background, so the end of a turn counts while one runs,
    // of the main thread or of a subagent, and the texts of the reminder and of `GO_ON` have the session wait for it;
    // count it here once OpenCode tells its end
    children: BTreeSet<String>,
    // the last turn ended while one of them ran, so its end does not count
    held: bool,
}

impl Agent {
    fn in_turn(&self) -> bool {
        self.prompt.is_some() || self.held
    }

    // a turn was held and its last subagent has ended
    fn goes_on(&self) -> bool {
        self.held && self.prompt.is_none() && self.children.is_empty()
    }

    fn take(&mut self, message: &Value) -> Result<Option<Value>, OverLimit> {
        let method = message["method"].as_str();
        let id = message.get("id").filter(|id| !id.is_null());
        match (method, id) {
            (Some(method), Some(id)) => Ok(self.request(method, id, &message["params"])),
            (Some("session/update"), None) => {
                if message["params"]["sessionId"].as_str() == self.session.as_deref() {
                    self.update(&message["params"]["update"]);
                }
                Ok(None)
            }
            (Some(method), None) if self.child_update.as_deref() == Some(method) => {
                self.child(&message["params"]).map(|()| None)
            }
            (None, Some(id)) => {
                if let Some(id) = id.as_u64().filter(|id| self.awaited.contains(id)) {
                    self.awaited.retain(|awaited| *awaited != id);
                    if self.prompt == Some(id) {
                        self.prompt = None;
                        // shortcut: the turn counts where the last subagent ended right before it, though OpenCode
                        // then starts one with what it brought, which the reminder joins; hold it here too once a
                        // session is seen to lose its reminder to this
                        self.held = !self.children.is_empty();
                        if !self.held {
                            self.turns_ended += 1;
                        }
                        self.failure = message.get("error").map(said);
                        if message["error"]["code"] == LOGIN_REQUIRED {
                            self.login_refused = self.failure.clone();
                        }
                        let named = &message["error"]["data"]["errorName"];
                        if self.limit_errors.iter().any(|error| named == error) {
                            self.limited = self.failure.clone();
                        }
                        let total = message["result"]["usage"]["totalTokens"].as_u64();
                        self.tokens = self
                            .tokens
                            .zip(total)
                            .map(|(sum, turn)| sum.saturating_add(turn));
                    } else {
                        self.responses.insert(id, message.clone());
                    }
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    fn request(&mut self, method: &str, id: &Value, params: &Value) -> Option<Value> {
        let echoed = id.is_u64() || id.as_str().is_some_and(|id| id.len() <= ECHOED_ID_BYTES);
        if !echoed {
            return None;
        }
        if method == "session/request_permission" {
            return Some(
                json!({ "jsonrpc": "2.0", "id": id, "result": { "outcome": allowed(params) } }),
            );
        }
        // the code of an unknown method: an agent may end its prompt in this error, which is no sign of a login
        Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": REFUSAL } }))
    }

    // Of what comes about a subagent its status alone is read: only the main thread asks.
    fn child(&mut self, params: &Value) -> Result<(), OverLimit> {
        let over = |file: &str, limit: usize| OverLimit {
            file: file.into(),
            limit: limit as u64,
        };
        let ours =
            self.session.is_some() && params["rootSessionId"].as_str() == self.session.as_deref();
        let Some(child) = params["childSessionId"]
            .as_str()
            .filter(|_| ours && params["type"] == "status")
        else {
            return Ok(());
        };
        if child.len() > ID_BYTES {
            return Err(over(CHILD_ID, ID_BYTES));
        }
        match params["status"].as_str() {
            Some("created" | "running") => {
                self.children.insert(child.to_string());
            }
            Some("completed" | "interrupted" | "failed") => {
                self.children.remove(child);
            }
            _ => {}
        }
        if self.children.len() > CHILDREN {
            return Err(over(OPEN_CHILDREN, CHILDREN));
        }
        Ok(())
    }

    fn update(&mut self, update: &Value) {
        let Some(tool) = self.question_tool.clone() else {
            return;
        };
        if !matches!(
            update["sessionUpdate"].as_str(),
            Some("tool_call" | "tool_call_update")
        ) {
            return;
        }
        let Some(call) = update["toolCallId"]
            .as_str()
            .filter(|call| call.len() <= ID_BYTES)
        else {
            return;
        };
        if update["title"].as_str() == Some(tool.as_str()) {
            self.question_call = Some(call.to_string());
        }
        if self.question.is_some() || self.question_call.as_deref() != Some(call) {
            return;
        }
        let input = &update["rawInput"];
        match live_question(input) {
            Some(question) => self.question = Some((call.to_string(), question)),
            // a call starts with an empty input; one that came in another shape does not mend on a repeat
            None if !input.is_null() && *input != json!({}) => {
                self.unreadable = Some(unreadable_question(&tool, input));
            }
            None => {}
        }
    }
}

fn allowed(params: &Value) -> Value {
    let options = params["options"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    ["allow_once", "allow_always"]
        .iter()
        .find_map(|kind| {
            options.iter().find(|option| {
                option["kind"] == *kind
                    && option["optionId"]
                        .as_str()
                        .is_some_and(|id| id.len() <= ECHOED_ID_BYTES)
            })
        })
        .map_or_else(
            || json!({ "outcome": "cancelled" }),
            |option| json!({ "outcome": "selected", "optionId": option["optionId"] }),
        )
}

fn option(response: &Value, category: &str) -> Option<(String, Option<String>)> {
    let options = response["result"]["configOptions"].as_array()?;
    let option = options
        .iter()
        .find(|option| option["category"] == category)?;
    Some((
        option["id"].as_str()?.to_string(),
        option["currentValue"].as_str().map(str::to_string),
    ))
}

// the version the harness gives of itself at the start, bounded like an id
fn harness_version(initialize: &Value) -> Option<String> {
    initialize["result"]["agentInfo"]["version"]
        .as_str()
        .filter(|version| crate::harness::plain_version(version))
        .map(str::to_string)
}

fn written(path: &Path, content: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)
}

pub struct AcpSession {
    lines: JsonLines,
    agent: Agent,
    title: String,
    // the capability that asks the harness for the news of its subagents
    news: Option<String>,
    // once the harness has taken it
    model: Option<String>,
    version: Option<String>,
    next_id: u64,
    turns_reported: u32,
    question_reported: Option<String>,
    started: Instant,
    handshake: Duration,
    silence: Duration,
    rest: Duration,
}

impl AcpSession {
    pub fn start(
        harness: &Acp,
        launch: &AcpLaunch,
        mut execution: Execution,
    ) -> io::Result<AcpSession> {
        let configuration = &harness.configuration;
        for (file, content) in &configuration.files {
            written(&launch.home.join(file), content.as_bytes())?;
        }
        for directory in &configuration.directories {
            fs::create_dir_all(launch.home.join(directory))?;
        }
        for place in &configuration.login {
            execution.grants.push(Grant::writable(
                launch.owner_home.join(place),
                Path::new(SESSION_HOME).join(place),
            ));
        }
        fs::create_dir_all(launch.private)?;
        let release = Path::new(HARNESS).join(&configuration.name);
        execution
            .grants
            .push(Grant::read_only(&harness.release, &release));
        if let (Some(skills), Some(place)) = (launch.skills, &configuration.skills) {
            execution.grants.push(Grant::read_only(
                skills,
                Path::new(SESSION_HOME).join(place),
            ));
        }
        execution.environment.extend(
            configuration
                .environment
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string())),
        );
        if let Some(mediation) = execution.mediation.as_mut() {
            mediation
                .refused
                .extend(configuration.refused.iter().map(|host| host.to_string()));
        }
        execution.program = release.join(&configuration.program);
        execution.arguments = configuration.arguments.clone();
        execution.directory = launch.directory.to_path_buf();
        let log = launch.private.join(format!("{}.log", configuration.name));
        Ok(AcpSession {
            lines: JsonLines::start(&execution, log, CAPS)?,
            agent: Agent {
                question_tool: configuration.question_tool.clone(),
                child_update: configuration
                    .subagents
                    .as_ref()
                    .map(|news| news.notification.clone()),
                limit_errors: configuration.limit_errors.clone(),
                tokens: configuration
                    .capabilities()
                    .contains(&Capability::TokenUsage)
                    .then_some(0),
                ..Agent::default()
            },
            title: configuration.title.clone(),
            news: configuration
                .subagents
                .as_ref()
                .map(|news| news.capability.clone()),
            model: None,
            version: None,
            next_id: 0,
            turns_reported: 0,
            question_reported: None,
            started: Instant::now(),
            handshake: harness.handshake,
            silence: harness.silence,
            rest: harness.rest,
        })
    }

    // The handshake, up to the first message. The caller has the session before it, so the session can be ended while
    // it waits for an answer, and one that fails here is still ended and confirmed.
    pub fn begin(&mut self, launch: &AcpLaunch) -> io::Result<()> {
        self.handshake(launch)
            .or_else(|error| self.lines.failed_start(error))
    }

    fn handshake(&mut self, launch: &AcpLaunch) -> io::Result<()> {
        let mut capabilities = json!({
            "fs": { "readTextFile": false, "writeTextFile": false },
            "terminal": false,
        });
        if let Some(news) = &self.news {
            capabilities["_meta"] = json!({ news.as_str(): true });
        }
        let initialize = self.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "clientCapabilities": capabilities,
                "clientInfo": { "name": "factory", "version": env!("CARGO_PKG_VERSION") },
            }),
        )?;
        let initialize = self.answer(initialize, "the start")?;
        if initialize["result"]["protocolVersion"].as_u64() != Some(PROTOCOL_VERSION) {
            return Err(self.said("speaks another version of the protocol"));
        }
        self.version = harness_version(&initialize);
        let session = self.request(
            "session/new",
            json!({ "cwd": launch.directory, "mcpServers": [] }),
        )?;
        let session = self.answer(session, "the session")?;
        let id = session["result"]["sessionId"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= ID_BYTES)
            .ok_or_else(|| self.said("started a session with no id"))?
            .to_string();
        self.agent.session = Some(id.clone());
        let mut options = session;
        for (category, label, value) in [
            ("model", "model", launch.model),
            ("thought_level", "effort", launch.effort),
        ] {
            let Some(value) = value else {
                continue;
            };
            let (option, mut current) = option(&options, category)
                .ok_or_else(|| self.said(&format!("offers no choice of {label}")))?;
            if current.as_deref() != Some(value) {
                let chosen = self.request(
                    "session/set_config_option",
                    json!({ "sessionId": id, "configId": option, "value": value }),
                )?;
                options = self.answer(chosen, &format!("the {label}"))?;
                current = self::option(&options, category).and_then(|(_, current)| current);
            }
            if current.as_deref() != Some(value) {
                return Err(io::Error::other(format!(
                    "{} did not take the {label} {value}",
                    self.title
                )));
            }
        }
        self.model = launch.model.map(|model| {
            [Some(model), launch.effort]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ")
        });
        self.prompt(launch.first_message)
    }

    fn said(&self, what: &str) -> io::Error {
        io::Error::other(format!("{} {what}", self.title))
    }

    fn request(&mut self, method: &str, params: Value) -> io::Result<u64> {
        self.next_id += 1;
        let id = self.next_id;
        self.agent.awaited.push(id);
        self.lines.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))?;
        Ok(id)
    }

    fn answer(&mut self, id: u64, label: &str) -> io::Result<Value> {
        let deadline = Instant::now() + self.handshake;
        loop {
            if let Some(response) = self.agent.responses.remove(&id) {
                let Some(error) = response.get("error") else {
                    return Ok(response);
                };
                if error["code"] == LOGIN_REQUIRED {
                    return Err(no_login(&self.title, Some(&said(error))));
                }
                return Err(self.said(&format!("refused {label}: {}", said(error))));
            }
            self.lines.still_starts()?;
            if Instant::now() > deadline {
                return Err(self.said(&format!("did not answer {label} in time")));
            }
            if let Some(end) = self.lines.isolated.try_wait()? {
                // the answer may still stand behind other output
                self.pump_until_closed()?;
                if self.agent.responses.contains_key(&id) {
                    continue;
                }
                return Err(self.said(&format!("ended before it answered {label}: {}", end.exit)));
            }
            self.pump(POLL)?;
        }
    }

    fn prompt(&mut self, text: &str) -> io::Result<()> {
        if self.agent.prompt.is_some() {
            return Err(io::Error::other(BETWEEN_TURNS));
        }
        let session = self.agent.session.clone();
        let prompt = self.request(
            "session/prompt",
            json!({ "sessionId": session, "prompt": [{ "type": "text", "text": text }] }),
        )?;
        self.agent.prompt = Some(prompt);
        Ok(())
    }

    fn take(&mut self, message: Option<Value>) -> io::Result<bool> {
        let Some(message) = message else {
            return Ok(false);
        };
        match self.agent.take(&message) {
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

impl HarnessSession for AcpSession {
    fn observe(&mut self) -> io::Result<Observation> {
        loop {
            self.lines.check()?;
            if let Some(said) = &self.agent.login_refused {
                return Err(no_login(&self.title, Some(said)));
            }
            if let Some(problem) = self.agent.unreadable.take() {
                return Ok(Observation::Unreadable(problem));
            }
            // a question wins over the end of its turn: Antigravity ends the turn as it asks
            if let Some((call, question)) = &self.agent.question
                && self.question_reported.as_ref() != Some(call)
            {
                let question = question.clone();
                self.question_reported = Some(call.clone());
                return Ok(Observation::Question(question));
            }
            if let Some(said) = &self.agent.limited {
                let reason = format!("{} has reached its usage limit: {said}", self.title);
                return Err(limited(reason, None));
            }
            if self.agent.turns_ended > self.turns_reported {
                self.turns_reported += 1;
                return Ok(Observation::TurnEnded);
            }
            if let Some(end) = self.lines.isolated.try_wait()? {
                self.pump_until_closed()?;
                // the answer that names the limit or the login may have stood behind other output
                if self.agent.limited.is_some() || self.agent.login_refused.is_some() {
                    continue;
                }
                return Ok(ended(end));
            }
            if self.lines.isolated.stop_asked() {
                return Ok(Observation::StopAsked);
            }
            // OpenCode sends nothing of the step a prompt comes into, a question neither, so it is not prompted at work
            // shortcut: a step that is silent for longer than the rest still loses its question; wait for the end of
            // the turn that OpenCode starts by itself once it tells it
            if self.agent.goes_on() && self.lines.quiet() > self.rest {
                self.prompt(GO_ON)?;
            }
            if self.lines.quiet() > self.silence {
                return Ok(Observation::Silent);
            }
            self.pump(POLL)?;
        }
    }

    fn remark(&mut self, text: &str) -> io::Result<()> {
        self.prompt(text)
    }

    fn stop(&mut self) -> io::Result<Observation> {
        if self.agent.in_turn() {
            let session = self.agent.session.clone();
            let _ = self.lines.send(&json!({
                "jsonrpc": "2.0",
                "method": "session/cancel",
                "params": { "sessionId": session },
            }));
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
        self.agent.failure.as_deref()
    }

    fn usage(&mut self) -> Usage {
        let _ = self.pump_available();
        let started = self.agent.session.is_some();
        Usage {
            // inside a turn the sum of the turns that ended is no total of the session
            tokens: self
                .agent
                .tokens
                .filter(|_| started && !self.agent.in_turn()),
            // ACP reports no usage per model call, whatever `usage_update` carries (ticket 59)
            context_at_start: None,
            model: self.model.clone(),
            harness_version: self.version.clone(),
            seconds: self.started.elapsed().as_secs(),
            limits: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent() -> Agent {
        Agent {
            session: Some("ses_1".into()),
            question_tool: Some("question".into()),
            child_update: Some("kilo/child".into()),
            tokens: Some(0),
            ..Agent::default()
        }
    }

    fn take(agent: &mut Agent, message: &str) -> Option<Value> {
        agent.take(&serde_json::from_str(message).unwrap()).unwrap()
    }

    fn status(child: &str, status: &str) -> Value {
        json!({ "jsonrpc": "2.0", "method": "kilo/child", "params": {
            "rootSessionId": "ses_1", "childSessionId": child, "parentSessionId": "ses_1",
            "depth": 1, "type": "status", "status": status,
        } })
    }

    // one turn of the agent, in which the subagents came to these states: the turns that count, and whether one waits
    fn turn(agent: &mut Agent, states: &[(&str, &str)]) -> (u32, bool) {
        agent.awaited.push(4);
        agent.prompt = Some(4);
        for (child, state) in states {
            agent.take(&status(child, state)).unwrap();
        }
        take(agent, r#"{"jsonrpc":"2.0","id":4,"result":{}}"#);
        (agent.turns_ended, agent.held)
    }

    #[test]
    fn a_prompt_response_ends_the_turn_and_adds_its_usage() {
        let mut agent = agent();
        agent.awaited.extend([4, 5]);
        agent.prompt = Some(4);
        take(
            &mut agent,
            r#"{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn","usage":{"inputTokens":433,"outputTokens":3,"totalTokens":7622,"cachedReadTokens":7168}}}"#,
        );
        assert_eq!(
            (agent.turns_ended, agent.tokens, agent.prompt),
            (1, Some(7622), None)
        );
        agent.prompt = Some(5);
        take(
            &mut agent,
            r#"{"jsonrpc":"2.0","id":5,"error":{"code":-32603,"message":"Internal error"}}"#,
        );
        assert_eq!(
            (agent.turns_ended, agent.tokens),
            (2, None),
            "one turn with no usage makes the usage of the session unknown"
        );
        agent.awaited.push(6);
        agent.prompt = Some(6);
        take(
            &mut agent,
            r#"{"jsonrpc":"2.0","id":6,"result":{"stopReason":"end_turn","usage":{"totalTokens":5}}}"#,
        );
        assert_eq!((agent.turns_ended, agent.tokens), (3, None));
        assert_eq!(agent.login_refused, None);
        agent.awaited.push(7);
        agent.prompt = Some(7);
        take(
            &mut agent,
            r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32000,"message":"Authentication required: provider authentication required","data":{}}}"#,
        );
        assert_eq!(
            agent.login_refused.as_deref(),
            Some("Authentication required: provider authentication required")
        );
        take(&mut agent, r#"{"jsonrpc":"2.0","id":9,"result":{}}"#);
        assert!(agent.responses.is_empty());
    }

    #[test]
    fn a_prompt_that_ends_in_an_error_keeps_its_sentence_and_a_named_error_alone_is_the_limit() {
        let quota = r#"{"code":-32603,"message":"Internal error: spent","data":{"service":"session","errorName":"provider.quota"}}"#;
        let spent = Some("Internal error: spent".to_string());
        for (error, limited) in [
            (quota.to_string(), spent.clone()),
            (quota.replace("quota", "quota.day"), None),
            (quota.replace("quota", "Quota"), None),
            (quota.replace(r#""provider.quota""#, "7"), None),
            (
                r#"{"code":-32603,"message":"Internal error: spent"}"#.into(),
                None,
            ),
        ] {
            let mut agent = Agent {
                limit_errors: vec!["provider.quota".into()],
                prompt: Some(4),
                awaited: vec![4, 5],
                ..agent()
            };
            let answer = format!(r#"{{"jsonrpc":"2.0","id":4,"error":{error}}}"#);
            take(&mut agent, &answer);
            assert_eq!(
                (agent.turns_ended, &agent.failure, &agent.limited),
                (1, &spent, &limited),
                "{error}"
            );
            agent.prompt = Some(5);
            take(
                &mut agent,
                r#"{"jsonrpc":"2.0","id":5,"result":{"stopReason":"end_turn"}}"#,
            );
            assert_eq!(agent.failure, None, "the sentence is that of the last turn");
        }
        let mut agent = Agent {
            prompt: Some(4),
            awaited: vec![4],
            ..agent()
        };
        let long = quota.replace("Internal error: spent", &"\u{e9}".repeat(301));
        take(&mut agent, &format!(r#"{{"id":4,"error":{long}}}"#));
        assert_eq!(agent.failure, Some("\u{e9}".repeat(300)));
        assert_eq!(agent.limited, None, "the configuration names no error");
    }

    #[test]
    fn a_permission_is_allowed_once_and_every_other_request_is_refused() {
        let mut agent = agent();
        let reply = take(
            &mut agent,
            r#"{"jsonrpc":"2.0","id":0,"method":"session/request_permission","params":{"sessionId":"ses_1","toolCall":{"toolCallId":"c"},"options":[{"optionId":"always","kind":"allow_always","name":"Always"},{"optionId":"once","kind":"allow_once","name":"Once"},{"optionId":"reject","kind":"reject_once","name":"Reject"}]}}"#,
        )
        .unwrap();
        assert_eq!(
            reply["result"]["outcome"],
            json!({ "outcome": "selected", "optionId": "once" })
        );
        let reply = take(
            &mut agent,
            r#"{"jsonrpc":"2.0","id":1,"method":"session/request_permission","params":{"options":[{"optionId":"reject","kind":"reject_once"}]}}"#,
        )
        .unwrap();
        assert_eq!(reply["result"]["outcome"]["outcome"], "cancelled");
        let reply = take(
            &mut agent,
            r#"{"jsonrpc":"2.0","id":"t","method":"terminal/create","params":{}}"#,
        )
        .unwrap();
        assert_eq!(
            reply["error"],
            json!({ "code": -32601, "message": REFUSAL })
        );
        let long = format!(
            r#"{{"jsonrpc":"2.0","id":"{}","method":"fs/read_text_file"}}"#,
            "i".repeat(65)
        );
        assert_eq!(take(&mut agent, &long), None);
    }

    #[test]
    fn a_call_of_the_named_tool_with_questions_is_a_live_question() {
        let mut agent = agent();
        take(
            &mut agent,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ses_1","update":{"sessionUpdate":"tool_call","toolCallId":"c1","title":"bash","kind":"execute","rawInput":{"questions":[{"question":"Not this?","options":[]}]}}}}"#,
        );
        assert!(agent.question.is_none());
        take(
            &mut agent,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"other","update":{"sessionUpdate":"tool_call","toolCallId":"c2","title":"question","kind":"other","rawInput":{"questions":[{"question":"Not this either?","options":[]}]}}}}"#,
        );
        assert!(agent.question.is_none());
        take(
            &mut agent,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ses_1","update":{"sessionUpdate":"tool_call","toolCallId":"c3","title":"question","kind":"other","status":"pending","rawInput":{}}}}"#,
        );
        assert!(agent.question.is_none());
        take(
            &mut agent,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ses_1","update":{"sessionUpdate":"tool_call_update","toolCallId":"c3","status":"in_progress","title":"Asked 1 question","rawInput":{"questions":[{"question":"hello.txt or hi.txt?","header":"Name","options":[{"label":"hi.txt","description":""},{"label":"hello.txt (Recommended)","description":""}]}]}}}}"#,
        );
        let (call, question) = agent.question.clone().unwrap();
        assert_eq!(call, "c3");
        assert_eq!(question[0].question, "hello.txt or hi.txt?");
        assert_eq!(question[0].recommendation.as_deref(), Some("hello.txt"));
        assert!(
            agent.unreadable.is_none(),
            "an empty input is a call that only started"
        );
    }

    #[test]
    fn a_call_of_the_named_tool_in_another_shape_is_unreadable() {
        let mut agent = agent();
        take(
            &mut agent,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ses_1","update":{"sessionUpdate":"tool_call","toolCallId":"c1","title":"question","rawInput":{"prompt":"hello.txt or hi.txt?","choices":["hello.txt","hi.txt"]}}}}"#,
        );
        assert!(agent.question.is_none());
        assert_eq!(
            agent.unreadable.as_deref(),
            Some(
                r#"the question tool `question` was called with an input the adapter cannot read: {"choices":["hello.txt","hi.txt"],"prompt":"hello.txt or hi.txt?"}"#
            )
        );
    }

    #[test]
    fn a_question_outlives_the_end_of_its_turn_and_its_options_may_be_plain_text() {
        let mut agent = agent();
        agent.question_tool = Some("Run ask_question".into());
        agent.awaited.push(6);
        agent.prompt = Some(6);
        take(
            &mut agent,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ses_1","update":{"sessionUpdate":"tool_call","toolCallId":"call_6544975712564083069","name":"ask_question","status":"pending","kind":"other","title":"Run ask_question","rawInput":{"questions":[{"is_multi_select":false,"options":["(Recommended) hello.txt","hi.txt"],"question":"Is the greeting file named hello.txt or hi.txt?"}]}}}}"#,
        );
        take(
            &mut agent,
            r#"{"jsonrpc":"2.0","id":6,"result":{"stopReason":"end_turn","usage":{"totalTokens":13111}}}"#,
        );
        assert_eq!(agent.turns_ended, 1);
        let (_, question) = agent.question.clone().unwrap();
        assert_eq!(
            question[0].question,
            "Is the greeting file named hello.txt or hi.txt?"
        );
        assert_eq!(question[0].recommendation.as_deref(), Some("hello.txt"));
    }

    #[test]
    fn an_option_is_found_by_its_category() {
        let response = json!({ "result": { "configOptions": [
            { "id": "mode", "category": "mode", "currentValue": "build" },
            { "id": "model", "category": "model", "currentValue": "openai/gpt-6-luna" },
        ] } });
        assert_eq!(
            option(&response, "model"),
            Some(("model".into(), Some("openai/gpt-6-luna".into())))
        );
        assert_eq!(option(&response, "thought_level"), None);
        assert_eq!(option(&json!({ "result": {} }), "model"), None);
    }

    #[test]
    fn a_turn_that_ends_while_a_subagent_runs_is_held_and_one_after_the_last_has_ended_counts() {
        for end in ["completed", "interrupted", "failed"] {
            for open in ["created", "running"] {
                let mut agent = agent();
                assert_eq!(turn(&mut agent, &[("a", open)]), (0, true), "{open}");
                assert!(!agent.goes_on());
                agent.take(&status("a", end)).unwrap();
                assert!(agent.goes_on(), "{end}");
                assert_eq!(turn(&mut agent, &[]), (1, false), "{end}");
            }
        }
        let mut agent = agent();
        let ended = [("a", "created"), ("a", "running"), ("a", "completed")];
        assert_eq!(turn(&mut agent, &ended), (1, false));
        assert!(!agent.goes_on(), "no turn was held");
    }

    #[test]
    fn every_subagent_has_to_end_also_one_inside_another_and_one_that_runs_again() {
        let mut agent = agent();
        let both = [("a", "running"), ("b", "running")];
        assert_eq!(turn(&mut agent, &both), (0, true));
        agent.take(&status("a", "completed")).unwrap();
        assert!(!agent.goes_on(), "the one inside it still runs");
        agent.take(&status("a", "running")).unwrap();
        agent.take(&status("b", "completed")).unwrap();
        assert!(!agent.goes_on(), "it got a follow-up");
        agent.take(&status("a", "completed")).unwrap();
        assert!(agent.goes_on());
        assert_eq!(
            turn(&mut agent, &[("c", "created")]),
            (0, true),
            "the turn that went on started another"
        );
        agent.take(&status("c", "failed")).unwrap();
        assert!(agent.goes_on());
        assert_eq!(turn(&mut agent, &[]), (1, false));
    }

    #[test]
    fn a_status_of_no_subagent_of_the_session_changes_nothing_and_one_past_a_cap_ends_it() {
        let mut agent = agent();
        for (field, value) in [
            ("rootSessionId", json!("ses_2")),
            ("rootSessionId", Value::Null),
            ("childSessionId", Value::Null),
            ("childSessionId", json!(7)),
            ("type", json!("update")),
            ("status", json!("paused")),
        ] {
            let mut other = status("a", "running");
            other["params"][field] = value;
            assert_eq!(agent.take(&other).unwrap(), None);
            assert!(agent.children.is_empty(), "{other}");
        }
        assert_eq!(turn(&mut agent, &[]), (1, false));

        let mut early = Agent {
            child_update: agent.child_update.clone(),
            ..Agent::default()
        };
        let mut rootless = status("a", "running");
        rootless["params"]["rootSessionId"].take();
        early.take(&rootless).unwrap();
        assert!(early.children.is_empty(), "no session has begun");

        let mut unasked = self::agent();
        unasked.child_update = None;
        assert_eq!(turn(&mut unasked, &[("a", "running")]), (1, false));

        let long = "c".repeat(ID_BYTES);
        agent.take(&status(&long, "running")).unwrap();
        agent.take(&status(&long, "completed")).unwrap();
        let over = agent.take(&status(&format!("{long}c"), "running"));
        assert_eq!(over.unwrap_err().limit, ID_BYTES as u64);
        for child in 0..CHILDREN {
            agent.take(&status(&child.to_string(), "running")).unwrap();
        }
        agent.take(&status("0", "running")).unwrap();
        let over = agent.take(&status("one more", "running"));
        assert_eq!(over.unwrap_err().limit, CHILDREN as u64);
    }
}
