use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::harness::{Limit, LiveQuestion, OverLimit};

pub(crate) const THREADS: &str = "the threads of the session";
const THREAD_ID: &str = "a thread id of the session";
const THREAD_ID_BYTES: usize = 128;
pub(crate) const ECHOED_ID_BYTES: usize = 64;
pub(crate) const REFUSAL: &str = "refused by the factory";
const RECOMMENDED: &str = "(recommended)";
const SAID_CHARS: usize = 300;
const UNREADABLE_CHARS: usize = 2_000;

#[derive(Debug, Default)]
pub(crate) struct AppServer {
    pub thread: Option<String>,
    pub turn: Option<String>,
    // the last request that was to start a turn or to add to one
    pub turn_request: Option<u64>,
    pub turns_ended: u32,
    pub question: Option<(Value, Vec<LiveQuestion>)>,
    pub model: Option<String>,
    pub limits: Vec<Limit>,
    // Codex's own sentence of a turn it failed as unauthorized
    pub login_refused: Option<String>,
    // and of one it failed at a spent limit
    pub limited: Option<String>,
    // the sentence of the last turn that ended, where it failed
    pub failure: Option<String>,
    // `last.inputTokens` of the first usage notification of the main thread
    pub context_at_start: Option<u64>,
    pub responses: BTreeMap<u64, Value>,
    totals: BTreeMap<String, u64>,
    awaited: Vec<u64>,
    thread_cap: usize,
}

impl AppServer {
    pub fn new(thread_cap: usize) -> AppServer {
        AppServer {
            thread_cap,
            ..AppServer::default()
        }
    }

    pub fn await_response(&mut self, id: u64) {
        self.awaited.push(id);
    }

    pub fn tokens(&self) -> u64 {
        self.totals
            .values()
            .fold(0u64, |total, tokens| total.saturating_add(*tokens))
    }

    pub fn take(&mut self, message: &Value) -> Result<Option<Value>, OverLimit> {
        let method = message["method"].as_str();
        let id = message.get("id").filter(|id| !id.is_null());
        match (method, id) {
            (Some(method), Some(id)) => Ok(self.request(method, id, &message["params"])),
            (Some(method), None) => self.notification(method, &message["params"]).map(|()| None),
            (None, Some(id)) => {
                if let Some(id) = id.as_u64().filter(|id| self.awaited.contains(id)) {
                    self.awaited.retain(|awaited| *awaited != id);
                    self.limits_from(&message["result"]);
                    // no end follows of a turn that was refused; a turn that runs still tells its own
                    if self.turn_request == Some(id)
                        && self.turn.is_none()
                        && let Some(error) = message.get("error")
                    {
                        self.turns_ended += 1;
                        self.failure = Some(said(error));
                    }
                    self.responses.insert(id, message.clone());
                }
                Ok(None)
            }
            (None, None) => Ok(None),
        }
    }

    fn request(&mut self, method: &str, id: &Value, params: &Value) -> Option<Value> {
        if method == "item/tool/requestUserInput"
            && self.question.is_none()
            && let Some(question) = live_question(params)
        {
            self.question = Some((id.clone(), question));
            return None;
        }
        let echoed = id.is_u64() || id.as_str().is_some_and(|id| id.len() <= ECHOED_ID_BYTES);
        echoed.then(|| json!({ "id": id, "error": { "code": -32000, "message": REFUSAL } }))
    }

