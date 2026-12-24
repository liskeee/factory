use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use crate::app_server::{live_question, unreadable_question};
use crate::harness::{Limit, LiveQuestion};

pub(crate) const QUESTION_TOOL: &str = "AskUserQuestion";
const SAID_CHARS: usize = 300;
const COMPACTION: &str = "compact_boundary";
const INPUT: [&str; 3] = [
    "input_tokens",
    "cache_read_input_tokens",
    "cache_creation_input_tokens",
];
const TOKENS: [&str; 4] = [INPUT[0], INPUT[1], INPUT[2], "output_tokens"];
// as Claude Code names them in its own total
const OWN_TOKENS: [&str; 4] = [
    "inputTokens",
    "cacheReadInputTokens",
    "cacheCreationInputTokens",
    "outputTokens",
];

// a call of the question tool by its id: its questions, or what the owner is told of a call the adapter cannot read
type Asked = (String, Result<Vec<LiveQuestion>, String>);

#[derive(Default)]
pub(crate) struct Transcript {
    pub(crate) turns_ended: u32,
    // those the adapter has reported, which no entry takes back
    pub(crate) turns_reported: u32,
    pub(crate) model: Option<String>,
    // the version of Claude Code every entry names
    pub(crate) version: Option<String>,
    // Claude Code's own sentence of a call its login was refused for
    pub(crate) login_refused: Option<String>,
    // and of a call refused at a spent limit, with the reset of the limit where the entry names it
    pub(crate) limited: Option<(String, Option<u64>)>,
    // and of the last turn that ended, where an error of the API ended it
    pub(crate) failure: Option<String>,
    // the input of the first model call of the main conversation, cache included
    pub(crate) context_at_start: Option<u64>,
    // by the message or the request of each model call
    tokens: BTreeMap<String, u64>,
    // compactions that ran, and those whose call the record of model calls tells with its tokens
    compactions: usize,
    compactions_counted: usize,
    // a call was answered whose tokens no file tells, as that of a web search
    uncounted: bool,
    // the message of the last tool call of the main conversation
    called: Option<String>,
    // the total Claude Code writes of itself as it ends
    own_total: Option<u64>,
    asked: Option<Asked>,
    answered: BTreeSet<String>,
}

impl Transcript {
    pub(crate) fn read_main(&mut self, line: &str) {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if self.version.is_none() {
            self.version = record["version"]
                .as_str()
                .filter(|version| crate::harness::plain_version(version))
                .map(str::to_string);
        }
        match record["type"].as_str() {
            Some("system") if record["subtype"] == "turn_duration" => {
                let pending = ["pendingBackgroundAgentCount", "pendingWorkflowCount"]
                    .iter()
                    .any(|pending| record[*pending].as_u64().unwrap_or(0) > 0);
                // an error of the API before it told the end of this turn already, and wrongly where work is pending
                if self.failure.is_none() {
                    self.turns_ended += u32::from(!pending);
                } else if pending && self.turns_ended > self.turns_reported {
                    self.turns_ended -= 1;
                    self.failure = None;
                }
            }
            Some("system") if record["subtype"] == COMPACTION => self.compactions += 1,
            Some("cost-state") => self.own_total = own_total(&record),
            Some("assistant") => {
                // An error of the API ends the turn, mostly with no `turn_duration` behind it. Where the turn goes on,
                // Claude Code writes `tool_use` as the stop reason of the error: behind a tool call, which runs all the
                // same, and where the next try leaves out an image or a document that the API refused. A refusal by the
                // safeguards keeps its own stop reason also behind a tool call, and names the message it cut.
                let goes_on = record["message"]["stop_reason"] == "tool_use"
                    || self
                        .called
                        .as_deref()
                        .is_some_and(|called| record["refusedMessageId"] == called);
                let failed = record["isApiErrorMessage"] == true && !goes_on;
                self.turns_ended += u32::from(failed);
                self.failure = failed.then(|| said(&record, "no reason given"));
                if record["error"] == "authentication_failed" {
                    self.login_refused = Some(said(&record, "authentication failed"));
                }
                // shortcut: a limit of one model alone, whose entry names it as `limit_model`, holds the whole harness,
                // here as on Codex, since the factory knows a limit by harness; keep it by model once works are seen to
                // wait that another model could do
                if record["apiError"] == "usage_limit_reached" {
                    let resets_at = &record["apiErrorParams"]["rate_limit_info"]["resetsAt"];
                    self.limited = Some((said(&record, "no reason given"), resets_at.as_u64()));
                }
                if let Some(model) = record["message"]["model"]
                    .as_str()
                    .filter(|model| plain(model))
                {
                    self.model = Some(model.to_string());
                    // an entry Claude Code wrote itself names no plain model and is no model call
                    if self.context_at_start.is_none() {
                        self.context_at_start = input(&record);
                    }
                }
                if blocks(&record)
                    .iter()
                    .any(|block| block["type"] == "tool_use")
                {
                    self.called = record["message"]["id"].as_str().map(str::to_string);
                }
                self.count(&record);
            }
            Some("user") => {
                self.failure = None;
                for block in blocks(&record) {
                    if block["type"] == "tool_result"
                        && let Some(id) = block["tool_use_id"].as_str()
                    {
                        self.answered.insert(id.to_string());
                    }
                }
            }
            _ => {}
        }
    }

