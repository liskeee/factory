use std::io::BufReader;
use std::os::unix::net::UnixStream;

use contracts::{Greeting, Hello, ProtocolRange, Request, Response, SentFile};
use domain::StartReason;
use workflow::StepRequest;

use crate::support::{Factory, file, holds, not_passed, passed, question};

const FLOW: &str = "flow build
rounds 1
session Build class=standard
session Review class=strong back=Build
consent Approve back=Build
";

fn set_up(factory: &Factory) {
    factory.write("build.flow", FLOW);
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
    factory.ok(&["flow", "add", "build.flow", "--project", "bookshop"]);
    factory.ok(&["project", "flow", "bookshop", "build"]);
}

fn refused(factory: &Factory, status: i32, arguments: &[&str], said: &str) {
    let run = factory.run(arguments);
    assert_eq!(run.status, status, "{}{}", run.stdout, run.stderr);
    assert!(run.stderr.contains(said), "{said} in {}", run.stderr);
}

fn factory_files(request: &StepRequest) -> Vec<&str> {
    request
        .folder
        .iter()
        .map(|file| file.path.as_str())
        .filter(|path| path.starts_with("factory/"))
        .collect()
}

#[test]
fn a_remark_and_the_attachments_of_the_owner_are_files_for_the_next_session() {
    let factory = Factory::start("remarks");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    for (name, text) in [
        ("zażółć gęślą.txt", "a note\n"),
        (".gitignore", "*\n"),
        ("logo.svg", "<svg/>\n"),
        ("sizes.txt", "16 32\n"),
        ("wrong.txt", "too dark\n"),
    ] {
        factory.write(name, text);
    }
    let whole = factory.path("zażółć gęślą.txt");

    factory.note("The owner files a work with two files, one named by its whole path.");
    stand_in
        .then("Build", question("Which size?", "both"))
        .then("Build", passed(vec![file("logo.md", "drawn\n")]))
        .then("Review", passed(Vec::new()));
    stand_in.hold();
    let filing = factory.begin(&[
        "work",
        "file",
        "bookshop",
        "Draw the logo.",
        "--attach",
        whole.to_str().unwrap(),
        "--attach",
        ".gitignore",
        "--wait",
    ]);
    stand_in.wait_running("Build");
    let first = stand_in.last_seen("Build");
    assert_eq!(
        holds(
            &first.folder,
            "factory/attachments/request/zażółć gęślą.txt"
        )
        .as_deref(),
        Some("a note\n")
    );
    assert_eq!(
        holds(&first.folder, "factory/attachments/request/.gitignore").as_deref(),
        Some("*\n")
    );

    factory.note("A remark during a session neither reaches it nor moves the work.");
    assert_eq!(
        factory.ok(&[
            "work",
            "remark",
            "w1",
            "Start from the old logo.",
            "--attach",
            "logo.svg"
        ]),
        "added a remark to w1\n"
    );
    assert!(!stand_in.stopped("w1"));
    let show = factory.ok(&["work", "show", "w1"]);
    assert!(
        show.contains("owner's remark factory/remarks/1.md"),
        "{show}"
    );
    stand_in.release();
    assert_eq!(filing.finish(&factory).status, 10);
    factory.exits(10, &["answer", "--wait", "w1", "Both."]);

    factory.note("The question was answered; the next session holds the remark and its file.");
    let answered = stand_in.last_seen("Build");
    assert_eq!(
        factory_files(&answered),
        [
            "factory/answers/1.md",
            "factory/attachments/remarks/1/logo.svg",
            "factory/attachments/request/.gitignore",
            "factory/attachments/request/zażółć gęślą.txt",
            "factory/remarks/1.md",
            "factory/request.md",
        ]
    );
    assert_eq!(
        holds(&answered.folder, "factory/remarks/1.md").as_deref(),
        Some("Start from the old logo.\n")
    );
    assert_eq!(answered.start_reason, StartReason::AfterAnswer);

    factory.note("A remark at a consent step leaves the work waiting there.");
    factory.ok(&["work", "remark", "w1", "The green one."]);
    let show = factory.ok(&["work", "show", "w1"]);
    assert!(
        show.contains("waiting for the owner's consent at Approve"),
        "{show}"
    );

    factory.note("The remark of a consent carries a file, and so does an answer.");
    stand_in
        .then("Build", question("Which shade?", "light"))
        .then("Build", passed(Vec::new()))
        .then("Review", passed(Vec::new()));
    factory.exits(
        10,
        &[
            "consent",
            "w1",
            "fail",
            "--remark",
            "Not this one.",
            "--attach",
            "wrong.txt",
            "--wait",
        ],
    );
    assert_eq!(
        stand_in.last_seen("Build").reason.as_deref(),
        Some(
            "The owner did not pass the consent step Approve and remarked:\nNot this one.\nThe owner attached to it: factory/attachments/remarks/3/wrong.txt in the work folder."
        )
    );
    factory.ok(&["work", "remark", "w1", "A remark before the answer."]);
    factory.exits(
        10,
        &[
            "answer",
            "w1",
            "Light.",
            "--attach",
            "sizes.txt",
            "--attach",
            "logo.svg",
            "--wait",
        ],
    );
    let build = stand_in.last_seen("Build");
    assert_eq!(
        build.answered,
        [
            "Question: Which shade?\n\nAnswer: Light.\nThe owner attached to it: factory/attachments/answers/2/sizes.txt, factory/attachments/answers/2/logo.svg in the work folder.\n"
        ]
    );
    assert!(
        build.reason.unwrap().contains("Not this one."),
        "a remark between the question and the answer hides nothing of the visit"
    );

    let files = factory.ok(&["work", "files", "w1"]);
    for (path, changed_by) in [
        ("factory/attachments/request/.gitignore", "filing"),
        ("factory/attachments/remarks/1/logo.svg", "owner's remark"),
        ("factory/attachments/answers/2/sizes.txt", "owner's answer"),
        ("factory/remarks/4.md", "owner's remark"),
    ] {
        assert!(
            files
                .lines()
                .any(|line| line.starts_with(path) && line.ends_with(changed_by)),
            "{path} by {changed_by} in {files}"
        );
    }
    assert_eq!(
        factory.ok(&[
            "work",
            "read",
            "w1",
            "factory/attachments/remarks/1/logo.svg"
        ]),
        "<svg/>\n"
    );

    factory.ok(&["work", "end", "w1"]);
    refused(
        &factory,
        1,
        &["work", "remark", "w1", "Too late."],
        "(already-ended)",
    );
    assert!(stand_in.script_is_spent());
}

