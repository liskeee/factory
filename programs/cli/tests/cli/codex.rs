use std::fs;
use std::path::{Path, PathBuf};

use crate::support::Factory;
use crate::throwaway;
use crate::throwaway::{branch_log, file, logs, prepare, reported_context, sessions_ended};

const HARNESS: &str = "codex";

struct Harness {
    release: PathBuf,
}

fn harness() -> Option<Harness> {
    match std::env::var_os("FACTORY_CODEX").filter(|value| !value.is_empty()) {
        Some(release) if Path::new(&release).is_dir() => Some(Harness {
            release: release.into(),
        }),
        _ => {
            eprintln!(
                "skipped: FACTORY_CODEX must name the Codex release directory; the sessions run on the login of the installed harness"
            );
            None
        }
    }
}

fn start(name: &str) -> Option<Factory> {
    let harness = harness()?;
    let factory = Factory::start_processes(name)?;
    let location = harness.release.display().to_string();
    factory.ok(&["harness", "program", HARNESS, &location]);
    prepare(&factory, "Codex");
    Some(factory)
}

fn rollouts(factory: &Factory) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![factory.path("state/factory/works/w1/session/home/.codex/sessions")];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "jsonl")
            {
                found.push(path);
            }
        }
    }
    found
}

fn harness_total(rollouts: &[PathBuf]) -> Option<u64> {
    rollouts
        .iter()
        .map(|rollout| {
            let text = fs::read_to_string(rollout).ok()?;
            text.lines().rev().find_map(|line| {
                serde_json::from_str::<serde_json::Value>(line).ok()?["payload"]["info"]
                    ["total_token_usage"]["total_tokens"]
                    .as_u64()
            })
        })
        .sum()
}

fn reported_tokens(engine: &str) -> Option<u64> {
    engine.lines().find_map(|line| {
        line.split(", ")
            .find_map(|part| part.strip_suffix(" tokens"))
            .and_then(|tokens| tokens.parse::<u64>().ok())
    })
}

#[test]
fn the_build_flow_runs_on_codex_inside_the_isolation() {
    let Some(factory) = start("codex-build") else {
        return;
    };
    factory.note("The owner files a build work for the throwaway repository on Codex.");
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
    assert!(engine.contains(" tokens, model gpt-"), "{engine}");
    assert!(!engine.contains("unknown tokens"), "{engine}");
}

#[test]
fn a_reminder_reaches_a_running_session_and_subagents_count_in_one_total() {
    let Some(factory) = start("codex-reminder") else {
        return;
    };
    factory.note("The owner files a one-step work whose request holds the result file back until the factory speaks.");
    let run = file(
        &factory,
        HARNESS,
        "once",
        "Spawn one subagent and ask it to list the files of the repository tiny; wait for its answer. \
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
    let rollouts = rollouts(&factory);
    factory.attach(
        "thread logs of the session",
        &rollouts
            .iter()
            .map(|rollout| rollout.display().to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    );
    assert!(rollouts.len() > 1, "no subagent thread log");
    assert_eq!(sessions_ended(&engine), 1, "{engine}");
    let reported = reported_tokens(&engine).unwrap();
    let harness_total = harness_total(&rollouts);
    factory.attach(
        "token totals",
        &format!("adapter total {reported}, Codex's own thread log total {harness_total:?}"),
    );
    if let Some(total) = harness_total {
        assert_eq!(reported, total);
    }
    // the main thread starts first and a thread log is named by its start
    let inputs = last_inputs(rollouts.iter().min().unwrap());
    let context = reported_context(&engine);
    factory.attach(
        "context at the start",
        &format!("adapter {context:?}, input of each model call in the main thread log {inputs:?}"),
    );
    assert!(inputs.len() > 1, "one model call shows nothing: {inputs:?}");
    assert_eq!(context, inputs.first().copied());
}

fn last_inputs(rollout: &Path) -> Vec<u64> {
    fs::read_to_string(rollout)
        .unwrap()
        .lines()
        .filter_map(|line| {
            serde_json::from_str::<serde_json::Value>(line).ok()?["payload"]["info"]
                ["last_token_usage"]["input_tokens"]
                .as_u64()
        })
        .collect()
}

#[test]
fn a_step_asks_twice_and_finishes_after_two_answers() {
    let Some(factory) = start("codex-questions") else {
        return;
    };
    throwaway::asks_twice_and_finishes_after_two_answers(&factory, HARNESS);
}

#[test]
fn a_remark_of_the_owner_is_in_the_first_message() {
    let Some(factory) = start("codex-remark") else {
        return;
    };
    throwaway::a_remark_of_the_owner_is_in_the_first_message(&factory, HARNESS);
}

#[test]
fn a_session_hands_over_on_the_effort_the_owner_set() {
    let Some(factory) = start("codex-effort") else {
        return;
    };
    let model = "gpt-6-luna";
    throwaway::a_session_hands_over_on_the_effort_the_owner_set(&factory, HARNESS, model);
    let mut turns = Vec::new();
    for rollout in rollouts(&factory) {
        let log = fs::read_to_string(rollout).unwrap();
        let of_a_turn = log
            .lines()
            .filter(|line| line.contains(r#""turn_context""#));
        turns.extend(of_a_turn.map(str::to_string));
    }
    factory.attach("turns in the thread log", &turns.join("\n"));
    assert!(!turns.is_empty(), "the thread log names no turn");
    for turn in turns {
        assert!(turn.contains(r#"effort":"low""#), "{turn}");
    }
}

#[test]
fn the_check_tells_the_version_of_the_installed_program() {
    let Some(factory) = start("codex-check") else {
        return;
    };
    throwaway::the_check_tells_the_version_of_the_installed_program(&factory, HARNESS);
}
