use std::fs;
use std::path::{Path, PathBuf};

use crate::support::Factory;
use crate::throwaway;
use crate::throwaway::{branch_log, file, logs, prepare, reported_context, sessions_ended};

const HARNESS: &str = "claude-code";

struct Harness {
    program: PathBuf,
}

fn harness() -> Option<Harness> {
    match std::env::var_os("FACTORY_CLAUDE_CODE").filter(|value| !value.is_empty()) {
        Some(program) if Path::new(&program).is_file() => Some(Harness {
            program: program.into(),
        }),
        _ => {
            eprintln!(
                "skipped: FACTORY_CLAUDE_CODE must name the Claude Code program; the sessions run on the login of the installed harness"
            );
            None
        }
    }
}

fn start(name: &str) -> Option<Factory> {
    let harness = harness()?;
    let factory = Factory::start_processes(name)?;
    let location = harness.program.display().to_string();
    factory.ok(&["harness", "program", HARNESS, &location]);
    prepare(&factory, "Claude Code");
    Some(factory)
}

#[test]
fn the_build_flow_runs_on_claude_code_inside_the_isolation() {
    let Some(factory) = start("claude-build") else {
        return;
    };
    factory.note("The owner files a build work for the throwaway repository on Claude Code.");
    let run = file(
        &factory,
        HARNESS,
        "build",
        "Add the name Grace to names.txt, keeping the names in alphabetical order.",
    );
    let (engine, executor) = logs(&factory);
    assert!(
        run.stdout.contains("stopped at open-pull-request"),
        "{}{}\n{engine}\n{executor}",
        run.stdout,
        run.stderr
    );
    let names = factory.git(
        "state/factory/works/w1/repositories/tiny",
        &["show", "factory/main/w1:names.txt"],
    );
    assert_eq!(names, "Ada\nGrace\nLinus\nMargaret\n");
    let history = branch_log(&factory);
    factory.attach("commits of the work's branch", &history);
    let show = factory.ok(&["work", "show", "w1"]);
    let plan = factory.ok(&["work", "read", "w1", "steps/plan.md"]);
    assert!(plan.contains("tiny-plan"), "{plan}");
    let files = factory.ok(&["work", "files", "w1"]);
    if files.contains("steps/review.md") {
        factory.ok(&["work", "read", "w1", "steps/review.md"]);
    }
    assert!(show.contains("recorded commit: tiny "), "{show}");
    assert!(sessions_ended(&engine) >= 3, "{engine}");
    assert!(engine.contains(" tokens, model claude-"), "{engine}");
    assert!(!engine.contains("unknown tokens"), "{engine}");
}

#[test]
fn a_reminder_reaches_a_running_session_and_subagents_count_in_one_total() {
    let Some(factory) = start("claude-reminder") else {
        return;
    };
    factory.note("The owner files a one-step work whose request holds the result file back until the factory speaks.");
    let run = file(
        &factory,
        HARNESS,
        "once",
        "Use the Agent tool once: ask a subagent to list the files of the repository tiny. \
         Write the names it reports to steps/files.md. Then end your turn without writing the result file \
         and wait, because the factory sends you one more message.",
    );
    let (engine, executor) = logs(&factory);
    assert!(
        run.stdout.contains("stopped at open-pull-request"),
        "{}{}\n{engine}\n{executor}",
        run.stdout,
        run.stderr
    );
    assert!(
        executor.contains("w1 Note visit 1: reminded of the result file"),
        "{executor}"
    );
    let listed = factory.ok(&["work", "read", "w1", "steps/files.md"]);
    assert!(listed.contains("names.txt"), "{listed}");
    let home = factory.path("state/factory/works/w1/session/home/.claude/projects/-factory-folder");
    let subagents: Vec<_> = fs::read_dir(&home)
        .unwrap()
        .flatten()
        .filter_map(|entry| fs::read_dir(entry.path().join("subagents")).ok())
        .flat_map(|entries| entries.flatten())
        .collect();
    assert!(
        !subagents.is_empty(),
        "no subagent transcript in {}",
        home.display()
    );
    assert_eq!(sessions_ended(&engine), 1, "{engine}");
    let reported = engine
        .lines()
        .find_map(|line| {
            line.split(", ")
                .find_map(|part| part.strip_suffix(" tokens"))
                .and_then(|tokens| tokens.parse::<u64>().ok())
        })
        .unwrap();
    let harness_total = harness_cost_total(&home);
    factory.attach(
        "token totals",
        &format!("adapter total {reported}, Claude Code's own cost-state total {harness_total:?}"),
    );
    if let Some(total) = harness_total {
        assert_eq!(reported, total);
    }
    let inputs = inputs(&home);
    let context = reported_context(&engine);
    factory.attach(
        "context at the start",
        &format!("adapter {context:?}, input of each model call in the main transcript {inputs:?}"),
    );
    assert!(inputs.len() > 1, "one model call shows nothing: {inputs:?}");
    assert_eq!(context, inputs.first().copied());
}