#[test]
fn a_remark_at_a_stop_changes_nothing_of_the_command_that_answers_the_stop() {
    let factory = Factory::start("remark-stop");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    let review = || not_passed("review.md", vec![file("review.md", "Too dark.\n")]);
    stand_in
        .then("Build", passed(Vec::new()))
        .then("Review", review())
        .then("Build", passed(Vec::new()))
        .then("Review", review());
    factory.exits(
        11,
        &["work", "file", "bookshop", "Draw the logo.", "--wait"],
    );
    factory.ok(&["work", "remark", "w1", "One more try."]);
    stand_in
        .then("Build", passed(Vec::new()))
        .then("Review", passed(Vec::new()));
    factory.exits(10, &["work", "retry", "w1", "--wait"]);
    let build = stand_in.last_seen("Build");
    assert_eq!(build.start_reason, StartReason::OwnerCommand);
    assert_eq!(
        build.reason.as_deref(),
        Some(
            "The step Review did not pass and sent the work back; its report is steps/review.md in the work folder."
        )
    );
    let view: serde_json::Value =
        serde_json::from_str(&factory.ok(&["work", "show", "w1", "--json"])).unwrap();
    let consent = &view["ok"]["consent"];
    assert_eq!(
        consent["rounds_used_by"].as_array().map(Vec::len),
        Some(2),
        "{view}"
    );

    factory.note("`back` carries files with its remark as well.");
    factory.write("light.txt", "lighter\n");
    stand_in
        .then("Build", passed(Vec::new()))
        .then("Review", review());
    factory.exits(11, &["consent", "w1", "fail", "--remark", "No.", "--wait"]);
    stand_in
        .then("Build", passed(Vec::new()))
        .then("Review", passed(Vec::new()));
    factory.exits(
        10,
        &[
            "work",
            "back",
            "w1",
            "--to",
            "Build",
            "--remark",
            "Lighter.",
            "--attach",
            "light.txt",
            "--wait",
        ],
    );
    assert_eq!(
        stand_in.last_seen("Build").reason.as_deref(),
        Some(
            "The owner sent the work back to this step and remarked:\nLighter.\nThe owner attached to it: factory/attachments/remarks/3/light.txt in the work folder."
        )
    );
}