    // what the hook on the question tool was given: the transcript names an open question only after its answer
    pub(crate) fn read_question(&mut self, call: &str) {
        if let Ok(call) = serde_json::from_str::<Value>(call)
            && call["tool_name"] == QUESTION_TOOL
        {
            let id = call["tool_use_id"].as_str().unwrap_or_default().to_string();
            let input = &call["tool_input"];
            // the hook is handed a whole call, so one in another shape does not mend
            let question =
                live_question(input).ok_or_else(|| unreadable_question(QUESTION_TOOL, input));
            self.asked = Some((id, question));
        }
    }

    // a limit that a subagent met does not cut the session: its main conversation goes on or meets the limit itself
    pub(crate) fn read_subagent(&mut self, line: &str) {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if record["type"] == "assistant" {
            self.count(&record);
        } else if record["subtype"] == COMPACTION {
            self.compactions += 1;
        }
    }

    // A line of the record of the model calls that stand in no transcript. Claude Code tells the tokens of a compaction
    // there, and none of a web search, a fetch or a recap. A call cut before its answer has none to tell.
    pub(crate) fn read_call(&mut self, line: &str) {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let call = &record["attachment"];
        let came = &call["came"];
        if let (Some(id), Some(usage)) = (came["requestId"].as_str(), came["usage"].as_object()) {
            self.tokens.insert(id.to_string(), sum(usage, &TOKENS));
            self.compactions_counted += usize::from(call["source"] == "compact");
        } else if came["isAnswered"] == true {
            self.uncounted = true;
        }
    }

    // unknown while a call is known to be missing from it, until Claude Code has told its own total
    pub(crate) fn tokens(&self) -> Option<u64> {
        if self.uncounted || self.compactions > self.compactions_counted {
            return self.own_total;
        }
        Some(self.tokens.values().copied().fold(0, u64::saturating_add))
    }

    pub(crate) fn pending_question(&self) -> Option<&Asked> {
        self.asked
            .as_ref()
            .filter(|(id, _)| !self.answered.contains(id))
    }

    fn count(&mut self, record: &Value) {
        let message = &record["message"];
        let (Some(id), Some(usage)) = (message["id"].as_str(), message["usage"].as_object()) else {
            return;
        };
        self.tokens.insert(id.to_string(), sum(usage, &TOKENS));
    }
}

fn sum(usage: &Map<String, Value>, keys: &[&str]) -> u64 {
    keys.iter()
        .filter_map(|key| usage.get(*key).and_then(Value::as_u64))
        .fold(0, u64::saturating_add)
}

fn input(record: &Value) -> Option<u64> {
    let usage = record["message"]["usage"].as_object()?;
    Some(sum(usage, &INPUT))
}

fn own_total(record: &Value) -> Option<u64> {
    let models = record["modelUsage"].as_object()?.values();
    let totals = models.filter_map(|usage| Some(sum(usage.as_object()?, &OWN_TOKENS)));
    Some(totals.fold(0, u64::saturating_add))
}

