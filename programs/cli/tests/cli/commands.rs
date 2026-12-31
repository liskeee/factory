use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::os::unix::ffi::OsStrExt;
use std::process::Stdio;

use crate::support::{Factory, file, listed, passed, question};

#[test]
fn a_bare_invocation_prints_help_without_an_engine() {
    let factory = Factory::without_programs("help");
    let output = factory.command(&[]).output().unwrap();
    assert!(output.status.success());
    // the text of part 10
    let help = "factory - the native Software Factory

Entry points:
  factory install --from <directory>        set up this machine from a local build
  factory status                            the engine, the executor, the store and the last backup
  factory check                             the readiness of this machine
  factory pending                           decisions waiting for the owner

  factory project add|repository|order|forbid|toolchains|host-tools|harness|flow|show ...
  factory flow add|default|show|list ...    flows of the library and of a project
  factory skill add|list ...                skills of the library and of a project
  factory instructions set <project> <repository> <file>
  factory answers add|list|remove ...       standing answers
  factory harness add|program|list|show|class|limit|resume ...

  factory work file <project> <request>     file a work
  factory work list|show|files|read|export ...
  factory answer <work> <text>              answer a question or decline a flow proposal
  factory consent <work> pass|fail          end a consent step
  factory work remark <work> <text>         send a remark to a work
  factory work retry|back|pass|end <work>   answer a stop, or end a work
  factory work flow|repository|harness <work> ...

  factory engine start|stop|status|interrupt|autostart
  factory executor start|stop|status|resume|autostart
  factory suspend | factory resume
  factory backup <path> | factory restore <file>
  factory update <component>... --from <directory>
  factory receipt show|list                 commands sent and their outcome

Every command takes --json. The commands that move a work take --wait.
";
    assert_eq!(String::from_utf8_lossy(&output.stdout), help);
}

// What a help text names: each command, with its actions where it is a group, in the order of the text.
fn named(help: &str) -> BTreeMap<&str, Vec<&str>> {
    let mut named: BTreeMap<_, Vec<_>> = BTreeMap::new();
    // the title names no command
    for line in help.split("factory ").skip(2) {
        // the words of a command end at its first argument, its description or the end of its line
        let mut words = line
            .split([' ', '\n'])
            .take_while(|word| word.starts_with(|first: char| first.is_ascii_lowercase()));
        let actions = named.entry(words.next().unwrap()).or_default();
        actions.extend(words.flat_map(|word| word.split('|')));
    }
    named
}

#[test]
fn the_cli_knows_each_command_its_help_names_and_a_group_names_the_same_actions() {
    let factory = Factory::without_programs("help-names");
    let help = String::from_utf8(factory.command(&[]).output().unwrap().stdout).unwrap();
    // the line of a usage error, which the help follows
    let usage = |words: &[&str]| {
        let written = factory.command(words).output().unwrap().stderr;
        let written = String::from_utf8(written).unwrap();
        let line = written.strip_suffix(&format!("\n\n{help}"));
        line.unwrap_or_else(|| panic!("{words:?}: {written}"))
            .to_string()
    };
    let assert_known = |group: &[&str], word: &str| {
        // an option no command takes makes each of them a usage error, so nothing is sent
        let said = |word| usage(&[group, &[word, "--surplus"]].concat());
        let unknown = said("shout");
        assert!(unknown.contains("shout`"), "{group:?}: {unknown}");
        assert_ne!(said(word), unknown.replace("shout", word));
    };
    for (command, actions) in named(&help) {
        if actions.is_empty() {
            assert_known(&[], command);
            continue;
        }
        for action in &actions {
            assert_known(&[command], action);
        }
        let expected = usage(&[command]);
        let words = expected
            .split([' ', ',', '`'])
            .filter(|word| !["", "factory:", "expected", "or"].contains(word));
        assert_eq!(words.collect::<Vec<_>>(), actions, "{expected}");
    }
}