    fn notification(&mut self, method: &str, params: &Value) -> Result<(), OverLimit> {
        let main = params["threadId"].as_str().is_some() && params["threadId"] == self.main();
        match method {
            "turn/started" if main => {
                self.turn = params["turn"]["id"].as_str().map(str::to_string);
            }
            "turn/completed" if main => {
                self.turn = None;
                self.question = None;
                self.turns_ended += 1;
                let turn = &params["turn"];
                self.failure = (turn["status"] == "failed").then(|| said(&turn["error"]));
                match turn["error"]["codexErrorInfo"].as_str() {
                    Some("unauthorized") => self.login_refused = self.failure.clone(),
                    // shortcut: the name was read in the program of 0.170.0 and not seen on the wire; correct it at the
                    // first real limit
                    // shortcut: Codex may give it as well for a key with no credit left and for a plan without Codex,
                    // which no wait mends. Such a work is tried again and again and asks nobody, as one on the
                    // `provider.quota` of OpenCode is; tell them apart once an account meets one
                    Some("usageLimitExceeded") => self.limited = self.failure.clone(),
                    _ => {}
                }
            }
            "thread/tokenUsage/updated" => {
                if let (Some(thread), Some(total)) = (
                    params["threadId"].as_str(),
                    params["tokenUsage"]["total"]["totalTokens"].as_u64(),
                ) {
                    if thread.len() > THREAD_ID_BYTES {
                        return Err(OverLimit {
                            file: THREAD_ID.into(),
                            limit: THREAD_ID_BYTES as u64,
                        });
                    }
                    if !self.totals.contains_key(thread) && self.totals.len() >= self.thread_cap {
                        return Err(OverLimit {
                            file: THREADS.into(),
                            limit: self.thread_cap as u64,
                        });
                    }
                    if main && !self.totals.contains_key(thread) {
                        self.context_at_start =
                            params["tokenUsage"]["last"]["inputTokens"].as_u64();
                    }
                    let known = self.totals.entry(thread.to_string()).or_default();
                    *known = (*known).max(total);
                }
            }
            "item/started" | "item/completed" if main && self.question.is_none() => {
                let item = &params["item"];
                if item["type"] == "agentMessage"
                    && let Some(question) = asked_in_message(item)
                {
                    self.question = Some((item["id"].clone(), question));
                }
            }
            "account/rateLimits/updated" => self.limits_from(params),
            _ => {}
        }
        Ok(())
    }

    fn main(&self) -> Value {
        self.thread.clone().map_or(Value::Null, Value::String)
    }

    fn limits_from(&mut self, holder: &Value) {
        let snapshot = &holder["rateLimits"];
        if !snapshot.is_object() {
            return;
        }
        for window in ["primary", "secondary"] {
            if let Some(limit) = limit(&snapshot[window]) {
                self.limits.retain(|known| known.window != limit.window);
                self.limits.push(limit);
            }
        }
    }
}

// The sentence of an error of Codex or of an ACP harness, bounded: the factory shows it to the owner.
pub(crate) fn said(error: &Value) -> String {
    let sentence = error["message"].as_str().unwrap_or("no reason given");
    sentence.chars().take(SAID_CHARS).collect()
}

fn limit(window: &Value) -> Option<Limit> {
    let used = window["usedPercent"].as_f64()?;
    let name = match window["windowDurationMins"].as_u64()? {
        300 => "five_hour",
        10_080 => "seven_day",
        // shortcut: the program of 0.170.0 speaks of limits of a day, a month and a year too, and once one of them is
        // spent its reset stays unknown; name its window here once an account is seen to have one
        _ => return None,
    };
    Some(Limit {
        window: name.into(),
        used_percent: used.clamp(0.0, 100.0).round() as u32,
        resets_at: window["resetsAt"].as_u64().unwrap_or_default(),
    })
}

pub(crate) fn live_question(params: &Value) -> Option<Vec<LiveQuestion>> {
    asked(params, "question")
}

// A call of the question tool in another shape, as the owner is told it: the tool and the input that came, bounded.
pub(crate) fn unreadable_question(tool: &str, input: &Value) -> String {
    let shown: String = input.to_string().chars().take(UNREADABLE_CHARS).collect();
    format!("the question tool `{tool}` was called with an input the adapter cannot read: {shown}")
}

fn asked_in_message(item: &Value) -> Option<Vec<LiveQuestion>> {
    asked(item, "title")
}

// Every question of one call, each with its own recommended option; an option is a label or a plain text.
fn asked(holder: &Value, text: &str) -> Option<Vec<LiveQuestion>> {
    let questions: Vec<LiveQuestion> = holder["questions"]
        .as_array()?
        .iter()
        .filter_map(|question| {
            let labels: Vec<&str> = question["options"]
                .as_array()
                .map(|options| {
                    options
                        .iter()
                        .filter_map(|option| option["label"].as_str().or_else(|| option.as_str()))
                        .collect()
                })
                .unwrap_or_default();
            Some(LiveQuestion {
                question: question[text].as_str()?.to_string(),
                recommendation: recommended(&labels),
            })
        })
        .collect();
    (!questions.is_empty()).then_some(questions)
}