fn blocks(record: &Value) -> &[Value] {
    record["message"]["content"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

// The sentence of Claude Code in the entry of a refused call, bounded: the factory shows it to the owner.
fn said(record: &Value, otherwise: &str) -> String {
    let said = blocks(record)
        .iter()
        .find_map(|block| block["text"].as_str());
    said.unwrap_or(otherwise).chars().take(SAID_CHARS).collect()
}

pub(crate) fn limits(status: &str) -> Vec<Limit> {
    let Ok(status) = serde_json::from_str::<Value>(status) else {
        return Vec::new();
    };
    let Some(windows) = status["rate_limits"].as_object() else {
        return Vec::new();
    };
    windows
        .iter()
        .filter(|(window, _)| plain(window))
        .filter_map(|(window, state)| {
            Some(Limit {
                window: window.clone(),
                used_percent: state["used_percentage"].as_f64()?.clamp(0.0, 100.0).round() as u32,
                resets_at: state["resets_at"].as_u64()?,
            })
        })
        .collect()
}

pub(crate) fn plain(word: &str) -> bool {
    !word.is_empty()
        && word.len() <= 100
        && word
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "._-".contains(character))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assistant(id: &str, output: u64, content: &str) -> String {
        format!(
            r#"{{"type":"assistant","message":{{"id":"{id}","model":"claude-haiku-5-5","usage":{{"input_tokens":2,"cache_creation_input_tokens":100,"cache_read_input_tokens":1000,"output_tokens":{output}}},"content":{content}}}}}"#
        )
    }

    #[test]
    fn an_entry_of_a_refused_login_carries_the_sentence_of_claude_code() {
        let mut transcript = Transcript::default();
        transcript.read_main(&assistant("m1", 5, r#"[{"type":"text","text":"hi"}]"#));
        assert_eq!(transcript.login_refused, None);
        // as Claude Code 2.1.332 writes it
        transcript.read_main(r#"{"type":"assistant","message":{"id":"m2","model":"<synthetic>","role":"assistant","usage":{"input_tokens":0,"output_tokens":0},"content":[{"type":"text","text":"Login expired · Please run /login"}]},"error":"authentication_failed","isApiErrorMessage":true}"#);
        assert_eq!(
            transcript.login_refused.as_deref(),
            Some("Login expired · Please run /login")
        );
        assert_eq!(transcript.limited, None, "a login is no limit");
    }

    #[test]
    fn an_entry_of_a_spent_limit_carries_the_sentence_of_claude_code_and_the_reset() {
        // as Claude Code 2.1.356 wrote it once the limit of the week was spent, and once that of one model was
        let week = r#"{"type":"assistant","isApiErrorMessage":true,"error":"rate_limit","apiError":"usage_limit_reached","apiErrorStatus":429,"apiErrorType":"rate_limit_error","apiErrorParams":{"rate_limit_info":{"status":"rejected","resetsAt":1798092000,"rateLimitType":"seven_day"},"limit_kind":"weekly"},"quotaLimits":{"status":"rejected","resetsAt":1798092000,"rateLimitType":"seven_day"},"message":{"model":"<synthetic>","role":"assistant","stop_reason":"stop_sequence","content":[{"type":"text","text":"You've hit your weekly limit · resets 7am (Europe/Warsaw)"}]}}"#;
        let model = week
            .replace("seven_day", "seven_day_overage_included")
            .replace(r#""weekly""#, r#""model","limit_model":"Fable""#)
            .replace("weekly", "Fable");
        let said = "You've hit your weekly limit · resets 7am (Europe/Warsaw)";
        let said_of_model = "You've hit your Fable limit · resets 7am (Europe/Warsaw)";
        // the longest sentence that a reason quotes
        let longest = "é".repeat(300);
        for (entry, limited) in [
            (week.to_string(), Some((said, Some(1_798_092_000)))),
            (model, Some((said_of_model, Some(1_798_092_000)))),
            (
                week.replace(said, &format!("{longest}é")),
                Some((&longest, Some(1_798_092_000))),
            ),
            (week.replace("resetsAt", "until"), Some((said, None))),
            (week.replace("usage_limit_reached", "overloaded"), None),
            (week.replace("apiError\"", "other\""), None),
        ] {
            let mut transcript = Transcript::default();
            transcript.read_subagent(&entry);
            assert_eq!(transcript.limited, None, "a subagent was cut: {entry}");
            transcript.read_main(&entry);
            let limited = limited.map(|(said, resets_at)| (said.to_string(), resets_at));
            assert_eq!(transcript.limited, limited, "{entry}");
            assert_eq!(transcript.login_refused, None, "a limit is no login");
        }
    }

    #[test]
    fn an_api_error_ends_the_turn_once_and_its_sentence_stays_until_the_next_one() {
        let error = r#"{"type":"assistant","isApiErrorMessage":true,"error":"server_error","failedResponseHadNoToolCall":true,"message":{"model":"<synthetic>","content":[{"type":"text","text":"API Error: Overloaded"}]}}"#;
        let end = r#"{"type":"system","subtype":"turn_duration"}"#;
        let request = r#"{"type":"user","message":{"content":"Go on."}}"#;
        let said = Some("API Error: Overloaded");
        let mut transcript = Transcript::default();
        transcript.read_subagent(error);
        assert_eq!(transcript.turns_ended, 0, "a subagent ended the turn");
        for (entry, turns_ended, failure) in [
            (error, 1, said),
            (request, 1, None),
            (error, 2, said),
            // of the same turn: Claude Code writes it behind some of these errors
            (end, 2, said),
            (request, 2, None),
            (&assistant("m1", 5, "[]"), 2, None),
            (end, 3, None),
        ] {
            transcript.read_main(entry);
            let told = (transcript.turns_ended, transcript.failure.as_deref());
            assert_eq!(told, (turns_ended, failure), "{entry}");
        }
    }

    #[test]
    fn an_api_error_in_a_turn_that_goes_on_is_no_end_of_it() {
        // read in the source of Claude Code 2.1.331, not seen in a transcript yet
        for (told, stop_reason, ended) in [
            // a response that broke off behind a tool call, and one that broke off behind text alone
            (r#""apiError":"connection_failed""#, "tool_use", 0),
            (
                r#""apiError":"connection_failed","truncatedAfterOutput":true"#,
                "stop_sequence",
                1,
            ),
            // an image the API refused: the next try leaves it out, or the refusal ended the turn
            (r#""apiError":"media_removed""#, "tool_use", 0),
            (
                r#""apiError":"media_removed","failedResponseHadNoToolCall":true"#,
                "stop_sequence",
                1,
            ),
            // a refusal by the safeguards behind the tool call of the message it names, and one behind text alone
            (r#""refusedMessageId":"m1""#, "refusal", 0),
            (r#""refusedMessageId":"m2""#, "refusal", 1),
        ] {
            let mut transcript = Transcript::default();
            transcript.read_main(&assistant("m1", 5, r#"[{"type":"tool_use","id":"t1"}]"#));
            transcript.read_main(&format!(
                r#"{{"type":"assistant","isApiErrorMessage":true,{told},"message":{{"model":"<synthetic>","stop_reason":"{stop_reason}","content":[]}}}}"#
            ));
            assert_eq!(transcript.turns_ended, ended, "{told}");
            assert_eq!(transcript.failure.is_some(), ended == 1, "{told}");
            transcript.read_main(r#"{"type":"system","subtype":"turn_duration"}"#);
            assert_eq!(transcript.turns_ended, 1, "{told}");
        }
    }

    #[test]
    fn an_api_error_is_no_end_while_work_in_the_background_is_pending() {
        let error = r#"{"type":"assistant","isApiErrorMessage":true,"message":{"model":"<synthetic>","content":[]}}"#;
        for pending in ["pendingBackgroundAgentCount", "pendingWorkflowCount"] {
            let pending = format!(r#"{{"type":"system","subtype":"turn_duration","{pending}":2}}"#);
            let mut transcript = Transcript::default();
            transcript.read_main(error);
            transcript.read_main(&pending);
            assert_eq!(transcript.turns_ended, 0, "{pending}");
            assert_eq!(transcript.failure, None, "{pending}");
            // too late for an end that is reported: taken back, it would hide the next one
            transcript.read_main(error);
            transcript.turns_reported = 1;
            transcript.read_main(&pending);
            assert_eq!(transcript.turns_ended, 1, "{pending}");
        }
    }

    #[test]
    fn one_total_counts_every_message_once_with_cache_reads_and_subagents() {
        let mut transcript = Transcript::default();
        transcript.read_main(&assistant("m1", 5, "[]"));
        transcript.read_main(&assistant("m1", 10, "[]"));
        transcript.read_main(&assistant("m2", 20, "[]"));
        transcript.read_subagent(&assistant("s1", 30, "[]"));
        for pending in ["pendingBackgroundAgentCount", "pendingWorkflowCount"] {
            transcript.read_main(&format!(
                r#"{{"type":"system","subtype":"turn_duration","durationMs":5,"{pending}":1}}"#
            ));
            assert_eq!(transcript.turns_ended, 0, "{pending}");
        }
        transcript.read_main(r#"{"type":"system","subtype":"turn_duration","durationMs":5}"#);
        transcript.read_main("not json");
        assert_eq!(transcript.tokens(), Some(3 * 1102 + 10 + 20 + 30));
        assert_eq!(transcript.turns_ended, 1);
        assert_eq!(transcript.model.as_deref(), Some("claude-haiku-5-5"));
    }

    #[test]
    fn a_total_that_lacks_a_call_is_unknown_until_claude_code_tells_its_own() {
        let call = |source: &str, came: &str| {
            format!(
                r#"{{"type":"attachment","attachment":{{"type":"model_call","source":"{source}",{came}}}}}"#
            )
        };
        let compaction = r#"{"type":"system","subtype":"compact_boundary"}"#;
        let mut transcript = Transcript::default();
        transcript.read_main(&assistant("m1", 5, "[]"));
        // of the main conversation and of a subagent, both told in the one record of model calls
        transcript.read_main(compaction);
        transcript.read_subagent(compaction);
        assert_eq!(transcript.tokens(), None);
        transcript.read_call(&call("compact", r#""sent":{"model":"claude-haiku-5-5"}"#));
        for id in ["r1", "r2"] {
            assert_eq!(transcript.tokens(), None);
            let came = format!(
                r#""came":{{"requestId":"{id}","isAnswered":true,"usage":{{"input_tokens":2000,"output_tokens":20}}}}"#
            );
            transcript.read_call(&call("compact", &came));
        }
        // cut before its answer
        transcript.read_call(&call(
            "compact",
            r#""came":{"requestId":"r3","isAborted":true,"isAnswered":false}"#,
        ));
        transcript.read_call("not json");
        assert_eq!(transcript.tokens(), Some(1107 + 2 * 2020));

        transcript.read_call(&call(
            "WebFetch",
            r#""came":{"requestId":"r4","isAnswered":true}"#,
        ));
        assert_eq!(transcript.tokens(), None);
        transcript.read_main(r#"{"type":"cost-state","modelUsage":{"claude-haiku-5-5":{"inputTokens":1,"outputTokens":20,"cacheReadInputTokens":300,"cacheCreationInputTokens":4000},"claude-sonnet-5-5":{"inputTokens":50000}}}"#);
        assert_eq!(transcript.tokens(), Some(54_321));
    }

    #[test]
    fn a_count_at_the_top_of_the_range_stops_every_sum_there() {
        // a session writes its own transcripts, so a count in them is any number it likes
        let entry = |id: &str| {
            format!(
                r#"{{"type":"assistant","message":{{"id":"{id}","model":"claude-haiku-5-5","usage":{{"input_tokens":{},"cache_read_input_tokens":1,"output_tokens":1}}}}}}"#,
                u64::MAX
            )
        };
        let mut transcript = Transcript::default();
        transcript.read_main(&entry("m1"));
        assert_eq!(transcript.context_at_start, Some(u64::MAX));
        assert_eq!(transcript.tokens(), Some(u64::MAX));
        transcript.read_subagent(&entry("s1"));
        assert_eq!(transcript.tokens(), Some(u64::MAX));
    }

    #[test]
    fn the_context_at_the_start_is_the_input_of_the_first_model_call_of_the_main_conversation() {
        let mut transcript = Transcript::default();
        transcript.read_subagent(&assistant("s1", 30, "[]"));
        transcript.read_main(r#"{"type":"assistant","message":{"id":"m0","model":"<synthetic>","usage":{"input_tokens":0,"output_tokens":0},"content":[]}}"#);
        assert_eq!(transcript.context_at_start, None);
        transcript.read_main(&assistant("m1", 5, "[]"));
        transcript.read_main(
            r#"{"type":"assistant","message":{"id":"m2","model":"claude-haiku-5-5","usage":{"input_tokens":9,"cache_read_input_tokens":5000,"output_tokens":1},"content":[]}}"#,
        );
        assert_eq!(transcript.context_at_start, Some(1102));
    }

    #[test]
    fn a_question_is_pending_until_its_tool_result_arrives() {
        let mut transcript = Transcript::default();
        // as the hook of Claude Code 2.1.355 hands it over; its transcript names the call only after the answer
        let asked = r#"{"hook_event_name":"PreToolUse","tool_name":"AskUserQuestion","tool_input":{"questions":[{"question":"a.txt or b.txt?","options":[{"label":"b.txt"},{"label":"a.txt (Recommended)"}]}]},"tool_use_id":"t1"}"#;
        transcript.read_question(asked);
        transcript.read_question(asked);
        assert_eq!(
            transcript
                .pending_question()
                .map(|(_, question)| question.clone()),
            Some(Ok(vec![LiveQuestion {
                question: "a.txt or b.txt?".into(),
                recommendation: Some("a.txt".into()),
            }]))
        );
        transcript.read_main(
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"a.txt"}]}}"#,
        );
        assert!(transcript.pending_question().is_none());
    }

    #[test]
    fn a_call_of_the_question_tool_in_another_shape_is_pending_as_one_the_adapter_cannot_read() {
        let mut transcript = Transcript::default();
        transcript.read_question("not json");
        assert!(transcript.pending_question().is_none());
        transcript
            .read_question(r#"{"tool_name":"AskUserQuestion","tool_input":{},"tool_use_id":"t1"}"#);
        let unreadable = "the question tool `AskUserQuestion` was called with an input the adapter cannot read: {}";
        assert_eq!(
            transcript.pending_question(),
            Some(&("t1".to_string(), Err(unreadable.to_string())))
        );
    }

    #[test]
    fn the_limit_state_comes_from_the_rate_limits_of_the_status() {
        let status = r#"{"rate_limits":{"seven_day":{"used_percentage":36,"resets_at":1795672800},"five_hour":{"resets_at":1}}}"#;
        assert_eq!(
            limits(status),
            vec![Limit {
                window: "seven_day".into(),
                used_percent: 36,
                resets_at: 1795672800,
            }]
        );
        assert!(limits("{}").is_empty());
        // the example of the status line input in the documentation of Claude Code
        let fractions = r#"{"rate_limits":{"five_hour":{"used_percentage":23.5,"resets_at":1738425600},"seven_day":{"used_percentage":41.2,"resets_at":1738857600}}}"#;
        let shares: Vec<u32> = limits(fractions)
            .iter()
            .map(|limit| limit.used_percent)
            .collect();
        assert_eq!(shares, [24, 41]);
        assert!(
            limits(r#"{"rate_limits":{"seven\n\u001b[31m":{"used_percentage":1,"resets_at":1}}}"#)
                .is_empty()
        );
    }

    #[test]
    fn the_version_is_that_of_the_first_entry_naming_one() {
        let mut transcript = Transcript::default();
        transcript.read_main(r#"{"type":"attachment"}"#);
        transcript.read_main(r#"{"type":"attachment","version":"2.1.339"}"#);
        transcript.read_main(r#"{"type":"user","version":"9.9.9"}"#);
        assert_eq!(transcript.version.as_deref(), Some("2.1.339"));
    }
}