#[test]
fn an_absent_engine_is_one_json_failure() {
    let factory = Factory::without_programs("engine-absent");
    let stdout = factory.exits(1, &["--json", "pending"]);
    assert_eq!(stdout.lines().count(), 1);
    assert!(
        stdout.contains(r#""code":"engine-unreachable""#),
        "{stdout}"
    );
}

#[test]
fn a_usage_error_with_json_is_one_failure_on_standard_output() {
    let root = Factory::without_programs("usage-json");
    let factory = |arguments: &[&str]| {
        let output = root.command(arguments).output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        [output.stdout, output.stderr].map(|text| String::from_utf8(text).unwrap())
    };
    let [stdout, stderr] = factory(&["work", "shout", "--json"]);
    assert_eq!(
        stdout,
        "{\"refused\":{\"code\":\"usage\",\"description\":\"unknown action `work shout`\",\"identity\":null,\"problems\":[],\"retry_safe\":false,\"state\":null}}\n"
    );
    assert_eq!(stderr, "");
    let [stdout, stderr] = factory(&["work", "shout"]);
    assert_eq!(stdout, "");
    assert!(
        stderr.starts_with("factory: unknown action `work shout`\n\nfactory - "),
        "{stderr}"
    );
    let [_, stderr] = factory(&["work", "read", "w1", "f", "--step", "Plan", "--unfinished"]);
    assert!(
        stderr.starts_with("factory: --unfinished does not go with --step\n"),
        "{stderr}"
    );
    // an unknown action is told whatever options stand beside it
    let [_, stderr] = factory(&["project", "shout", "--base", "main", "--checking", "codex"]);
    assert!(
        stderr.starts_with("factory: unknown action `project shout`\n"),
        "{stderr}"
    );
}

#[test]
fn a_strike_takes_a_number_and_goes_with_a_consent_that_passes() {
    let factory = Factory::without_programs("usage-strike");
    for (line, told) in [
        (
            &["consent", "w1", "fail", "--remark", "No.", "--strike", "1"][..],
            "--strike goes with pass",
        ),
        (
            &["consent", "w1", "pass", "--strike", "1", "--strike", "two"],
            "--strike takes the number of an entry, not `two`",
        ),
        (
            &["consent", "w1", "pass", "--strike", "-1"],
            "--strike takes the number of an entry, not `-1`",
        ),
    ] {
        let output = factory.command(line).output().unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        // status 1 is a command that was taken and found no engine
        assert_eq!(output.status.code(), Some(2), "{line:?}: {stderr}");
        let told = format!("factory: {told}\n");
        assert!(stderr.starts_with(&told), "{line:?}: {stderr}");
    }
}

#[test]
fn an_argument_that_is_not_utf_8_is_a_usage_error() {
    let factory = Factory::without_programs("usage-not-utf-8");
    let run = |last: &[&str]| {
        let output = factory
            .command(&["work", "remark", "w1", "See the file.", "--attach"])
            .arg(OsStr::from_bytes(b"raport-\xb3.txt"))
            .args(last)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        [output.stdout, output.stderr].map(|text| String::from_utf8(text).unwrap())
    };
    let [stdout, stderr] = run(&[]);
    assert_eq!(stdout, "");
    assert!(
        stderr
            .starts_with("factory: the argument `raport-\u{fffd}.txt` is not UTF-8\n\nfactory - "),
        "{stderr}"
    );
    let [stdout, stderr] = run(&["--json"]);
    assert_eq!(
        stdout,
        "{\"refused\":{\"code\":\"usage\",\"description\":\"the argument `raport-\u{fffd}.txt` is not UTF-8\",\"identity\":null,\"problems\":[],\"retry_safe\":false,\"state\":null}}\n"
    );
    assert_eq!(stderr, "");
}

#[test]
fn a_path_that_cannot_be_made_absolute_is_a_failure_with_its_cause_and_no_usage_error() {
    let factory = Factory::without_programs("commands-no-path");
    for words in [&["harness", "program", "codex", ""][..], &["backup", ""]] {
        let told = "``: cannot make an empty path absolute";
        crate::on_demand::assert_refused(&factory, words, "client-failed", told);
    }
}

#[test]
fn an_option_a_command_does_not_take_and_a_flag_given_twice_are_usage_errors() {
    let factory = Factory::without_programs("usage-options");
    for (line, surplus) in [
        (
            &["flow", "default", "fix", "--project", "bookshop"][..],
            "--project",
        ),
        (
            &["answers", "remove", "1", "--project", "bookshop"],
            "--project",
        ),
        (
            &["project", "forbid", "bookshop", "--base", "main"],
            "--base",
        ),
        (
            &["project", "flow", "bookshop", "fix", "--checking", "codex"],
            "--checking",
        ),
        (
            &["project", "harness", "bookshop", "codex", "--checking"],
            "--checking",
        ),
        (
            &[
                "project",
                "harness",
                "bookshop",
                "codex",
                "--checking",
                "kilo",
                "--checking",
                "kilo",
            ],
            "--checking",
        ),
        (&["work", "end", "w1", "--wait", "--wait"], "--wait"),
        (&["work", "pass", "w1", "--strike", "1"], "--strike"),
        (&["answer", "w1", "Yes.", "--strike", "1"], "--strike"),
        (&["consent", "w1", "pass", "--strike"], "--strike"),
        (&["work", "list", "--all", "--all"], "--all"),
        (&["work", "harness", "w1", "codex", "--wait"], "--wait"),
        (&["work", "repository", "w1", "api", "--wait"], "--wait"),
        (&["work", "repository", "w1", "api", "web"], "web"),
        (&["project", "order", "bookshop", "api", "--wait"], "--wait"),
        (
            &["work", "files", "w1", "--unfinished", "--unfinished"],
            "--unfinished",
        ),
        (&["--json", "work", "show", "w1", "--json"], "--json"),
        (&["check", "--wait"], "--wait"),
        (&["check", "codex"], "codex"),
    ] {
        let output = factory.command(line).output().unwrap();
        let written = [output.stdout, output.stderr].concat();
        let written = String::from_utf8_lossy(&written);
        // status 1 is a command that was taken and found no engine
        assert_eq!(output.status.code(), Some(2), "{line:?}: {written}");
        assert!(
            written.contains(&format!("unexpected `{surplus}`")),
            "{line:?}: {written}"
        );
    }
}

#[test]
fn a_failed_write_to_standard_output_fails_the_command_and_a_reader_that_is_gone_does_not() {
    let factory = Factory::start("standard-output");
    factory.write(
        "one.flow",
        "flow one\nrounds 1\nsession Build class=standard\n",
    );
    factory.ok(&["flow", "add", "one.flow"]);
    factory.ok(&[
        "project",
        "add",
        "bookshop",
        "--repository",
        "api=github:owner/api",
        "--base",
        "main",
    ]);
    factory.stand_in.then(
        "Build",
        passed(vec![
            file("log.txt", "a line\n"),
            file("tail.txt", "no end of line"),
        ]),
    );
    let filing = [
        "work",
        "file",
        "bookshop",
        "--flow",
        "one",
        "--harness",
        "stand-in",
        "--wait",
        "A request.",
    ];
    factory.ok(&filing);
    let run = |line: &[&str], stdout: Stdio| {
        let output = factory.command(line).stdout(stdout).output().unwrap();
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };

    let full = || Stdio::from(OpenOptions::new().write(true).open("/dev/full").unwrap());
    let failed = "factory: refused (client-failed): standard output: No space left on device (os error 28)\n";
    for line in [
        &["work", "read", "w1", "steps/log.txt"][..],
        &["work", "read", "w1", "steps/tail.txt"],
        &["work", "show", "w1"],
        &["work", "export", "w1", "out"],
        &[],
    ] {
        assert_eq!(run(line, full()), (Some(1), failed.to_string()), "{line:?}");
    }
    // with --json the failure has nowhere to go, and the status alone tells of it
    for line in [
        &["--json", "work", "show", "w1"][..],
        &["--json", "work", "export", "w1", "out"],
    ] {
        assert_eq!(run(line, full()), (Some(1), String::new()), "{line:?}");
    }
    // a waiting command writes the view it returns with
    factory.stand_in.then("Build", passed(Vec::new()));
    let waiting = [&["--json"][..], &filing].concat();
    assert_eq!(run(&waiting, full()), (Some(1), String::new()));

    let gone = || {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        Stdio::from(writer)
    };
    for (line, status) in [
        (&["work", "show", "w1"][..], 0),
        (&["--json", "work", "show", "w1"], 0),
        (&["--json", "work", "show", "w9"], 1),
        (&["--json", "work", "shout"], 2),
        (&[], 0),
    ] {
        assert_eq!(run(line, gone()), (Some(status), String::new()), "{line:?}");
    }
}

#[test]
fn a_failed_write_to_standard_error_leaves_the_command_its_status() {
    let factory = Factory::without_programs("standard-error");
    for (line, status) in [(&["work", "shout"][..], 2), (&["pending"], 1)] {
        let full = OpenOptions::new().write(true).open("/dev/full").unwrap();
        let output = factory.command(line).stderr(full).output().unwrap();
        assert_eq!(output.status.code(), Some(status), "{line:?}");
    }
}

#[test]
fn the_works_are_listed_in_the_order_of_filing_and_the_ended_ones_only_with_all() {
    let factory = Factory::start("work-list");
    factory.write(
        "one.flow",
        "flow one\nrounds 1\nsession Build class=standard\n",
    );
    factory.ok(&["flow", "add", "one.flow"]);
    for project in ["bookshop", "client"] {
        factory.ok(&[
            "project",
            "add",
            project,
            "--repository",
            "api=github:owner/api",
            "--base",
            "main",
        ]);
    }
    let file = |project: &str| {
        factory.run(&[
            "work",
            "file",
            project,
            "--flow",
            "one",
            "--harness",
            "stand-in",
            "--wait",
            "A request.",
        ])
    };
    assert_eq!(factory.ok(&["work", "list"]), "");
    factory
        .stand_in
        .then(
            "Build",
            crate::support::passed(vec![crate::support::file("plan.md", "plan\n")]),
        )
        .then("Build", crate::support::question("Which?", "this one"))
        .then("Build", crate::support::question("Which?", "this one"));
    assert_eq!(file("bookshop").status, 0);
    assert_eq!(file("bookshop").status, 10);
    assert_eq!(file("client").status, 10);

    let second = "w2  bookshop  one  stand-in  waiting for the owner's answer at Build\n";
    let third = "w3  client  one  stand-in  waiting for the owner's answer at Build\n";
    assert_eq!(factory.ok(&["work", "list"]), format!("{second}{third}"));
    assert_eq!(
        factory.ok(&["work", "list", "--all"]),
        format!("w1  bookshop  one  stand-in  ended\n{second}{third}")
    );
    assert_eq!(factory.ok(&["work", "list", "--project", "client"]), third);
    let json = factory.ok(&["work", "list", "--project", "client", "--json"]);
    assert_eq!(
        json,
        "{\"ok\":{\"reply\":\"works\",\"works\":[{\"flow\":\"one\",\"harness\":\"stand-in\",\"parent\":null,\"project\":\"client\",\"status\":{\"questions\":[{\"question\":\"Which?\",\"recommendation\":\"this one\"}],\"state\":\"waiting-answer\",\"step\":\"Build\"},\"work\":\"w3\"}]}}\n"
    );
    for line in [
        &["work", "list", "--project", "clinet"][..],
        &["pending", "--project", "clinet"],
        &["answers", "list", "--project", "clinet"],
        // names no flow and no harness, which the project would give
        &["work", "file", "clinet", "A request."],
    ] {
        let unknown = factory.run(line);
        assert_eq!(
            (unknown.status, unknown.stderr.as_str()),
            (
                1,
                "factory: refused (unknown-project): no project `clinet`\n  project: no project `clinet` (unknown-project)\n"
            ),
            "{line:?}: {}",
            unknown.stdout
        );
    }

    assert_eq!(
        factory.ok(&["work", "read", "w1", "steps/plan.md", "--json"]),
        "{\"ok\":{\"content\":\"cGxhbgo=\",\"reply\":\"content\"}}\n"
    );
    let exported: serde_json::Value =
        serde_json::from_str(&factory.ok(&["work", "export", "w1", "out", "--json"])).unwrap();
    assert_eq!(
        exported,
        serde_json::json!({"ok": {"reply": "export", "files": [
            {"path": "factory/request.md", "bytes": 10},
            {"path": "steps/plan.md", "bytes": 5},
        ]}})
    );
    assert_eq!(
        crate::support::read(&factory.path("out/steps/plan.md")),
        "plan\n"
    );
}

#[test]
fn a_refused_filing_names_every_problem_at_once() {
    let factory = Factory::start("refusal");
    factory.ok(&[
        "project",
        "add",
        "bookshop",
        "--repository",
        "api=github:owner/api",
        "--base",
        "main",
    ]);
    let run = factory.run(&[
        "--json",
        "work",
        "file",
        "bookshop",
        "--flow",
        "missing",
        "--harness",
        "stand-in",
        "--earlier",
        "w9",
        "--repository",
        "mobile",
        "A request.",
    ]);
    assert_eq!(run.status, 1);
    assert_eq!(run.stdout.lines().count(), 1);
    for code in ["unknown-flow", "unknown-work", "unknown-repository"] {
        assert!(
            run.stdout.contains(&format!(r#""code":"{code}""#)),
            "{}",
            run.stdout
        );
    }
    // neither the filing nor its project names a flow and a harness
    let line = ["work", "file", "bookshop", "A request."];
    let bare = factory.run(&line).stderr;
    assert!(bare.contains("(no-flow)\n"), "{bare}");
    assert!(bare.contains("(no-harness)\n"), "{bare}");
    // the lines of the problems that cannot be written leave the refusal its status
    let full = OpenOptions::new().write(true).open("/dev/full").unwrap();
    let unwritten = factory.command(&line).stderr(full).status().unwrap();
    assert_eq!(unwritten.code(), Some(1));
}

// a project, the flow `plain`, which requires nothing, and the flow `required` with this text
fn set_up_capabilities(factory: &Factory, flow: &str) {
    factory.write(
        "plain.flow",
        "flow plain\nrounds 1\nsession Build class=fast\n",
    );
    factory.write("required.flow", flow);
    factory.ok(&["flow", "add", "plain.flow"]);
    factory.ok(&["flow", "add", "required.flow"]);
    factory.ok(&[
        "project",
        "add",
        "bookshop",
        "--repository",
        "api=github:owner/api",
        "--base",
        "main",
    ]);
}

#[test]
fn a_flow_that_requires_what_its_harness_lacks_is_refused_at_a_filing_and_at_a_change_of_the_flow()
{
    let factory = Factory::start("capabilities");
    set_up_capabilities(
        &factory,
        "flow required\nrounds 1\nsession Build class=fast requires=token-usage,live-question\nsession Publish class=fast skill=draft requires=remark,token-usage\noperation open-pull-request\noperation merge\n",
    );
    factory.ok(&[
        "project",
        "forbid",
        "bookshop",
        "merge",
        "open-pull-request",
    ]);
    // the lines of the refusal, one for each problem
    let problems = |line: &[&str]| {
        let run = factory.run(line);
        assert_eq!(run.status, 1, "{}{}", run.stdout, run.stderr);
        run.stderr.split_once('\n').unwrap().1.to_string()
    };
    let filing = |flow, harness| {
        [
            "work",
            "file",
            "bookshop",
            "--flow",
            flow,
            "--harness",
            harness,
            "A request.",
        ]
    };
    let forbidden = "  flow: project `bookshop` forbids `open-pull-request`, which flow `required` holds (operation-forbidden)
  flow: project `bookshop` forbids `merge`, which flow `required` holds (operation-forbidden)
";
    let others = format!(
        "{forbidden}  flow: step `Publish` names the skill `draft`, which project `bookshop` does not know: add it with `factory skill add <directory>` (unknown-skill)\n"
    );
    let lacks = "  flow: step `Build` requires `live-question`, which the harness `stand-in` lacks (capability-missing)
  flow: step `Build` requires `token-usage`, which the harness `stand-in` lacks (capability-missing)
  flow: step `Publish` requires `token-usage`, which the harness `stand-in` lacks (capability-missing)
";

    factory.note("The stand-in harness takes a remark and nothing else the flow requires. The refusal names each step and capability beside every other problem, and nothing runs.");
    let on_stand_in = filing("required", "stand-in");
    assert_eq!(
        problems(&[&on_stand_in[..], &["--earlier", "w9"]].concat()),
        format!("  earlier: no work `w9` (unknown-work)\n{others}{lacks}")
    );
    assert_eq!(factory.ok(&["work", "list", "--all"]), "");
    assert!(factory.stand_in.seen().is_empty());

    factory.note("A change of the flow of a waiting work is refused the same way, for the steps before the one it would go on at too, and a step the flow does not hold is told beside the rest. The work stays as it was.");
    factory
        .stand_in
        .then("Build", question("Which?", "this one"));
    let plain = filing("plain", "stand-in");
    factory.exits(10, &[&plain[..], &["--wait"]].concat());
    let change = ["work", "flow", "w1", "required", "--at", "Publish"];
    assert_eq!(problems(&change), format!("{others}{lacks}"));
    let nowhere = ["work", "flow", "w1", "required", "--at", "Nowhere"];
    assert_eq!(
        problems(&nowhere),
        format!("  at: flow `required` has no step `Nowhere` (unknown-step)\n{others}{lacks}")
    );
    assert_eq!(
        factory.ok(&["work", "list"]),
        "w1  bookshop  plain  stand-in  waiting for the owner's answer at Build\n"
    );

    factory.note(
        "A flow added to the project is checked for forbidden operations alone, and each is told.",
    );
    let add = ["flow", "add", "required.flow", "--project", "bookshop"];
    assert_eq!(problems(&add), forbidden);

    factory.note("The capabilities alone refuse the filing and the change, and a harness that has them takes the work.");
    factory.ok(&["project", "forbid", "bookshop"]);
    factory.add_skills(&["draft"]);
    assert_eq!(problems(&change), lacks);
    assert_eq!(problems(&on_stand_in), lacks);
    for step in ["Build", "Publish", "open-pull-request", "merge"] {
        factory.stand_in.then(step, passed(Vec::new()));
    }
    let on_claude_code = filing("required", "claude-code");
    factory.ok(&[&on_claude_code[..], &["--wait"]].concat());
    assert!(factory.stand_in.script_is_spent());
}

#[test]
fn a_capability_a_checking_step_requires_is_one_of_the_harness_it_runs_on() {
    let factory = Factory::start("checking-capabilities");
    set_up_capabilities(
        &factory,
        "flow required\nrounds 1\nsession Build class=fast requires=live-question\nsession Review class=strong requires=token-usage back=Build\n",
    );
    let filing = |flow| ["work", "file", "bookshop", "A request.", "--flow", flow];
    let waiting = |flow| [&filing(flow)[..], &["--wait"]].concat();
    let asks = || {
        factory
            .stand_in
            .then("Build", question("Which?", "this one"))
    };
    let walks = || {
        for step in ["Build", "Review"] {
            factory.stand_in.then(step, passed(Vec::new()));
        }
    };
    // Review is the one step whose harness lacks what it requires
    let refused = |line: &[&str], harness: &str| {
        let run = factory.run(line);
        assert_eq!(run.status, 1, "{}{}", run.stdout, run.stderr);
        let problem =
            format!("step `Review` requires `token-usage`, which the harness `{harness}` lacks");
        assert_eq!(
            run.stderr,
            format!(
                "factory: refused (capability-missing): {problem}\n  flow: {problem} (capability-missing)\n"
            )
        );
    };

    factory.note("The harness of the works lacks the token usage Review requires. With no checking harness the flow is refused, and with one that has it a work walks.");
    let on_opencode = ["project", "harness", "bookshop", "opencode"];
    factory.ok(&on_opencode);
    refused(&filing("required"), "opencode");
    factory.ok(&[&on_opencode[..], &["--checking", "claude-code"]].concat());
    asks();
    factory.exits(10, &waiting("plain"));
    walks();
    factory.ok(&waiting("required"));

    factory.note("The checking harness has neither what Build nor what Review requires, and the harness of the works has both: a filing and a change of the flow of a work filed now are refused for Review alone.");
    let on_claude_code = ["project", "harness", "bookshop", "claude-code"];
    factory.ok(&[&on_claude_code[..], &["--checking", "stand-in"]].concat());
    refused(&filing("required"), "stand-in");
    asks();
    factory.exits(10, &waiting("plain"));
    refused(&["work", "flow", "w3", "required"], "stand-in");

    factory.note("The first work was filed while the project named the other checking harness, and keeps it.");
    walks();
    factory.ok(&["work", "flow", "w1", "required", "--wait"]);
    assert!(factory.stand_in.script_is_spent());

    factory.note("Of a harness that does not exist only that is told, and the checking step still has its own.");
    let run = factory.run(&[&filing("required")[..], &["--harness", "nowhere"]].concat());
    assert!(
        run.stderr.ends_with(
            "
  harness: no harness `nowhere` (unknown-harness)
  flow: step `Review` requires `token-usage`, which the harness `stand-in` lacks (capability-missing)
"
        ),
        "{}",
        run.stderr
    );
}

#[test]
fn a_change_of_the_harness_is_refused_for_what_the_remaining_steps_alone_require() {
    let factory = Factory::start("harness-capabilities");
    set_up_capabilities(
        &factory,
        "flow required\nrounds 1\nsession Plan class=strong requires=token-usage\nsession Build class=standard requires=live-question\nsession Review class=strong requires=skill-discovery,live-question back=Build\n",
    );
    // codex has what Review requires, but the change takes Review off it
    let naming = ["project", "harness", "bookshop", "claude-code"];
    factory.ok(&[&naming[..], &["--checking", "codex"]].concat());
    let stand_in = &factory.stand_in;
    // the lines of the refusal to put w1 on the harness, one for each problem, and those for what each step lacks there
    let problems = |harness: &str| {
        let run = factory.run(&["work", "harness", "w1", harness]);
        assert_eq!(run.status, 1, "{}{}", run.stdout, run.stderr);
        run.stderr.split_once('\n').unwrap().1.to_string()
    };
    let lacks = |harness: &str, lacked: &[(&str, &str)]| -> String {
        let problem = |(step, capability): &(&str, &str)| {
            format!(
                "  flow: step `{step}` requires `{capability}`, which the harness `{harness}` lacks (capability-missing)\n"
            )
        };
        lacked.iter().map(problem).collect()
    };
    let plan = ("Plan", "token-usage");
    let others = [
        ("Build", "live-question"),
        ("Review", "live-question"),
        ("Review", "skill-discovery"),
    ];

    factory.note("w1 runs on claude-code, its Review on codex, and it asks at Plan. opencode lacks what Plan requires, and the stand-in harness what every step does.");
    stand_in.then("Plan", question("Which?", "this one"));
    let filing = [
        "work",
        "file",
        "bookshop",
        "A request.",
        "--flow",
        "required",
        "--wait",
    ];
    factory.exits(10, &filing);
    assert_eq!(problems("opencode"), lacks("opencode", &[plan]));
    let every = [&[plan], &others[..]].concat();
    assert_eq!(problems("stand-in"), lacks("stand-in", &every));

    factory.note("w1 asks at Review, which goes back to Build and not to Plan. The stand-in harness is refused for both, and opencode, which lacks what Plan alone requires, takes the work.");
    for step in ["Plan", "Build"] {
        stand_in.then(step, passed(Vec::new()));
    }
    stand_in.then("Review", question("Which?", "this one"));
    let answering = ["answer", "w1", "This one.", "--wait"];
    factory.exits(10, &answering);
    assert_eq!(problems("stand-in"), lacks("stand-in", &others));
    factory.ok(&["work", "harness", "w1", "opencode"]);
    assert_eq!(
        factory.ok(&["work", "list"]),
        "w1  bookshop  required  opencode  waiting for the owner's answer at Review\n"
    );
    stand_in.then("Review", passed(Vec::new()));
    factory.ok(&answering);
    assert_eq!(stand_in.last_seen("Review").harness, "opencode");
}

#[test]
fn the_flows_a_step_names_for_child_works_are_checked_with_the_flow_of_the_work() {
    let factory = Factory::start("child-flows");
    set_up_capabilities(
        &factory,
        "flow required\nrounds 1\nsession Plan class=fast requires=token-usage\nsession Audit class=strong children=missing\nsession Split class=strong collected=publishing\nsession Nest class=strong children=nested\nsession Again class=strong children=publishing\n",
    );
    let add = |name: &str, steps: &str| {
        factory.write(name, &format!("flow {name}\nrounds 1\n{steps}"));
        factory.ok(&["flow", "add", name]);
    };
    add(
        "publishing",
        "session Build class=fast skill=draft requires=token-usage\noperation open-pull-request\noperation merge\n",
    );
    add(
        "nested",
        "session Audit class=fast requires=live-question children=publishing\n",
    );
    factory.ok(&["project", "forbid", "bookshop", "merge"]);
    // the lines of the refusal, one for each problem
    let problems = |line: &[&str]| {
        let run = factory.run(line);
        assert_eq!(run.status, 1, "{}{}", run.stdout, run.stderr);
        run.stderr.split_once('\n').unwrap().1.to_string()
    };
    let filing = |flow| {
        [
            "work",
            "file",
            "bookshop",
            "A request.",
            "--harness",
            "stand-in",
            "--flow",
            flow,
        ]
    };
    let every = "  flow: step `Plan` requires `token-usage`, which the harness `stand-in` lacks (capability-missing)
  flow: no flow `missing` for project `bookshop` (unknown-flow)
  flow: step `Split` collects child works by flow `publishing`, which holds `open-pull-request` (child-flow-operation)
  flow: step `Split` collects child works by flow `publishing`, which holds `merge` (child-flow-operation)
  flow: project `bookshop` forbids `merge`, which flow `publishing` holds (operation-forbidden)
  flow: step `Build` of flow `publishing` names the skill `draft`, which project `bookshop` does not know: add it with `factory skill add <directory>` (unknown-skill)
  flow: step `Build` of flow `publishing` requires `token-usage`, which the harness `stand-in` lacks (capability-missing)
  flow: step `Nest` names for child works the flow `nested`, which lists child works itself (child-flow-children)
  flow: step `Audit` of flow `nested` requires `live-question`, which the harness `stand-in` lacks (capability-missing)
";

    factory.note("A filing tells what is wrong with the flow of the work and with each flow its steps name for child works, those faults once where two steps name one flow. Nothing is recorded and nothing runs.");
    assert_eq!(problems(&filing("required")), every);
    assert_eq!(factory.ok(&["work", "list", "--all"]), "");
    assert!(factory.stand_in.seen().is_empty());

    factory.note("A change of the flow of a waiting work is refused for the same, and the work stays as it was.");
    factory
        .stand_in
        .then("Build", question("Which?", "this one"));
    factory.exits(10, &[&filing("plain")[..], &["--wait"]].concat());
    assert_eq!(problems(&["work", "flow", "w1", "required"]), every);
    assert_eq!(
        factory.ok(&["work", "list"]),
        "w1  bookshop  plain  stand-in  waiting for the owner's answer at Build\n"
    );

    factory.note("Child works that stand alone may run a flow with operations, and a flow that names itself lists child works.");
    factory.add_skills(&["draft"]);
    factory.ok(&["project", "forbid", "bookshop"]);
    add("alone", "session Audit class=fast children=publishing\n");
    add("itself", "session Audit class=fast children=itself\n");
    let on_claude_code = |flow| {
        let mut line = filing(flow).to_vec();
        line[5] = "claude-code";
        line
    };
    assert_eq!(
        problems(&on_claude_code("itself")),
        "  flow: step `Audit` names for child works the flow `itself`, which lists child works itself (child-flow-children)\n"
    );
    factory
        .stand_in
        .then("Audit", question("Which?", "this one"));
    factory.exits(10, &[&on_claude_code("alone")[..], &["--wait"]].concat());
    assert!(factory.stand_in.script_is_spent());
}

#[test]
fn a_change_of_the_harness_is_refused_for_what_the_child_works_of_the_steps_ahead_require() {
    let factory = Factory::start("child-capabilities");
    set_up_capabilities(
        &factory,
        "flow required\nrounds 1\nsession Audit class=strong children=counted\nsession Report class=fast\n",
    );
    let counted = |settings: &str| {
        let text = format!("flow counted\nrounds 1\nsession Build class=fast{settings}\n");
        factory.write("counted.flow", &text);
        factory.ok(&["flow", "add", "counted.flow"]);
    };
    counted(" requires=token-usage");
    let filing = [
        "work",
        "file",
        "bookshop",
        "A request.",
        "--harness",
        "claude-code",
        "--flow",
        "required",
        "--wait",
    ];
    let stand_in = &factory.stand_in;
    let asks = || question("Which?", "this one");
    stand_in.then("Audit", asks());
    factory.exits(10, &filing);
    let refused = || {
        let run = factory.run(&["work", "harness", "w1", "stand-in"]);
        assert_eq!(run.status, 1, "{}{}", run.stdout, run.stderr);
        let problem = "step `Build` of flow `counted` requires `token-usage`, which the harness `stand-in` lacks";
        assert_eq!(
            run.stderr,
            format!(
                "factory: refused (capability-missing): {problem}\n  flow: {problem} (capability-missing)\n"
            )
        );
    };

    factory.note("The child works of Audit run on the harness of their parent, which their flow does not let go to the stand-in harness.");
    refused();
    factory.note("The owner replaces that flow with one that requires nothing. The work keeps the one that was checked with it.");
    counted("");
    refused();

    factory.note("Past Audit no step ahead lists child works, and the work takes the harness.");
    stand_in.then("Audit", passed(Vec::new()));
    stand_in.then("Report", asks());
    let answering = ["answer", "w1", "This one.", "--wait"];
    factory.exits(10, &answering);
    factory.ok(&["work", "harness", "w1", "stand-in"]);
    stand_in.then("Report", passed(Vec::new()));
    factory.ok(&answering);
    assert!(stand_in.script_is_spent());
}

#[test]
fn a_checking_step_of_child_works_is_checked_on_the_harness_it_runs_on() {
    let factory = Factory::start("child-checking");
    set_up_capabilities(
        &factory,
        "flow required\nrounds 1\nsession Audit class=strong children=reviewed\nconsent Approve back=Audit\n",
    );
    // the project alone has the flow of the child works
    factory.write(
        "reviewed.flow",
        "flow reviewed\nrounds 1\nsession Build class=fast\nsession Review class=strong requires=token-usage back=Build\n",
    );
    factory.ok(&["flow", "add", "reviewed.flow", "--project", "bookshop"]);
    let runs_on = |harness, checking| {
        let line = ["project", "harness", "bookshop", harness, "--checking"];
        factory.ok(&[&line[..], &[checking]].concat());
    };
    let filing = |flow| ["work", "file", "bookshop", "A request.", "--flow", flow];
    let refused = |line: &[&str], harness: &str| {
        let run = factory.run(line);
        assert_eq!(run.status, 1, "{}{}", run.stdout, run.stderr);
        let problem = format!(
            "step `Review` of flow `reviewed` requires `token-usage`, which the harness `{harness}` lacks"
        );
        assert_eq!(
            run.stderr,
            format!(
                "factory: refused (capability-missing): {problem}\n  flow: {problem} (capability-missing)\n"
            )
        );
    };
    let stand_in = &factory.stand_in;

    factory.note("The checking harness lacks the token usage that Review of the child works requires, and the harness of the works has it: a filing and a change of the flow are refused.");
    runs_on("claude-code", "stand-in");
    refused(&filing("required"), "stand-in");
    stand_in.then("Build", question("Which?", "this one"));
    factory.exits(10, &[&filing("plain")[..], &["--wait"]].concat());
    refused(&["work", "flow", "w1", "required"], "stand-in");

    factory.note("With the two harnesses the other way round the work is taken.");
    runs_on("stand-in", "claude-code");
    stand_in.then("Audit", listed(&["Fix the list."], Vec::new()));
    factory.exits(10, &[&filing("required")[..], &["--wait"]].concat());

    factory.note("A change of the harness takes the checking steps along. The work waits behind Audit, and a consent not passed would lead back to it.");
    refused(&["work", "harness", "w2", "opencode"], "opencode");
    assert!(stand_in.script_is_spent());
}

#[test]
fn a_work_cannot_name_an_earlier_work_that_has_not_ended() {
    let factory = Factory::start("earlier");
    factory.write(
        "one.flow",
        "flow one\nrounds 1\nsession Build class=standard\n",
    );
    factory.ok(&[
        "project",
        "add",
        "bookshop",
        "--repository",
        "api=github:owner/api",
        "--base",
        "main",
    ]);
    factory.ok(&["flow", "add", "--project", "bookshop", "one.flow"]);
    factory
        .stand_in
        .then("Build", crate::support::question("Which?", "this one"));
    factory.exits(
        10,
        &[
            "work",
            "file",
            "bookshop",
            "--flow",
            "one",
            "--harness",
            "stand-in",
            "--wait",
            "First.",
        ],
    );
    let run = factory.run(&[
        "work",
        "file",
        "bookshop",
        "--flow",
        "one",
        "--harness",
        "stand-in",
        "--earlier",
        "w1",
        "Second.",
    ]);
    assert_eq!(run.status, 1);
    assert!(run.stderr.contains("earlier-not-ended"), "{}", run.stderr);
}

#[test]
fn the_owner_withdraws_a_standing_answer() {
    let factory = Factory::start("answers");
    factory.ok(&["answers", "add", "Keep texts true."]);
    factory.ok(&["answers", "remove", "1"]);
    assert!(
        !factory
            .ok(&["answers", "list"])
            .contains("Keep texts true.")
    );
}

#[test]
fn a_project_that_forbids_merge_refuses_a_flow_that_merges_and_keeps_the_waiting_variant() {
    let factory = Factory::start("forbid-merge");
    factory.write(
        "merging.flow",
        "flow merging\nrounds 1\nsession Build class=fast\noperation open-pull-request\noperation merge\n",
    );
    factory.write(
        "waiting.flow",
        "flow waiting\nrounds 1\nsession Build class=fast\noperation open-pull-request\noperation wait-for-merge\n",
    );
    factory.ok(&[
        "project",
        "add",
        "client",
        "--repository",
        "api=github:owner/api",
        "--base",
        "main",
        "--forbid",
        "merge",
    ]);
    let unknown = factory.run(&[
        "project",
        "add",
        "other",
        "--repository",
        "api=github:owner/api",
        "--base",
        "main",
        "--forbid",
        "deploy",
    ]);
    assert_eq!(unknown.status, 1, "{}", unknown.stdout);
    assert!(
        unknown.stderr.contains("`deploy` is not an operation"),
        "{}",
        unknown.stderr
    );
    let refused = factory.run(&["flow", "add", "merging.flow", "--project", "client"]);
    assert_eq!(refused.status, 1);
    assert!(
        refused.stderr.contains("project `client` forbids `merge`"),
        "{}",
        refused.stderr
    );
    factory.ok(&["flow", "add", "merging.flow"]);
    factory.ok(&["flow", "add", "waiting.flow", "--project", "client"]);
    let filed = factory.run(&[
        "work",
        "file",
        "client",
        "--flow",
        "merging",
        "--harness",
        "stand-in",
        "A request.",
    ]);
    assert_eq!(filed.status, 1);
    assert!(
        filed.stderr.contains("project `client` forbids `merge`"),
        "{}",
        filed.stderr
    );
    factory.ok(&[
        "work",
        "file",
        "client",
        "--flow",
        "waiting",
        "--harness",
        "stand-in",
        "A request.",
    ]);
}

#[test]
fn a_scenario_that_passed_leaves_no_root() {
    // no work is filed: an idle engine writes nothing once `start` returned, so nothing comes back into the root
    let factory = Factory::start("leaves-no-root");
    let root = factory.root.clone();
    drop(factory);
    assert!(!root.exists(), "{} stayed", root.display());
}
