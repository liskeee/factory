use std::path::{Path, PathBuf};

use crate::support::Factory;
use crate::throwaway;
use crate::throwaway::{branch_log, file, logs, prepare, sessions_ended};

const HARNESS: &str = "opencode";

struct Harness {
    release: PathBuf,
}

fn harness() -> Option<Harness> {
    match std::env::var_os("FACTORY_OPENCODE").filter(|value| !value.is_empty()) {
        Some(release) if Path::new(&release).is_dir() => Some(Harness {
            release: release.into(),
        }),
        _ => {
            eprintln!(
                "skipped: FACTORY_OPENCODE must name the OpenCode release directory; the sessions run on the login of the installed harness"
            );
            None
        }
    }
}

fn start(name: &str) -> Option<Factory> {
    let harness = harness()?;
    let factory = throwaway::start(name)?;
    let location = harness.release.display().to_string();
    factory.ok(&["harness", "program", HARNESS, &location]);
    prepare(&factory, "OpenCode");
    Some(factory)
}

fn signatures(factory: &Factory) -> String {
    factory.git(
        "state/factory/works/w1/repositories/tiny",
        &[
            "log",
            "--format=%an <%ae> | %cn <%ce> | %s",
            "factory/main/w1",
        ],
    )
}

#[test]
fn the_build_flow_runs_on_opencode_inside_the_isolation() {
    let Some(factory) = start("opencode-build") else {
        return;
    };
    factory.note("The owner files a build work for the throwaway repository on OpenCode.");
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
    factory.attach("commits of the work's branch", &branch_log(&factory));
    factory.attach("who signed the commits", &signatures(&factory));
    let show = factory.ok(&["work", "show", "w1"]);
    let plan = factory.ok(&["work", "read", "w1", "steps/plan.md"]);
    assert!(plan.contains("tiny-plan"), "{plan}");
    let files = factory.ok(&["work", "files", "w1"]);
    if files.contains("steps/review.md") {
        factory.ok(&["work", "read", "w1", "steps/review.md"]);
    }
    assert!(show.contains("recorded commit: tiny "), "{show}");
    assert!(sessions_ended(&engine) >= 3, "{engine}");
    assert!(
        engine.contains("unknown tokens, model openai/gpt-6-luna"),
        "{engine}"
    );
}

#[test]
fn a_reminder_reaches_a_running_session_after_its_turn_ends() {
    let Some(factory) = start("opencode-reminder") else {
        return;
    };
    factory.note("The owner files a one-step work whose request holds the result file back until the factory speaks.");
    let run = file(
        &factory,
        HARNESS,
        "once",
        "Spawn one subagent and ask it to list the files of the repository tiny; wait for its answer. \
         Write the names it reports to steps/files.md. Then end your turn without writing the result file \
         and wait until the factory sends you a message that says that the result file is missing.",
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
    assert_eq!(sessions_ended(&engine), 1, "{engine}");
}

#[test]
fn a_step_asks_twice_and_finishes_after_two_answers() {
    let Some(factory) = start("opencode-questions") else {
        return;
    };
    throwaway::asks_twice_and_finishes_after_two_answers(&factory, HARNESS);
}

#[test]
fn a_remark_of_the_owner_is_in_the_first_message() {
    let Some(factory) = start("opencode-remark") else {
        return;
    };
    throwaway::a_remark_of_the_owner_is_in_the_first_message(&factory, HARNESS);
}

#[test]
fn the_check_tells_the_version_of_the_installed_program() {
    let Some(factory) = start("opencode-check") else {
        return;
    };
    throwaway::the_check_tells_the_version_of_the_installed_program(&factory, HARNESS);
}