fn recommended(labels: &[&str]) -> Option<String> {
    labels
        .iter()
        .find_map(|label| without_marker(label))
        .or_else(|| labels.first().map(|label| label.trim().to_string()))
}

fn without_marker(label: &str) -> Option<String> {
    let at = label.to_ascii_lowercase().find(RECOMMENDED)?;
    let mut label = label.to_string();
    label.replace_range(at..at + RECOMMENDED.len(), "");
    Some(label.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> AppServer {
        let mut server = AppServer::new(3);
        server.thread = Some("main".into());
        server
    }

    fn take(server: &mut AppServer, message: &str) -> Option<Value> {
        server
            .take(&serde_json::from_str(message).unwrap())
            .unwrap()
    }

    #[test]
    fn the_context_at_the_start_is_the_last_input_of_the_first_report_of_the_main_thread() {
        let mut server = session();
        for (thread, input) in [("sub", 7), ("main", 9000), ("main", 12000)] {
            take(
                &mut server,
                &json!({
                    "method": "thread/tokenUsage/updated",
                    "params": { "threadId": thread, "tokenUsage": {
                        "total": { "totalTokens": input + 5 },
                        "last": { "inputTokens": input, "cachedInputTokens": 8000 },
                    } },
                })
                .to_string(),
            );
        }
        assert_eq!(server.context_at_start, Some(9000));
    }

    #[test]
    fn one_total_holds_the_last_report_of_every_thread() {
        let mut server = session();
        for (thread, total) in [
            ("main", 100),
            ("main", 250),
            ("main", 0),
            ("sub", 40),
            ("sub", 70),
        ] {
            take(
                &mut server,
                &format!(
                    r#"{{"method":"thread/tokenUsage/updated","params":{{"threadId":"{thread}","turnId":"t","tokenUsage":{{"total":{{"totalTokens":{total},"inputTokens":0,"cachedInputTokens":0,"cacheWriteInputTokens":0,"outputTokens":0,"reasoningOutputTokens":0}}}}}}}}"#
                ),
            );
        }
        assert_eq!(server.tokens(), 320);
        for thread in ["a", "b"] {
            server
                .take(&json!({
                    "method": "thread/tokenUsage/updated",
                    "params": { "threadId": thread, "tokenUsage": { "total": { "totalTokens": u64::MAX } } },
                }))
                .ok();
        }
        assert_eq!(server.tokens(), u64::MAX);
    }

    #[test]
    fn a_long_thread_id_ends_the_session_and_a_long_request_id_gets_no_reply() {
        let mut server = AppServer::new(256);
        let over = server
            .take(&json!({
                "method": "thread/tokenUsage/updated",
                "params": { "threadId": "t".repeat(129), "tokenUsage": { "total": { "totalTokens": 1 } } },
            }))
            .unwrap_err();
        assert_eq!(over.file, THREAD_ID);
        let reply = server
            .take(&json!({ "id": "i".repeat(65), "method": "x" }))
            .unwrap();
        assert_eq!(reply, None);
        let reply = server
            .take(&json!({ "id": { "forged": true }, "method": "x" }))
            .unwrap();
        assert_eq!(reply, None);
    }

    #[test]
    fn a_window_of_another_length_is_dropped() {
        let mut server = session();
        take(
            &mut server,
            r#"{"method":"account/rateLimits/updated","params":{"rateLimits":{"primary":{"usedPercent":1,"windowDurationMins":7,"resetsAt":1},"secondary":{"usedPercent":2,"windowDurationMins":300,"resetsAt":1}}}}"#,
        );
        assert_eq!(server.limits.len(), 1);
        assert_eq!(server.limits[0].window, "five_hour");
    }

    #[test]
    fn more_threads_than_the_cap_end_the_session() {
        let mut server = session();
        let report = |thread: &str| {
            json!({
                "method": "thread/tokenUsage/updated",
                "params": { "threadId": thread, "tokenUsage": { "total": { "totalTokens": 1 } } },
            })
        };
        for thread in ["a", "b", "c"] {
            server.take(&report(thread)).unwrap();
        }
        server.take(&report("a")).unwrap();
        let over = server.take(&report("d\n\u{1b}[31m")).unwrap_err();
        assert_eq!(
            over.to_string(),
            "the session wrote the threads of the session over the limit of 3 bytes"
        );
    }

    #[test]
    fn only_the_main_thread_ends_a_turn() {
        let mut server = session();
        take(
            &mut server,
            r#"{"method":"turn/started","params":{"threadId":"main","turn":{"id":"t1"}}}"#,
        );
        assert_eq!(server.turn.as_deref(), Some("t1"));
        take(
            &mut server,
            r#"{"method":"turn/completed","params":{"threadId":"sub","turn":{"id":"s1"}}}"#,
        );
        assert_eq!(server.turns_ended, 0);
        take(
            &mut server,
            r#"{"method":"turn/completed","params":{"threadId":"main","turn":{"id":"t1","status":"completed"}}}"#,
        );
        assert_eq!((server.turns_ended, server.turn.clone()), (1, None));
    }

    #[test]
    fn an_error_to_the_request_of_a_turn_ends_it_unless_a_turn_runs() {
        for (request, running, ended) in [(5, None, 1), (5, Some("t1"), 0), (6, None, 0)] {
            let mut server = session();
            server.turn = running.map(str::to_string);
            server.turn_request = Some(request);
            server.await_response(5);
            take(
                &mut server,
                r#"{"id":5,"error":{"code":-32600,"message":"thread not found"}}"#,
            );
            assert_eq!(server.turns_ended, ended, "{request} {running:?}");
            let failure = (ended == 1).then_some("thread not found");
            assert_eq!(server.failure.as_deref(), failure);
        }
    }

    #[test]
    fn a_failed_turn_keeps_its_sentence_and_its_error_names_a_limit_a_login_or_neither() {
        let end = |thread: &str, turn: Value| {
            json!({ "method": "turn/completed", "params": { "threadId": thread, "turn": turn } })
                .to_string()
        };
        let said = Some("Said by Codex.".to_string());
        for (info, limited, login_refused) in [
            (json!("usageLimitExceeded"), &said, &None),
            (json!("unauthorized"), &None, &said),
            (json!("rateLimitExceeded"), &None, &None),
            (
                json!({ "httpConnectionFailed": { "httpStatusCode": 429 } }),
                &None,
                &None,
            ),
            (Value::Null, &None, &None),
        ] {
            let mut server = session();
            let error = json!({ "message": "Said by Codex.", "codexErrorInfo": info });
            let failed = json!({ "id": "t1", "status": "failed", "error": error });
            take(&mut server, &end("sub", failed.clone()));
            assert_eq!(
                (&server.failure, &server.limited, &server.login_refused),
                (&None, &None, &None),
                "{info} of another thread"
            );
            take(&mut server, &end("main", failed));
            assert_eq!(
                (&server.failure, &server.limited, &server.login_refused),
                (&said, limited, login_refused),
                "{info}"
            );
            assert_eq!(server.turns_ended, 1);
            let good = json!({ "id": "t2", "status": "completed", "error": null });
            take(&mut server, &end("main", good));
            assert_eq!(
                server.failure, None,
                "the sentence is that of the last turn"
            );
        }
    }

    #[test]
    fn a_question_is_held_and_every_other_request_is_refused() {
        let mut server = session();
        let held = take(
            &mut server,
            r#"{"id":7,"method":"item/tool/requestUserInput","params":{"threadId":"main","turnId":"t1","itemId":"i","isBlocking":true,"questions":[{"id":"q","header":"Name","question":"hello.txt or hi.txt?","isOther":false,"isSecret":false,"options":[{"label":"hi.txt","description":""},{"label":"hello.txt (Recommended)","description":""}]},{"id":"r","header":"Word","question":"hello or hi?","options":[{"label":"hi (Recommended)"},{"label":"hello"}]}]}}"#,
        );
        assert_eq!(held, None);
        let (id, questions) = server.question.clone().unwrap();
        assert_eq!(id, json!(7));
        let question = |text: &str, recommended: &str| LiveQuestion {
            question: text.into(),
            recommendation: Some(recommended.into()),
        };
        assert_eq!(
            questions,
            [
                question("hello.txt or hi.txt?", "hello.txt"),
                question("hello or hi?", "hi")
            ],
            "one call gives every question, each with its own recommended option"
        );
        for request in [
            r#"{"id":8,"method":"item/commandExecution/requestApproval","params":{}}"#,
            r#"{"id":"r","method":"account/chatgptAuthTokens/refresh","params":{"reason":"unauthorized"}}"#,
        ] {
            let reply = take(&mut server, request).unwrap();
            assert_eq!(reply["error"]["message"], REFUSAL);
            assert!(reply["id"] == json!(8) || reply["id"] == json!("r"));
        }
    }

    #[test]
    fn a_question_asked_without_waiting_rides_on_a_message_of_the_main_thread() {
        let mut server = session();
        take(
            &mut server,
            r#"{"method":"item/completed","params":{"threadId":"sub","turnId":"s1","completedAtMs":1,"item":{"type":"agentMessage","id":"m0","text":"","questions":[{"title":"Not this one?","options":["no"]}]}}}"#,
        );
        assert!(server.question.is_none());
        take(
            &mut server,
            r#"{"method":"item/completed","params":{"threadId":"main","turnId":"t1","completedAtMs":1,"item":{"type":"agentMessage","id":"m1","text":"done","questions":null}}}"#,
        );
        assert!(server.question.is_none());
        take(
            &mut server,
            r#"{"method":"item/completed","params":{"threadId":"main","turnId":"t1","completedAtMs":2,"item":{"type":"agentMessage","id":"m2","text":"","questions":[{"title":"Should the greeting file be named hello.txt or hi.txt?","options":["hello.txt","hi.txt"]}]}}}"#,
        );
        let (id, question) = server.question.clone().unwrap();
        assert_eq!(id, json!("m2"));
        assert_eq!(
            question[0].question,
            "Should the greeting file be named hello.txt or hi.txt?"
        );
        assert_eq!(question[0].recommendation.as_deref(), Some("hello.txt"));
        take(
            &mut server,
            r#"{"method":"item/completed","params":{"threadId":"main","turnId":"t1","completedAtMs":3,"item":{"type":"agentMessage","id":"m3","text":"","questions":[{"title":"Free text?","options":null}]}}}"#,
        );
        assert_eq!(server.question.clone().unwrap().0, json!("m2"));
        server.question = None;
        take(
            &mut server,
            r#"{"method":"item/started","params":{"threadId":"main","turnId":"t1","item":{"type":"agentMessage","id":"m3","text":"","questions":[{"title":"Free text?","options":null}]}}}"#,
        );
        assert_eq!(server.question.clone().unwrap().1[0].recommendation, None);
        for (options, recommended) in [
            (r#"["hi.txt","hello.txt (Recommended)"]"#, "hello.txt"),
            (r#"["hi.txt","hello.txt (recommended)"]"#, "hello.txt"),
            (r#"[" hi.txt ","hello.txt"]"#, "hi.txt"),
        ] {
            server.question = None;
            take(
                &mut server,
                &format!(
                    r#"{{"method":"item/completed","params":{{"threadId":"main","turnId":"t1","item":{{"type":"agentMessage","id":"m4","text":"","questions":[{{"title":"Which?","options":{options}}}]}}}}}}"#
                ),
            );
            assert_eq!(
                server.question.clone().unwrap().1[0]
                    .recommendation
                    .as_deref(),
                Some(recommended)
            );
        }
    }

    #[test]
    fn limit_windows_come_from_a_read_and_from_updates() {
        let mut server = session();
        server.await_response(4);
        take(
            &mut server,
            r#"{"id":4,"result":{"rateLimits":{"primary":{"usedPercent":12.4,"windowDurationMins":300,"resetsAt":1795000000},"secondary":{"usedPercent":40,"windowDurationMins":10080,"resetsAt":1795600000}}}}"#,
        );
        take(
            &mut server,
            r#"{"method":"account/rateLimits/updated","params":{"rateLimits":{"primary":{"usedPercent":15,"windowDurationMins":300,"resetsAt":1795000000},"secondary":null}}}"#,
        );
        let mut windows: Vec<(String, u32)> = server
            .limits
            .iter()
            .map(|limit| (limit.window.clone(), limit.used_percent))
            .collect();
        windows.sort();
        assert_eq!(
            windows,
            vec![("five_hour".into(), 15), ("seven_day".into(), 40)]
        );
        assert!(server.responses.contains_key(&4));
    }

    #[test]
    fn a_response_nobody_awaits_is_dropped() {
        let mut server = session();
        take(&mut server, r#"{"id":9,"result":{}}"#);
        assert!(server.responses.is_empty());
    }
}
