use std::fs::{self, Permissions};
use std::os::unix::fs::{PermissionsExt, symlink};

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
fn a_work_gets_the_skills_its_step_names_from_the_store_and_the_library_starts_with_four_flows() {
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

    factory.note("The owner's library starts with the specification, build, fix and audit flows.");
    assert_eq!(
        factory.ok(&["flow", "list"]),
        "audit (owner)\nbuild (owner)\nfix (owner)\nspecification (owner)\n"
    );
    assert_eq!(
        factory.ok(&["flow", "show", "specification"]),
        "flow specification\nrounds 3\nsession Specification class=strong skill=specification skills=grilling\nconsent Approve back=Specification\n"
    );
    assert_eq!(
        factory.ok(&["flow", "show", "audit"]),
        "flow audit\nrounds 3\nsession Audit class=strong skill=audit children=fix\nconsent Approve back=Audit\n"
    );
    refused(&factory, &["flow", "show", "release"], "unknown-flow");

    factory.note("With no default flow anywhere a filing needs `--flow`.");
    refused(
        &factory,
        &["work", "file", "bookshop", "Draft it."],
        "no-flow",
    );
    refused(&factory, &["flow", "default", "release"], "unknown-flow");
    assert_eq!(
        factory.ok(&["flow", "default", "specification"]),
        "set the default flow\n"
    );
    assert_eq!(
        factory.ok(&["flow", "list"]),
        "audit (owner)\nbuild (owner)\nfix (owner)\nspecification (owner, default)\n"
    );

    factory.note("A filing is refused for each skill its flow names and the store lacks.");
    let missing = refused(
        &factory,
        &["work", "file", "bookshop", "Draft it."],
        "unknown-skill",
    );
    assert!(
        missing.contains("step `Specification` names the skill `specification`, which project `bookshop` does not know: add it with `factory skill add <directory>`")
            && missing.contains("step `Specification` names the skill `grilling`, which project `bookshop` does not know: add it with `factory skill add <directory>`"),
        "{missing}"
    );

    factory.note("One by the audit flow is refused for those of its own step and for those of the fix flow, which its child works run. A flow of that name of the owner's own replaces it.");
    let audit = ["work", "file", "bookshop", "Audit it.", "--flow", "audit"];
    let missing = refused(&factory, &audit, "unknown-skill");
    for step in [
        "step `Audit` names the skill `audit`, which project `bookshop` does not know",
        "step `Build` of flow `fix` names the skill `fix`, which project `bookshop` does not know",
    ] {
        assert!(missing.contains(step), "{step} in {missing}");
    }
    let own = "flow audit\nrounds 1\nsession Look class=fast\n";
    factory.write("audit.flow", own);
    factory.ok(&["flow", "add", "audit.flow"]);
    assert_eq!(factory.ok(&["flow", "show", "audit"]), own);

    factory.note("The owner adds the skills: the owner's grilling and specification, and a specification of the project.");
    skill(&factory, "loose", &[("README.md", "no skill here\n")]);
    refused(&factory, &["skill", "add", "loose"], "skill-invalid");
    skill(
        &factory,
        "loose",
        &[("SKILL.md", "# loose\n"), ("notes/secret.md", "")],
    );
    let secret = factory.path("loose/notes/secret.md");
    fs::set_permissions(&secret, Permissions::from_mode(0o000)).unwrap();
    let unread = refused(&factory, &["skill", "add", "loose"], "client-failed");
    assert!(
        unread.ends_with("loose/notes/secret.md: Permission denied (os error 13)\n"),
        "{unread}"
    );
    skill(&factory, "loose", &[("SKILL.md", "# loose\n")]);
    let large = fs::File::create(factory.path("loose/film.bin")).unwrap();
    large.set_len(20_000_001).unwrap();
    let large = refused(&factory, &["skill", "add", "loose"], "client-failed");
    assert!(
        large.ends_with("loose/film.bin holds more than the limit of 20000000 bytes\n"),
        "{large}"
    );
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

#[test]
fn a_skill_takes_the_name_of_the_path_the_owner_gave_and_not_of_the_target_of_a_link() {
    let factory = Factory::start("library-link");
    skill(
        &factory,
        "vendor/review-2026-11",
        &[("SKILL.md", "# review\n")],
    );
    fs::create_dir_all(factory.path("skills")).unwrap();
    symlink("../vendor/review-2026-11", factory.path("skills/review")).unwrap();
    assert_eq!(
        factory.ok(&["skill", "add", "skills/review"]),
        "added skill review\n"
    );

    // a path that ends in no name names the directory it leads to
    let inside = factory
        .command(&["skill", "add", "."])
        .current_dir(factory.path("vendor/review-2026-11"))
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&inside.stdout),
        "added skill review-2026-11\n"
    );
    assert_eq!(
        factory.ok(&["skill", "list"]),
        "review [all projects]\nreview-2026-11 [all projects]\n"
    );
}

#[test]
fn a_skill_that_is_a_git_checkout_is_added_with_its_files_and_without_its_repository() {
    let factory = Factory::start("library-checkout");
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
    factory.write(
        "review.flow",
        "flow review\nrounds 1\nsession Review class=strong skill=review\n",
    );
    factory.ok(&["flow", "add", "review.flow"]);

    factory.note("The owner adds a skill from a checkout of its repository.");
    skill(
        &factory,
        "checkout/review",
        &[
            ("SKILL.md", "# review\n"),
            ("prompts/round.md", "one at a time\n"),
        ],
    );
    factory.git(
        "checkout/review",
        &["init", "--quiet", "--initial-branch=main"],
    );
    factory.git("checkout/review", &["add", "--all"]);
    factory.git(
        "checkout/review",
        &["commit", "--quiet", "--message", "the skill"],
    );
    assert_eq!(
        factory.ok(&["skill", "add", "checkout/review"]),
        "added skill review\n"
    );
    factory.stand_in.then("Review", passed(Vec::new()));
    factory.ok(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "review",
        "--wait",
        "Review it.",
    ]);
    let delivered: Vec<String> = factory
        .stand_in
        .last_seen("Review")
        .skills
        .into_iter()
        .map(|file| file.path)
        .collect();
    assert_eq!(delivered, ["review/SKILL.md", "review/prompts/round.md"]);

    factory.note("The engine refuses a name that Git keeps in no case.");
    skill(
        &factory,
        "odd/review",
        &[("SKILL.md", "# review\n"), (".GIT/config", "odd\n")],
    );
    let odd = refused(&factory, &["skill", "add", "odd/review"], "skill-invalid");
    assert!(
        odd.contains("`.GIT/config` is not a path inside the skill"),
        "{odd}"
    );
}
