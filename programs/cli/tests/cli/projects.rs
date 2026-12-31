use crate::harnesses::KILO;
use crate::support::{Factory, Run, identified, passed};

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
    refused(
        &factory,
        &["project", "host-tools", "bookshop", "bin/make"],
        "host-tool-invalid",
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
    let built = passed(Vec::new());
    factory
        .stand_in
        .then("Build", built.clone())
        .then("Build", built);
    // the work takes the default flow and the active harness of the project
    let filed = factory.ok(&["work", "file", "bookshop", "A request."]);
    assert_eq!(identified(&filed).1, "filed w1\n");
    let shown = factory.ok(&["work", "show", "w1"]);
    assert!(shown.contains("flow quick"), "{shown}");
    assert!(shown.contains("stand-in"), "{shown}");
    // the usual cost is counted for the active harness of the project
    let listed = factory.ok(&["--json", "flow", "list", "--project", "bookshop"]);
    assert!(listed.contains(r#""harness":"stand-in""#), "{listed}");
    // a base the filing names replaces the project's default for that work alone
    let filed = factory.ok(&[
        "work",
        "file",
        "bookshop",
        "--repository",
        "api=hotfix",
        "--read-only",
        "web",
        "A hotfix.",
    ]);
    assert_eq!(identified(&filed).1, "filed w2\n");
    let w2 = factory.stand_in.of("w2");
    w2.wait_running("Build");
    let repositories = w2.last_seen("Build").repositories;
    let bases = repositories
        .iter()
        .map(|repository| (repository.name.as_str(), repository.base.as_str()));
    assert_eq!(
        bases.collect::<Vec<_>>(),
        [("api", "hotfix"), ("web", "dev")]
    );
    let shown = factory.ok(&["--json", "work", "show", "w2"]);
    let repositories =
        r#""repositories":[{"name":"api","writable":true},{"name":"web","writable":false}],"#;
    assert!(shown.contains(repositories), "{shown}");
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

#[test]
fn the_owner_orders_the_repositories_of_a_project_and_one_added_later_stands_at_the_end() {
    let factory = Factory::start("project-order");
    let mut adding = vec!["project", "add", "bookshop"];
    for repository in ["api", "web", "docs"].map(|name| format!("{name}=github:owner/{name}")) {
        adding.extend(["--repository", repository.leak(), "--base", "main"]);
    }
    factory.ok(&adding);
    let order = |names: &[&str]| factory.run(&[&["project", "order", "bookshop"], names].concat());
    let shows = |names: &[&str]| {
        let shown = factory.ok(&["project", "show", "bookshop"]);
        let listed = shown.lines().filter(|line| line.contains(" github:owner/"));
        let listed: Vec<_> = listed.map(|line| line.split(' ').nth(3).unwrap()).collect();
        assert_eq!(listed, names, "{shown}");
    };
    let said = order(&["docs", "api", "web"]);
    assert_eq!(
        (said.status, said.stdout.as_str()),
        (0, "set the order of the repositories of bookshop\n"),
        "{}",
        said.stderr
    );
    shows(&["docs", "api", "web"]);

    // every fault at once, each told once
    let faults = order(&["web", "shop", "web", "shop", "web"]);
    assert_eq!(faults.status, 1, "{}", faults.stdout);
    let told: Vec<&str> = faults.stderr.lines().skip(1).collect();
    assert_eq!(
        told,
        [
            "  repositories: the order of project `bookshop` names `shop`, which it does not have (order-incomplete)",
            "  repositories: the order of project `bookshop` names `web` twice (order-incomplete)",
            "  repositories: the order of project `bookshop` names `shop` twice (order-incomplete)",
            "  repositories: the order of project `bookshop` leaves out `docs` (order-incomplete)",
            "  repositories: the order of project `bookshop` leaves out `api` (order-incomplete)",
        ]
    );
    refused_alone(&order(&["web", "api"]), "leaves out `docs`");
    refused_alone(
        &order(&["web", "docs", "api", "docs"]),
        "names `docs` twice",
    );
    let unknown = order(&["web", "docs", "api", "shop"]);
    refused_alone(&unknown, "names `shop`, which it does not have");
    let bare = order(&[]);
    assert_eq!(bare.status, 2, "{}", bare.stdout);
    assert!(
        bare.stderr.starts_with("factory: expected a repository\n"),
        "{}",
        bare.stderr
    );
    let shop = ["project", "order", "shop", "api"];
    refused(&factory, &shop, "unknown-project");
    shows(&["docs", "api", "web"]);

    let adding = ["project", "repository", "bookshop", "--base", "main"];
    factory.ok(&[&adding[..], &["app=github:owner/app"]].concat());
    // one that is replaced keeps its place
    factory.ok(&[&adding[..], &["api=github:owner/books"]].concat());
    let shown = factory.ok(&["project", "show", "bookshop"]);
    let block = "repositories:
  1. docs github:owner/docs, base main, instructions none
  2. api github:owner/books, base main, instructions none
  3. web github:owner/web, base main, instructions none
  4. app github:owner/app, base main, instructions none
";
    assert!(shown.contains(block), "{shown}");
}

// a new order that is refused for this fault and no other
fn refused_alone(run: &Run, fault: &str) {
    let line = format!(
        "factory: refused (order-incomplete): the order of project `bookshop` {fault}\n  repositories: the order of project `bookshop` {fault} (order-incomplete)\n"
    );
    assert_eq!((run.status, run.stderr.as_str()), (1, line.as_str()));
}

#[test]
fn a_project_takes_a_repository_named_by_one_plain_path_component_alone() {
    let factory = Factory::start("project-repository-names");
    let based = |words: &[&str]| factory.run(&[words, &["--base", "main"]].concat());
    let named = |name: &str| format!("{name}=github:owner/api");
    let added = based(&["project", "add", "bookshop", "--repository", &named("c++")]);
    assert_eq!((added.status, added.stderr.as_str()), (0, ""));
    for (name, shown) in [
        ("", ""),
        (".", "."),
        ("..", ".."),
        ("web/api", "web/api"),
        ("api\n", "api\\n"),
    ] {
        let problem = format!("the repository name `{shown}` is not one plain path component");
        let refusal = format!(
            "factory: refused (repository-invalid): {problem}\n  repositories: {problem} (repository-invalid)\n"
        );
        for command in [
            &["project", "add", "other", "--repository", &named(name)][..],
            &["project", "repository", "bookshop", &named(name)],
        ] {
            let run = based(command);
            assert_eq!(run.status, 1, "{command:?}");
            assert_eq!(run.stderr, refusal);
        }
    }
    // a name stands once in a project, and each problem of a command is told beside the others
    let mut command = vec!["project", "add", "other", "--forbid", "deploy"];
    for repository in [
        "web/api=gitlab:owner/api",
        "web/api=github:owner/api",
        "api=github:owner/api",
        "api=github:owner/api",
    ] {
        command.extend(["--repository", repository, "--base", "main"]);
    }
    let run = factory.run(&command);
    assert_eq!(run.status, 1);
    assert_eq!(
        run.stderr.split_once('\n').unwrap().1,
        "  repositories: the repository name `web/api` is not one plain path component (repository-invalid)
  repositories: `gitlab:owner/api` is no address of the form github:<owner>/<repository> (address-invalid)
  repositories: the repository name `web/api` is not one plain path component (repository-invalid)
  repositories: repository `api` is named twice (repository-twice)
  forbidden: `deploy` is not an operation of the factory (unknown-operation)
"
    );
    refused(&factory, &["project", "show", "other"], "unknown-project");
    let shown = factory.ok(&["project", "show", "bookshop"]);
    assert!(
        shown.contains("\n  1. c++ github:owner/api, base main, instructions none\nforbidden "),
        "{shown}"
    );
}

#[test]
fn a_base_has_a_name_that_git_takes_for_a_branch_in_a_project_and_in_a_filing() {
    let factory = Factory::start("project-bases");
    let flow = "flow quick\nrounds 1\nsession Build class=fast\n";
    factory.write("quick.flow", flow);
    factory.ok(&["flow", "add", "quick.flow"]);
    let api = "api=github:owner/api";
    let add = ["project", "add", "bookshop", "--repository", api, "--base"];
    factory.ok(&[&add[..], &["release/1.0+build"]].concat());
    let set = ["project", "repository", "bookshop", api, "--base"];
    for base in ["fix#12", "release@2", "główna"] {
        factory.ok(&[&set[..], &[base]].concat());
    }
    let shown = factory.ok(&["project", "show", "bookshop"]);
    assert!(
        shown.contains(" api github:owner/api, base główna, "),
        "{shown}"
    );
    let file = ["work", "file", "bookshop", "--flow", "quick"];
    let file = [&file[..], &["--harness", "stand-in", "A request."]].concat();
    for (base, shown) in [
        ("main ", "main "),
        ("", ""),
        ("release/../main", "release/../main"),
        ("main\n", "main\\n"),
    ] {
        let problem = format!("the base `{shown}` is no name that Git takes for a branch");
        let refusal = format!(
            "factory: refused (base-invalid): {problem}\n  repositories: {problem} (base-invalid)\n"
        );
        let mut other = add;
        other[2] = "other";
        let chosen = format!("api={base}");
        for command in [
            [&other[..], &[base]].concat(),
            [&set[..], &[base]].concat(),
            [&file[..], &["--repository", &chosen]].concat(),
        ] {
            let run = factory.run(&command);
            assert_eq!(run.status, 1, "{command:?}: {}", run.stdout);
            assert_eq!(run.stderr, refusal);
        }
    }
}

#[test]
fn a_project_is_named_by_one_plain_path_component_alone() {
    let factory = Factory::start("project-names");
    let add = |name: &str, repository: &str| {
        let words = ["project", "add", name, "--repository", repository];
        factory.run(&[&words[..], &["--base", "main"]].concat())
    };
    for (name, shown) in [
        ("", ""),
        (".", "."),
        ("..", ".."),
        ("book/shop", "book/shop"),
        ("book\nshop", "book\\nshop"),
        // the store keeps nothing under a `.git`, in any case of its letters
        (".Git", ".Git"),
    ] {
        let run = add(name, "api=github:owner/api");
        let problem = format!("the project name `{shown}` is not one plain path component");
        assert_eq!(
            (run.status, run.stderr),
            (
                1,
                format!(
                    "factory: refused (project-invalid): {problem}\n  project: {problem} (project-invalid)\n"
                )
            )
        );
        refused(&factory, &["project", "show", name], "unknown-project");
    }
    // it is told beside the other problems of the command
    let run = add("..", "api=gitlab:owner/api");
    assert_eq!(
        run.stderr.split_once('\n').unwrap().1,
        "  project: the project name `..` is not one plain path component (project-invalid)
  repositories: `gitlab:owner/api` is no address of the form github:<owner>/<repository> (address-invalid)
"
    );
    let run = add("book shop++", "api=github:owner/api");
    assert_eq!((run.status, run.stderr.as_str()), (0, ""));
}