// the input of each model call of the main transcript, cache included, in the order of the calls
fn inputs(projects: &Path) -> Vec<u64> {
    let transcript = fs::read_dir(projects)
        .unwrap()
        .flatten()
        .find(|entry| entry.path().extension().is_some_and(|ext| ext == "jsonl"))
        .unwrap();
    let mut seen = Vec::new();
    let mut inputs = Vec::new();
    for line in fs::read_to_string(transcript.path()).unwrap().lines() {
        let record: serde_json::Value = serde_json::from_str(line).unwrap_or_default();
        let message = &record["message"];
        let (Some(id), Some(usage)) = (message["id"].as_str(), message["usage"].as_object()) else {
            continue;
        };
        if record["type"] != "assistant"
            || message["model"] == "<synthetic>"
            || seen.contains(&id.to_string())
        {
            continue;
        }
        seen.push(id.to_string());
        inputs.push(
            [
                "input_tokens",
                "cache_read_input_tokens",
                "cache_creation_input_tokens",
            ]
            .iter()
            .filter_map(|key| usage[*key].as_u64())
            .sum(),
        );
    }
    inputs
}

fn harness_cost_total(projects: &Path) -> Option<u64> {
    let transcript = fs::read_dir(projects)
        .ok()?
        .flatten()
        .find(|entry| entry.path().extension().is_some_and(|ext| ext == "jsonl"))?;
    let text = fs::read_to_string(transcript.path()).ok()?;
    let last = text
        .lines()
        .rfind(|line| line.contains(r#""type":"cost-state""#))?;
    let state: serde_json::Value = serde_json::from_str(last).ok()?;
    let models = state["modelUsage"].as_object()?;
    Some(
        models
            .values()
            .map(|usage| {
                [
                    "inputTokens",
                    "outputTokens",
                    "cacheReadInputTokens",
                    "cacheCreationInputTokens",
                ]
                .iter()
                .filter_map(|key| usage[*key].as_u64())
                .sum::<u64>()
            })
            .sum(),
    )
}

#[test]
fn a_step_asks_twice_and_finishes_after_two_answers() {
    let Some(factory) = start("claude-questions") else {
        return;
    };
    throwaway::asks_twice_and_finishes_after_two_answers(&factory, HARNESS);
}

#[test]
fn a_remark_of_the_owner_is_in_the_first_message() {
    let Some(factory) = start("claude-remark") else {
        return;
    };
    throwaway::a_remark_of_the_owner_is_in_the_first_message(&factory, HARNESS);
}

#[test]
fn a_session_hands_over_on_the_effort_the_owner_set() {
    let Some(factory) = start("claude-effort") else {
        return;
    };
    let model = "claude-haiku-5-5";
    throwaway::a_session_hands_over_on_the_effort_the_owner_set(&factory, HARNESS, model);
    let status = "state/factory/works/w1/session/home/.claude/factory-status.json";
    let status = fs::read_to_string(factory.path(status)).unwrap();
    let status: serde_json::Value = serde_json::from_str(&status).unwrap();
    factory.attach("effort of the status", &status["effort"].to_string());
    assert_eq!(status["effort"]["level"], "low");
}

#[test]
fn the_check_tells_the_version_of_the_installed_program() {
    let Some(factory) = start("claude-check") else {
        return;
    };
    throwaway::the_check_tells_the_version_of_the_installed_program(&factory, HARNESS);
}