#[test]
fn a_command_with_an_attachment_that_cannot_enter_is_refused_as_a_whole() {
    let factory = Factory::start("attachments-refused");
    set_up(&factory);
    factory.write("notes.txt", "a note\n");
    factory.write("two\nlines.txt", "a note\n");
    std::fs::create_dir(factory.path("other")).unwrap();
    factory.write("other/notes.txt", "another note\n");
    factory.write("other/.git", "a note\n");
    std::fs::File::create(factory.path("large.bin"))
        .unwrap()
        .set_len(20_000_001)
        .unwrap();
    let filing = |attached: &[&str]| {
        let mut arguments = vec!["work", "file", "bookshop", "Draw the logo."];
        for path in attached {
            arguments.extend(["--attach", path]);
        }
        arguments
            .iter()
            .map(|argument| argument.to_string())
            .collect::<Vec<_>>()
    };
    for (attached, status, said) in [
        (
            &["notes.txt", "other/notes.txt"][..],
            2,
            "two attachments are named `notes.txt`",
        ),
        (
            &["large.bin"],
            1,
            "(client-failed): large.bin holds more than the limit of 20000000 bytes",
        ),
        (&["absent.txt"], 1, "(client-failed): absent.txt: "),
        (&["other"], 1, "(client-failed): other"),
        (&["two\nlines.txt"], 1, "(attachment-invalid)"),
        (&["other/.git"], 1, "(attachment-invalid)"),
    ] {
        let arguments = filing(attached);
        let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
        refused(&factory, status, &arguments, said);
    }

    factory.note("The engine holds the limit itself, for a client that does not.");
    let sent = |attachments| {
        let stream = UnixStream::connect(factory.path("run/factory/engine.sock")).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut writer = stream;
        let hello = Hello {
            component: "test".into(),
            version: "0".into(),
            protocol: ProtocolRange::supported(),
        };
        contracts::write_message(&mut writer, &hello).unwrap();
        let _: Greeting = contracts::read_message(&mut reader).unwrap();
        let request = Request::FileWork {
            project: "bookshop".into(),
            flow: None,
            harness: None,
            earlier: None,
            repositories: Vec::new(),
            request: " ".into(),
            attachments,
        };
        contracts::write_message(&mut writer, &request).unwrap();
        match contracts::read_message(&mut reader).unwrap() {
            Response::Refused(failure) => failure
                .problems
                .into_iter()
                .map(|problem| (problem.code, problem.description))
                .collect::<Vec<_>>(),
            Response::Ok(reply) => panic!("{reply:?}"),
        }
    };
    let named = |path: &str, bytes| SentFile {
        path: path.into(),
        content: vec![0; bytes],
    };
    let problems = sent(vec![
        named("a.bin", 20_000_001),
        named("../b", 1),
        named("c", 1),
        named("c", 1),
    ]);
    let codes: Vec<&str> = problems.iter().map(|(code, _)| code.as_str()).collect();
    assert_eq!(
        codes,
        [
            "empty-request",
            "attachment-too-large",
            "attachment-invalid",
            "attachment-invalid"
        ]
    );
    assert_eq!(
        problems[1].1,
        "the attachment `a.bin` holds more than the limit of 20000000 bytes"
    );
    assert_eq!(factory.ok(&["work", "list", "--all"]), "");

    factory.note("A file goes with a remark, and a remark needs a text and a work.");
    factory.stand_in.then("Build", question("Which?", "this"));
    factory.exits(10, &["work", "file", "bookshop", "Draw it.", "--wait"]);
    refused(
        &factory,
        2,
        &["consent", "w1", "pass", "--attach", "notes.txt"],
        "--attach goes with --remark",
    );
    refused(&factory, 1, &["work", "remark", "w1", " "], "(empty-text)");
    refused(
        &factory,
        1,
        &["work", "remark", "w9", "A"],
        "(unknown-work)",
    );
    refused(
        &factory,
        2,
        &["work", "remark", "w1", "A", "--wait"],
        "unexpected `--wait`",
    );
    assert!(
        !factory
            .ok(&["work", "files", "w1"])
            .contains("factory/remarks")
    );
}
