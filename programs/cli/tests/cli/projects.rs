use crate::harnesses::KILO;
use crate::support::Factory;

fn refused(factory: &Factory, arguments: &[&str], code: &str) {
    let run = factory.run(arguments);
    assert_eq!(run.status, 1, "{}", run.stdout);
    assert!(run.stderr.contains(&format!("({code})")), "{}", run.stderr);
}

#[test]
fn the_owner_states_the_data_of_a_project_and_sees_them_whole() {
    let factory = Factory::start("project-data");
    assert_eq!(
        factory.ok(&[
            "project",
            "add",
            "bookshop",
            "--repository",
            "api=github:owner/api",
            "--base",
            "main",
            "--repository",
            "web=github:owner/web",
            "--base",
            "dev",
        ]),
        "added project bookshop\n"
    );
    let usage = factory.run(&[
        "project",
        "add",
        "other",
        "--repository",
        "api=github:owner/api",
    ]);
    assert_eq!(usage.status, 2, "{}", usage.stderr);
    refused(
        &factory,
        &[
            "project",
            "add",
            "other",
            "--repository",
            "api=gitlab:owner/api",
            "--base",
            "main",
        ],
        "address-invalid",
    );
    assert_eq!(
        factory.ok(&[
            "project",
            "repository",
            "bookshop",
            "api=github:owner/books-api",
            "--base",
            "release",
        ]),
        "set repository api of bookshop\n"
    );
    factory.ok(&["project", "forbid", "bookshop", "merge"]);
    refused(
        &factory,
        &["project", "toolchains", "bookshop", "node"],
        "toolchain-invalid",
    );
    assert_eq!(
        factory.ok(&["project", "toolchains", "bookshop", "node@22.23.5"]),
        "set the toolchains of bookshop\n"
    );
    factory.ok(&[
        "project",
        "host-tools",
        "bookshop",
        "python3",
        "make",
        "g++",
    ]);
    // the active and the checking harness of a project are stated together
    factory.write("kilo.json", KILO);
    factory.ok(&["harness", "add", "kilo.json"]);
    let naming = ["project", "harness", "bookshop", "stand-in"];
    assert_eq!(
        factory.ok(&[&naming[..], &["--checking", "kilo"]].concat()),
        "set the harness of bookshop\n"
    );
    for (harness, refusal) in [
        (
            "stand-in",
            "factory: refused (unknown-harness): no harness `nobody`
  checking_harness: no harness `nobody` (unknown-harness)
",
        ),
        (
            "nowhere",
            "factory: refused (refused): no harness `nowhere`; no harness `nobody`
  harness: no harness `nowhere` (unknown-harness)
  checking_harness: no harness `nobody` (unknown-harness)
",
        ),
    ] {
        let unknown = [
            "project",
            "harness",
            "--checking",
            "nobody",
            "bookshop",
            harness,
        ];
        let run = factory.run(&unknown);
        assert_eq!((run.status, run.stderr.as_str()), (1, refusal));
    }
    let shown = factory.ok(&["project", "show", "bookshop"]);
    assert!(
        shown.contains("\nharness: stand-in\nchecking harness: kilo\n"),
        "{shown}"
    );
    // stated again with the active one alone, the project names no checking harness
    factory.ok(&naming);
    factory.write(
        "quick.flow",
        "flow quick\nrounds 1\nsession Build class=fast\n",
    );
    factory.ok(&["flow", "add", "quick.flow"]);
    assert_eq!(
        factory.ok(&["project", "flow", "bookshop", "quick"]),
        "set the default flow of bookshop\n"
    );
    assert_eq!(
        factory.ok(&["project", "show", "bookshop"]),
        "project bookshop
repositories:
  1. api github:owner/books-api, base release, instructions none
  2. web github:owner/web, base dev, instructions none
forbidden operations: merge
toolchains: node@22.23.5
host tools: python3, make, g++
harness: stand-in
checking harness: none
default flow: quick
"
    );
    // the work takes the default flow and the active harness of the project
    assert_eq!(
        factory.ok(&["work", "file", "bookshop", "A request."]),
        "filed w1\n"
    );
    let shown = factory.ok(&["work", "show", "w1"]);
    assert!(shown.contains("flow quick"), "{shown}");
    assert!(shown.contains("stand-in"), "{shown}");
    // the usual cost is counted for the active harness of the project
    let listed = factory.ok(&["--json", "flow", "list", "--project", "bookshop"]);
    assert!(listed.contains(r#""harness":"stand-in""#), "{listed}");
    // a base the filing names replaces the project's default for that work alone
    assert_eq!(
        factory.ok(&[
            "work",
            "file",
            "bookshop",
            "--repository",
            "api=hotfix",
            "--read-only",
            "web",
            "A hotfix.",
        ]),
        "filed w2\n"
    );
    let shown = factory.ok(&["--json", "work", "show", "w2"]);
    for repository in [
        r#"{"name":"api","writable":true,"base":"hotfix"}"#,
        r#"{"name":"web","writable":false,"base":"dev"}"#,
    ] {
        assert!(shown.contains(repository), "{shown}");
    }
    factory.ok(&["project", "flow", "bookshop"]);
    refused(
        &factory,
        &["work", "file", "bookshop", "Another."],
        "no-flow",
    );
    refused(
        &factory,
        &[
            "work",
            "file",
            "bookshop",
            "--flow",
            "quick",
            "--repository",
            "api=hotfix",
            "--read-only",
            "api",
            "Twice.",
        ],
        "repository-twice",
    );
}
