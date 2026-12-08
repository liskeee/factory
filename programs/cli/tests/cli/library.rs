use std::fs;

use crate::support::{Factory, passed};

fn refused(factory: &Factory, arguments: &[&str], code: &str) -> String {
    let run = factory.run(arguments);
    assert_eq!(run.status, 1, "{}", run.stdout);
    assert!(run.stderr.contains(&format!("({code})")), "{}", run.stderr);
    run.stderr
}

fn skill(factory: &Factory, directory: &str, files: &[(&str, &str)]) {
    let _ = fs::remove_dir_all(factory.path(directory));
    for (path, text) in files {
        let path = factory.path(&format!("{directory}/{path}"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

#[test]
fn a_work_gets_the_skills_its_step_names_from_the_store_and_the_library_starts_with_three_flows() {
    let factory = Factory::start("library");
    factory.ok(&[
        "project",
        "add",
        "bookshop",
        "--repository",
        "api=github:owner/api",
        "--base",
        "main",
    ]);
    factory.ok(&["project", "harness", "bookshop", "stand-in"]);

    factory.note("The owner's library starts with the specification, build and fix flows.");
    assert_eq!(
        factory.ok(&["flow", "list"]),
        "build (owner)\nfix (owner)\nspecification (owner)\n"
    );
    assert_eq!(
        factory.ok(&["flow", "show", "specification"]),
        "flow specification\nrounds 3\nsession Specification class=strong skill=specification skills=grilling\nconsent Approve back=Specification\n"
    );
    refused(&factory, &["flow", "show", "audit"], "unknown-flow");

    factory.note("With no default flow anywhere a filing needs `--flow`.");
    refused(
        &factory,
        &["work", "file", "bookshop", "Draft it."],
        "no-flow",
    );
    refused(&factory, &["flow", "default", "audit"], "unknown-flow");
    assert_eq!(
        factory.ok(&["flow", "default", "specification"]),
        "set the default flow\n"
    );
    assert_eq!(
        factory.ok(&["flow", "list"]),
        "build (owner)\nfix (owner)\nspecification (owner, default)\n"
    );

    factory.note("A filing is refused for each skill its flow names and the store lacks.");
    let missing = refused(
        &factory,
        &["work", "file", "bookshop", "Draft it."],
        "unknown-skill",
    );
    assert!(
        missing.contains("step `Specification` names the skill `specification`, which project `bookshop` does not know")
            && missing.contains("step `Specification` names the skill `grilling`, which project `bookshop` does not know"),
        "{missing}"
    );

    factory.note("The owner adds the skills: the owner's grilling and specification, and a specification of the project.");
    skill(&factory, "loose", &[("README.md", "no skill here\n")]);
    refused(&factory, &["skill", "add", "loose"], "skill-invalid");
    skill(
        &factory,
        "owner/grilling",
        &[
            ("SKILL.md", "# grilling\n"),
            ("prompts/round.md", "one at a time\n"),
        ],
    );
    assert_eq!(
        factory.ok(&["skill", "add", "owner/grilling"]),
        "added skill grilling\n"
    );
    skill(
        &factory,
        "owner/specification",
        &[("SKILL.md", "# the owner's\n")],
    );
    factory.ok(&["skill", "add", "owner/specification"]);
    skill(
        &factory,
        "own/specification",
        &[("SKILL.md", "# the project's\n")],
    );
    factory.ok(&["skill", "add", "--project", "bookshop", "own/specification"]);
    skill(&factory, "owner/plan", &[("SKILL.md", "# plan\n")]);
    factory.ok(&["skill", "add", "owner/plan"]);
    assert_eq!(
        factory.ok(&["skill", "list"]),
        "grilling [all projects]\nplan [all projects]\nspecification [all projects]\nspecification [bookshop]\n"
    );

    factory.note("A skill added again replaces the earlier one as a whole, its extra file gone.");
    skill(
        &factory,
        "owner/grilling",
        &[("SKILL.md", "# grilling, second\n")],
    );
    factory.ok(&["skill", "add", "owner/grilling"]);

    factory.note("The work runs the owner's default flow; its session gets the skills of its step and nothing else of the library.");
    factory.stand_in.then("Specification", passed(Vec::new()));
    factory.exits(10, &["work", "file", "bookshop", "--wait", "Draft it."]);
    let delivered: Vec<(String, String)> = factory
        .stand_in
        .last_seen("Specification")
        .skills
        .into_iter()
        .map(|file| (file.path, String::from_utf8(file.content).unwrap()))
        .collect();
    assert_eq!(
        delivered,
        [
            (
                "specification/SKILL.md".to_string(),
                "# the project's\n".to_string()
            ),
            (
                "grilling/SKILL.md".to_string(),
                "# grilling, second\n".to_string()
            ),
        ]
    );

    factory
        .note("A change of the flow is refused while the build flow names skills the store lacks.");
    let missing = refused(&factory, &["work", "flow", "w1", "build"], "unknown-skill");
    assert!(
        missing.contains("`writing-plans`") && !missing.contains("`plan`"),
        "{missing}"
    );

    factory.note("A flow of the project replaces the library's flow of that name for its works.");
    factory.write(
        "build.flow",
        "flow build\nrounds 1\nsession Draft class=fast\n",
    );
    factory.ok(&["flow", "add", "--project", "bookshop", "build.flow"]);
    assert_eq!(
        factory.ok(&["flow", "show", "build", "--project", "bookshop"]),
        "flow build\nrounds 1\nsession Draft class=fast\n"
    );
    assert!(
        factory
            .ok(&["flow", "show", "build"])
            .contains("skill=plan")
    );
}
