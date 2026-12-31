use std::fs::{self, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::process::Stdio;
use std::thread;

use contracts::{
    CLIENT, Reply, RepositoryChoice, RepositorySetting, Request, RequestRefusal, Response,
    SentFile, SentRequest,
};
use serde_json::{Value, json};

use crate::executor::{show_until, show_work_until};
use crate::hold::no_login;
use crate::peers::answers;
use crate::store::{STORE, at_next};
use crate::support::{Factory, identified, passed, question, read};

pub const ONE: &str = "9f2c4e0b7a6d4c1e8f3a5b2d7c9e0f1a";
pub const OTHER: &str = "00000000000000000000000000000001";

fn set_up(factory: &Factory) {
    factory.write(
        "quick.flow",
        "flow quick\nrounds 1\nsession Build class=standard\nconsent Approve back=Build\n",
    );
    factory.note("The owner sets up a project with a flow of one session and one consent.");
    let api = "api=github:owner/api";
    factory.ok(&[
        "project",
        "add",
        "bookshop",
        "--repository",
        api,
        "--base",
        "main",
    ]);
    factory.ok(&["flow", "add", "quick.flow"]);
}

fn filing(request: &str) -> Request {
    Request::FileWork {
        project: "bookshop".into(),
        flow: Some("quick".into()),
        harness: Some("stand-in".into()),
        earlier: None,
        repositories: Vec::new(),
        request: request.into(),
        attachments: Vec::new(),
    }
}

fn consent() -> Request {
    Request::Consent {
        work: "w1".into(),
        passed: true,
        remark: None,
        attachments: Vec::new(),
        strike: None,
    }
}

fn answer(text: &str) -> Request {
    Request::Answer {
        work: "w1".into(),
        text: text.into(),
        keep: None,
        attachments: Vec::new(),
    }
}

// a command under an identity that the test chose
pub fn under(identity: &str, request: Request) -> SentRequest {
    SentRequest {
        identity: Some(identity.into()),
        sent_at: Some("2026-12-01T10:15:00Z".into()),
        request,
    }
}

pub fn look_up(factory: &Factory, identity: &str) -> Response {
    factory.exchange(Request::ShowReceipt {
        identity: identity.into(),
        sent_at: None,
    })
}

// the receipt that a reply holds, without the digest and the time, which it gives beside it
pub fn receipt(response: Response) -> (Value, String, String) {
    let mut shown = response.with_nulls();
    let mut receipt = shown["ok"].take();
    assert_eq!(receipt["reply"], "receipt", "{response:?}");
    let [digest, time] = ["digest", "accepted_at"].map(|field| {
        let value = receipt.as_object_mut().unwrap().remove(field).unwrap();
        value.as_str().unwrap().to_string()
    });
    (receipt, digest, time)
}

pub fn refusal(response: Response) -> RequestRefusal {
    match response {
        Response::Refused(failure) => failure,
        Response::Ok(reply) => panic!("{reply:?}"),
    }
}

pub fn log(factory: &Factory) -> String {
    read(&factory.path("data/factory/workspace/events.jsonl"))
}

// the time of the record that holds the receipt of this command
fn recorded_at(factory: &Factory, identity: &str) -> u64 {
    let log = log(factory);
    let receipt = format!("\"identity\":\"{identity}\"");
    let record = log.lines().find(|record| record.contains(&receipt));
    let record: Value = serde_json::from_str(record.unwrap()).unwrap();
    record["at"].as_u64().unwrap()
}

// the kinds of the events in the last record
pub fn last_events(factory: &Factory) -> Vec<String> {
    let record: Value = serde_json::from_str(log(factory).lines().last().unwrap()).unwrap();
    let events = record["events"].as_array().unwrap().iter();
    events
        .map(|event| event["event"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn a_command_sent_twice_is_carried_out_once_and_answered_with_its_receipt_then() {
    let factory = Factory::start("receipts-twice");
    set_up(&factory);
    factory.stand_in.then("Build", passed(Vec::new()));

    factory.note("A client files one work twice with one identity.");
    let filed = factory.send(under(ONE, filing("Add price alerts.")));
    assert_eq!(filed, Response::Ok(Reply::WorkFiled { work: "w1".into() }));
    let mut again = under(ONE, filing("Add price alerts."));
    // the time is no part of what the command means
    again.sent_at = Some("2026-12-01T10:16:00Z".into());
    let (shown, digest, time) = receipt(factory.send(again));
    assert_eq!(
        shown,
        json!({"reply": "receipt", "identity": ONE, "authority": "owner", "command": "file-work",
            "target": "w1", "precondition": "", "state": "completed", "retry_safe": false,
            "failure": null})
    );
    assert_eq!(digest.len(), 64);
    assert_eq!(time, contracts::utc(recorded_at(&factory, ONE)));
    let works = factory.ok(&["work", "list", "--all"]);
    assert_eq!(works.lines().count(), 1, "{works}");

    factory.note("It consents twice with one identity, and the work has moved on in between.");
    show_until(&factory, "waiting for the owner's consent at Approve");
    let first = factory.send(under(OTHER, consent()));
    assert_eq!(first, Response::Ok(Reply::Done));
    let show = factory.ok(&["work", "show", "w1"]);
    assert!(show.contains("status: ended\n"), "{show}");
    let (shown, digest, _) = receipt(factory.send(under(OTHER, consent())));
    assert_eq!(shown["precondition"], "waiting-consent Approve 1");
    assert_eq!(shown["target"], "w1");
    assert_eq!(shown["state"], "completed");
    let (_, kept, _) = receipt(look_up(&factory, OTHER));
    assert_eq!(digest, kept);

    factory.note("It uses the identities again for other content.");
    // the cleanup of w1 may be recorded meanwhile, and it is no command
    let commands = || log(&factory).matches("command-received").count();
    let before = commands();
    let files = |content: &[u8]| Request::AddSkill {
        project: None,
        skill: "review".into(),
        files: vec![SentFile::new("SKILL.md".into(), content.to_vec())],
    };
    let mut changed = consent();
    if let Request::Consent { passed, .. } = &mut changed {
        *passed = false;
    }
    let mut struck = consent();
    if let Request::Consent { strike, .. } = &mut struck {
        *strike = Some(vec![1]);
    }
    for (identity, request, kept) in [
        (ONE, filing("Add price alarms."), "file-work w1"),
        (ONE, consent(), "file-work w1"),
        (OTHER, changed, "consent w1"),
        (OTHER, struck, "consent w1"),
    ] {
        let failure = refusal(factory.send(under(identity, request)));
        assert_eq!(failure.code, "identity-reused");
        assert_eq!((failure.retry_safe, &failure.state), (false, &None));
        let told = format!("`{identity}` is the identity of another command: {kept}, completed");
        assert!(failure.description.starts_with(&told), "{failure:?}");
    }
    assert_eq!(commands(), before);
    let third = &ONE.replace('9', "8");
    let added = factory.send(under(third, files(b"one")));
    assert!(matches!(added, Response::Ok(Reply::SkillAdded { .. })));
    let failure = refusal(factory.send(under(third, files(b"two"))));
    assert_eq!(failure.code, "identity-reused");
    let (shown, ..) = receipt(factory.send(under(third, files(b"one"))));
    assert_eq!(shown["target"], Value::Null);
    let skill = factory.path("data/factory/workspace/skills/review/SKILL.md");
    assert_eq!(read(&skill), "one");
}

#[test]
fn a_new_order_and_a_given_repository_have_receipts_and_a_second_copy_of_each_changes_nothing() {
    let factory = Factory::start("receipts-repositories");
    set_up(&factory);
    let adding = ["project", "repository", "bookshop", "--base", "main"];
    factory.ok(&[&adding[..], &["web=github:owner/web"]].concat());
    let stand_in = &factory.stand_in;
    stand_in.then("Build", question("Which price?", "the lowest"));
    let mut filing = filing("Add price alerts.");
    if let Request::FileWork { repositories, .. } = &mut filing {
        repositories.push(RepositoryChoice {
            name: "api".into(),
            writable: true,
            base: None,
        });
    }
    factory.exchange(filing);
    show_until(&factory, "waiting for the owner's answer at Build");
    let order = Request::SetRepositoryOrder {
        project: "bookshop".into(),
        repositories: vec!["web".into(), "api".into()],
    };
    let given = Request::GiveRepository {
        work: "w1".into(),
        repository: "web".into(),
        writable: false,
    };
    for (identity, request, command, target, precondition, event) in [
        (
            ONE,
            order,
            "set-repository-order",
            "bookshop",
            "",
            "project-set",
        ),
        (
            OTHER,
            given,
            "give-repository",
            "w1",
            "waiting-answer Build 1",
            "repository-given",
        ),
    ] {
        let send = || factory.send(under(identity, request.clone()));
        assert_eq!(send(), Response::Ok(Reply::Done));
        assert_eq!(last_events(&factory), ["command-received", event]);
        let before = log(&factory);
        let (shown, ..) = receipt(send());
        assert_eq!(
            shown,
            json!({"reply": "receipt", "identity": identity, "authority": "owner", "command": command,
                "target": target, "precondition": precondition, "state": "completed",
                "retry_safe": false, "failure": null})
        );
        assert_eq!(log(&factory), before);
    }
}

#[test]
fn of_two_connections_with_one_identity_at_once_one_files_the_work() {
    let factory = Factory::start("receipts-at-once");
    set_up(&factory);
    factory.stand_in.then("Build", passed(Vec::new()));
    let channel = factory.path("run/factory/engine.sock");
    let own = CLIENT.hello("factory", env!("CARGO_PKG_VERSION"));
    // both have opened their connection before one of them sends
    let opened = [(); 2].map(|()| contracts::connect(&channel, "engine", &CLIENT, &own).unwrap());
    let mut answers = thread::scope(|scope| {
        let sent = opened.map(|(mut reader, mut writer)| {
            scope.spawn(move || {
                let filing = under(ONE, filing("Add price alerts."));
                contracts::send_message(&mut writer, filing).unwrap();
                contracts::receive_message(&CLIENT, &mut reader).unwrap()
            })
        });
        sent.map(|answer| answer.join().unwrap())
    });
    let filed = Response::Ok(Reply::WorkFiled { work: "w1".into() });
    if answers[0] != filed {
        answers.reverse();
    }
    let [first, second] = answers;
    assert_eq!(first, filed);
    assert_eq!(receipt(second).0["target"], "w1");
    let works = factory.ok(&["work", "list", "--all"]);
    assert_eq!(works.lines().count(), 1, "{works}");
}

#[test]
fn a_refused_command_keeps_a_failed_receipt_and_its_second_copy_is_not_carried_out() {
    let factory = Factory::start("receipts-refused");
    set_up(&factory);
    let stand_in = &factory.stand_in;
    stand_in.then("Build", question("Which price?", "the lowest"));
    stand_in.hold();
    factory.exchange(filing("Add price alerts."));
    stand_in.wait_running("Build");

    factory.note("A client answers a work that asks nothing yet.");
    let command = || under(ONE, answer("The highest."));
    let failure = refusal(factory.send(command()));
    assert_eq!(failure.code, "no-question");
    assert_eq!(failure.state.as_deref(), Some("failed"));
    assert_eq!(last_events(&factory), ["command-received"]);

    factory.note("The work asks its question, and the answer arrives a second time.");
    stand_in.release();
    let asks = "waiting for the owner's answer at Build";
    show_until(&factory, asks);
    let before = log(&factory);
    let (shown, ..) = receipt(factory.send(command()));
    let told = "work `…` waits for no answer; it is now at Build 1";
    let problem = json!({"code": "no-question", "field": "work", "description": told});
    let failure = json!({"code": "no-question", "description": told,
        "retry_safe": false, "problems": [problem]});
    assert_eq!(
        shown,
        json!({"reply": "receipt", "identity": ONE, "authority": "owner", "command": "answer",
            "target": "w1", "precondition": "running Build 1", "state": "failed",
            "retry_safe": false, "failure": failure})
    );
    assert_eq!(log(&factory), before);
    assert!(factory.ok(&["work", "show", "w1"]).contains(asks));

    factory.note("A filing that is refused acts on its project, and a command on a work that is not there on that.");
    let mut wrong = filing("");
    if let Request::FileWork { flow, .. } = &mut wrong {
        *flow = Some("slow".into());
    }
    let failure = refusal(factory.send(under(OTHER, wrong)));
    assert_eq!(
        (failure.code.as_str(), failure.problems.len()),
        ("refused", 2)
    );
    let (shown, ..) = receipt(look_up(&factory, OTHER));
    assert_eq!([&shown["target"], &shown["precondition"]], ["bookshop", ""]);
    assert_eq!(shown["failure"]["problems"].as_array().unwrap().len(), 2);
    let third = &ONE.replace('9', "8");
    let pass = Request::Pass { work: "w9".into() };
    assert_eq!(
        refusal(factory.send(under(third, pass))).code,
        "unknown-work"
    );
    let (shown, ..) = receipt(look_up(&factory, third));
    assert_eq!([&shown["target"], &shown["precondition"]], ["w9", ""]);
}

#[test]
fn a_command_that_finds_its_value_set_already_leaves_a_record_with_its_receipt_alone() {
    let factory = Factory::start("receipts-unchanged");
    let limit = Request::SetHarnessLimit {
        harness: "stand-in".into(),
        limit: std::num::NonZeroU32::new(2),
    };
    let set = |identity| factory.send(under(identity, limit.clone()));
    assert_eq!(set(ONE), Response::Ok(Reply::Done));
    assert_eq!(
        last_events(&factory),
        ["command-received", "harness-limit-set"]
    );
    let records = log(&factory).lines().count();
    assert_eq!(set(OTHER), Response::Ok(Reply::Done));
    assert_eq!(last_events(&factory), ["command-received"]);
    assert_eq!(log(&factory).lines().count(), records + 1);
    let (shown, ..) = receipt(look_up(&factory, OTHER));
    assert_eq!(shown["target"], "stand-in");
    assert_eq!(shown["state"], "completed");

    factory.note("A skill, which brings files into the store, is one record with its receipt too.");
    let added = factory.exchange(Request::AddSkill {
        project: None,
        skill: "review".into(),
        files: vec![SentFile::new("SKILL.md".into(), b"one".to_vec())],
    });
    assert!(matches!(added, Response::Ok(Reply::SkillAdded { .. })));
    assert_eq!(last_events(&factory), ["command-received", "skill-added"]);
}

#[test]
fn the_receipt_of_a_refused_command_leaves_out_what_its_refusal_quotes() {
    const SECRET: &str = "hunter2";
    let factory = Factory::start("receipts-quotes");
    // the marks inside the address are those that the refusal sets around it
    let address = format!("https://x-access-token:{SECRET}`{SECRET}`{SECRET}@github.com/owner/api");
    let project = Request::AddProject {
        project: "bookshop".into(),
        repositories: vec![RepositorySetting {
            name: "api".into(),
            address,
            base: "main".into(),
        }],
        forbidden: Vec::new(),
    };
    let harness = Request::AddHarness {
        text: json!({"name": "kilo", "title": "Kilo", "program": "kilo", "login": SECRET})
            .to_string(),
    };
    let flow = |line: &str| Request::AddFlow {
        project: None,
        text: format!("flow quick\nrounds 1\n{line}\n"),
    };
    // the refusal repeats the word up to the comma with no marks around it, and here the word holds marks itself
    let requires = format!("session Build class=fast requires=\"{SECRET}`{SECRET},remark\"");
    for (at, (request, code, kept)) in [
        (
            project,
            "address-invalid",
            "`…` is no address of the form github:<owner>/<repository>",
        ),
        (
            harness,
            "harness-invalid",
            "invalid type: string \"…\", expected a sequence at line 1 column 18",
        ),
        (flow(SECRET), "flow-invalid", "line 3: unknown keyword `…`"),
        (
            flow(&requires),
            "flow-invalid",
            "line 3: `…` names no harness capability",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let identity = format!("{at:032x}");
        let told = refusal(factory.send(under(&identity, request)));
        assert_eq!(told.code, code);
        assert!(told.description.contains(SECRET), "{told:?}");
        let (shown, ..) = receipt(look_up(&factory, &identity));
        let field = &told.problems[0].field;
        let problem = json!({"code": code, "field": field, "description": kept});
        assert_eq!(
            shown["failure"],
            json!({"code": code, "description": kept, "retry_safe": false, "problems": [problem]})
        );
    }
    let log = log(&factory);
    assert!(!log.contains(SECRET), "{log}");
}

#[test]
fn a_command_whose_identity_the_engine_called_unknown_is_refused_when_it_arrives() {
    let factory = Factory::start("receipts-unknown");
    set_up(&factory);
    let before = log(&factory);
    let told = refusal(look_up(&factory, ONE));
    assert_eq!(
        (told.code.as_str(), told.retry_safe),
        ("unknown-command", true)
    );
    let late = refusal(factory.send(under(ONE, filing("Add price alerts."))));
    assert_eq!(
        (late.code.as_str(), late.retry_safe),
        ("unknown-command", true)
    );
    assert_eq!(late.state, None, "it left no receipt");
    assert_eq!(log(&factory), before);
    assert_eq!(refusal(look_up(&factory, ONE)), told);

    factory.note("The client gives the command again as a new one.");
    factory.stand_in.then("Build", passed(Vec::new()));
    let filed = factory.send(under(OTHER, filing("Add price alerts.")));
    assert!(matches!(filed, Response::Ok(Reply::WorkFiled { .. })));
}

#[test]
fn each_command_that_changes_the_store_needs_an_identity_and_a_time_and_no_other_request_takes_one()
{
    const CHANGES: [&str; 32] = [
        "add-flow",
        "add-harness",
        "add-project",
        "add-skill",
        "add-standing-answer",
        "answer",
        "back",
        "backup",
        "change-flow",
        "change-harness",
        "consent",
        "end",
        "file-work",
        "give-repository",
        "pass",
        "remark",
        "remove-standing-answer",
        "resume",
        "resume-harness",
        "retry",
        "set-default-flow",
        "set-forbidden",
        "set-harness",
        "set-harness-class",
        "set-harness-limit",
        "set-host-tools",
        "set-instructions",
        "set-owner-default-flow",
        "set-repository",
        "set-repository-order",
        "set-toolchains",
        "suspend",
    ];
    let factory = Factory::start("receipts-forms");
    set_up(&factory);
    let before = log(&factory);
    let hello = CLIENT.hello("factory", env!("CARGO_PKG_VERSION"));
    let hello = serde_json::to_string(&hello).unwrap();
    let time = "2026-12-01T10:15:00Z";
    let major = CLIENT.protocol.major;
    // a minor without a new request has none of them
    let examples = (0..=CLIENT.protocol.max).filter_map(|minor| {
        let root = env!("CARGO_MANIFEST_DIR");
        let examples = "../../crates/contracts/examples/client";
        fs::read_dir(format!("{root}/{examples}/{major}.{minor}/valid")).ok()
    });
    let mut met = Vec::new();
    for file in examples.flatten() {
        let file = file.unwrap().path();
        let name = file.file_name().unwrap().to_str().unwrap();
        if !name.starts_with("Request.") {
            continue;
        }
        let mut request: Value = serde_json::from_str(&read(&file)).unwrap();
        for list in ["attachments", "files"] {
            if let Some(files) = request.get_mut(list) {
                *files = json!([]);
            }
        }
        let command = request["command"].as_str().unwrap().to_string();
        let wrong = match CHANGES.contains(&command.as_str()) {
            true => vec![
                (None, Some(time), "identity"),
                (Some(ONE), None, "sent_at"),
                (Some("w1"), Some(time), "identity"),
                (Some(ONE), Some("today"), "sent_at"),
            ],
            false => vec![(Some(ONE), None, "identity"), (None, Some(time), "sent_at")],
        };
        for (identity, sent_at, place) in wrong {
            let sent = json!({"identity": identity, "sent_at": sent_at, "request": request});
            let answers = answers(&factory, "engine", &format!("{hello}\n{sent}\n"));
            let failure = &answers[1]["refused"];
            assert_eq!(failure["code"], "invalid-request", "{sent}: {answers:?}");
            let problems = failure["problems"].as_array().unwrap();
            assert_eq!(problems.len(), 1, "{sent}: {failure}");
            assert_eq!(problems[0]["field"], place, "{sent}: {failure}");
        }
        met.push(command);
    }
    let missed: Vec<_> = CHANGES
        .iter()
        .filter(|name| !met.iter().any(|met| met == *name))
        .collect();
    assert_eq!(missed, [&""; 0]);
    assert_eq!(log(&factory), before);
}

#[test]
fn a_receipt_holds_no_text_of_the_owner_and_stays_after_a_restart_of_the_engine() {
    let Some(mut factory) = Factory::start_processes("receipts-restart") else {
        return;
    };
    set_up(&factory);
    let text = "lavender seventeen";
    let added = factory.send(under(
        ONE,
        Request::AddStandingAnswer {
            project: Some("bookshop".into()),
            text: text.into(),
        },
    ));
    assert_eq!(added, Response::Ok(Reply::StandingAnswerAdded { id: 1 }));
    let refused = factory.send(under(OTHER, answer(text)));
    assert_eq!(refusal(refused).code, "unknown-work");

    let shown = [ONE, OTHER].map(|identity| look_up(&factory, identity));
    for (shown, target, state) in [
        (&shown[0], "bookshop", "completed"),
        (&shown[1], "w1", "failed"),
    ] {
        let printed = shown.with_nulls();
        let fields: Vec<_> = printed["ok"].as_object().unwrap().keys().collect();
        assert_eq!(
            fields,
            [
                "accepted_at",
                "authority",
                "command",
                "digest",
                "failure",
                "identity",
                "precondition",
                "reply",
                "retry_safe",
                "state",
                "target"
            ]
        );
        assert_eq!(printed["ok"]["target"], target);
        assert_eq!(printed["ok"]["state"], state);
        for word in text.split(' ') {
            assert!(!printed.to_string().contains(word), "{printed}");
        }
    }
    factory.note("The engine is killed and starts again.");
    factory.kill("factory-engine");
    factory.start_again("factory-engine");
    assert_eq!(
        [ONE, OTHER].map(|identity| look_up(&factory, identity)),
        shown
    );
}

// the engine is killed at the hook of its next record, and a `pre-commit` that fails leaves no commit
const KILL: &str = "kill -KILL $engine; exit 1";

// the names of the files in which the client keeps the commands that have no reply
pub fn kept(factory: &Factory) -> Vec<String> {
    let Ok(files) = fs::read_dir(factory.path("state/factory/client")) else {
        return Vec::new();
    };
    let mut names: Vec<_> = files
        .map(|file| file.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn keep(factory: &Factory, name: &str, content: &str) {
    let directory = "state/factory/client";
    fs::create_dir_all(factory.path(directory)).unwrap();
    factory.write(&format!("{directory}/{name}"), content);
}

const NONE: &str = "no command waits for a reply\n";

// the end of every failure that leaves open whether its command was carried out
fn either_way(identity: &str) -> String {
    format!(
        "; the command {identity} may or may not have been applied: see factory receipt show {identity}"
    )
}

// the identity that such a failure tells on the terminal
fn in_doubt<'a>(told: &'a str, code: &str) -> &'a str {
    let identity = told.trim_end().rsplit(' ').next().unwrap();
    let told_whole = told.starts_with(&format!("factory: refused ({code}): "))
        && told.ends_with(&format!("{}\n", either_way(identity)));
    assert!(told_whole, "{told}");
    identity
}

// the one object that a command with `--json` printed
fn object(printed: &str) -> Value {
    assert_eq!(printed.lines().count(), 1, "{printed}");
    serde_json::from_str(printed).unwrap()
}

#[test]
fn a_command_that_lost_its_reply_tells_its_identity_and_a_lookup_tells_whether_it_was_accepted() {
    let Some(mut factory) = Factory::start_processes("receipts-lost") else {
        return;
    };
    set_up(&factory);
    let filing = |request| {
        let words = ["work", "file", "bookshop", "--flow", "quick", "--harness"];
        [&words[..], &["stand-in", request]].concat()
    };

    factory.note("The engine is killed right before the filing of a work is in its store.");
    let hooks = format!("{STORE}/.git/hooks");
    at_next(&factory, &hooks, "pre-commit", KILL);
    let run = factory.run(&filing("Add price alerts."));
    assert_eq!((run.status, run.stdout.as_str()), (1, ""));
    let identity = in_doubt(&run.stderr, "connection-lost");
    assert_eq!(kept(&factory), [format!("{identity}.json")]);
    factory.ended("factory-engine");
    factory.start_again("factory-engine");
    let show = ["receipt", "show", identity];
    for _ in 0..2 {
        let run = factory.run(&show);
        assert_eq!((run.status, run.stdout.as_str()), (1, ""));
        let told = "factory: refused (unknown-command): the engine has no command `";
        assert!(run.stderr.starts_with(told), "{}", run.stderr);
        assert_eq!(kept(&factory), [""; 0]);
    }
    assert_eq!(factory.ok(&["work", "list", "--all"]), "");

    factory.note("It is killed right after the filing is in its store.");
    at_next(&factory, &hooks, "post-commit", KILL);
    let command = [&["--json"], &filing("Add price alerts.")[..]].concat();
    let run = factory.run(&command);
    assert_eq!((run.status, run.stderr.as_str()), (1, ""));
    let failure = &object(&run.stdout)["refused"];
    let identity = failure["identity"].as_str().unwrap();
    assert_eq!(
        [&failure["code"], &failure["state"], &failure["retry_safe"]],
        [
            &json!("connection-lost"),
            &json!("uncertain"),
            &json!(false)
        ]
    );
    factory.ended("factory-engine");
    factory.start_again("factory-engine");
    assert_eq!(kept(&factory), [format!("{identity}.json")]);
    let show = ["receipt", "show", identity];
    let accepted = contracts::utc(recorded_at(&factory, identity));
    let lines = format!(
        "command {identity}: file-work w1\nstate: completed\nretry: not safe\naccepted: {accepted}\n"
    );
    assert_eq!(factory.ok(&show), lines);
    assert_eq!(kept(&factory), [""; 0]);
    // the engine still has it
    assert_eq!(factory.ok(&show), lines);
    let shown = object(&factory.ok(&[&show[..], &["--json"]].concat()));
    assert_eq!(shown["ok"]["reply"], "receipt");
    assert_eq!(shown["ok"]["target"], "w1");
    let works = factory.ok(&["work", "list", "--all"]);
    assert_eq!(works.lines().count(), 1, "{works}");
}

#[test]
fn the_client_keeps_a_command_in_a_file_of_its_own_until_the_reply_arrives() {
    let factory = Factory::without_programs("receipts-kept");
    let remark = ["work", "remark", "w1", "A lavender price.", "--json"];
    factory.note("No engine runs, so the command never leaves its client.");
    let failure = object(&factory.exits(1, &remark))["refused"].take();
    assert_eq!(failure["code"], "engine-unreachable");
    assert_eq!([&failure["identity"], &failure["state"]], [&Value::Null; 2]);
    assert!(!factory.path("state/factory/client").exists());

    let channel = factory.path("run/factory/engine.sock");
    let listener = contracts::bind_private(&channel).unwrap();
    let own = CLIENT.hello("factory-engine", env!("CARGO_PKG_VERSION"));
    // an engine, played here, that has taken the command and holds its answer
    let taken = || {
        let (stream, _) = listener.accept().unwrap();
        let opened = contracts::greet(stream, "factory", &CLIENT, &own);
        let (mut reader, writer) = opened.unwrap().unwrap();
        (contracts::receive_request(&mut reader), writer)
    };
    let failure = |code: &str| json!({"code": code, "description": "no", "retry_safe": false, "problems": []});
    let mut uncertain = failure("store-failed");
    uncertain["state"] = json!("uncertain");
    let mut refused = failure("no-question");
    refused["state"] = json!("failed");
    let unread = failure("invalid-request");
    for (answer, state, stays) in [
        (json!({"ok": {"reply": "done"}}), None, false),
        (json!({"refused": refused}), Some(json!("failed")), false),
        (json!({"refused": unread}), Some(Value::Null), false),
        (
            json!({"refused": uncertain}),
            Some(json!("uncertain")),
            true,
        ),
    ] {
        let waiting = factory.begin(&remark);
        let (sent, mut writer) = taken();
        let sent = sent.unwrap();
        let identity = sent.identity.unwrap();
        assert_eq!(kept(&factory), [format!("{identity}.json")]);
        let file = factory.path(&format!("state/factory/client/{identity}.json"));
        let mode = |path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let modes = [mode(file.parent().unwrap()), mode(&file)];
        assert_eq!(modes, [0o700, 0o600]);
        assert_eq!(
            object(&read(&file)),
            json!({"identity": identity, "command": "remark", "target": "w1", "sent_at": sent.sent_at})
        );
        // its client still waits for the reply, and a lookup now could have the engine refuse the command
        assert_eq!(factory.ok(&["receipt", "list"]), NONE);
        contracts::write_message(&mut writer, &answer).unwrap();
        let run = waiting.finish(&factory);
        let mut told = object(&run.stdout);
        match state {
            None => assert_eq!(told, json!({"ok": {"reply": "done", "identity": identity}})),
            Some(state) => {
                let told = told["refused"].take();
                assert_eq!(
                    [&told["identity"], &told["state"]],
                    [&json!(identity), &state]
                );
                let in_doubt = format!("no{}", either_way(&identity));
                let words = if stays { &*in_doubt } else { "no" };
                assert_eq!(told["description"], words);
            }
        }
        assert_eq!(kept(&factory).len(), usize::from(stays), "{answer}");
    }

    factory.note("The engine goes with no answer, and the command is not sent again.");
    let waiting = factory.begin(&remark);
    let (sent, writer) = taken();
    drop(writer);
    let failure = object(&waiting.finish(&factory).stdout)["refused"].take();
    assert_eq!(failure["code"], "connection-lost");
    assert_eq!(failure["identity"], json!(sent.unwrap().identity));
    listener.set_nonblocking(true).unwrap();
    let again = listener.accept().unwrap_err();
    assert_eq!(again.kind(), ErrorKind::WouldBlock);
    listener.set_nonblocking(false).unwrap();

    factory.note("The state directory takes no file, and the command is not sent.");
    fs::remove_dir_all(factory.path("state/factory/client")).unwrap();
    factory.write("state/factory/client", "");
    let waiting = factory.begin(&remark);
    let (sent, _) = taken();
    assert!(sent.is_err(), "{sent:?}");
    let run = waiting.finish(&factory);
    assert_eq!(run.status, 1);
    let failure = object(&run.stdout)["refused"].take();
    assert_eq!(failure["code"], "client-failed");
    assert_eq!([&failure["identity"], &failure["state"]], [&Value::Null; 2]);
    let told = failure["description"].as_str().unwrap();
    let place = factory.path("state/factory/client");
    assert!(told.contains(place.to_str().unwrap()), "{told}");
}

#[test]
fn the_commands_with_no_reply_are_listed_with_their_outcomes_until_these_are_known() {
    let nobody = Factory::without_programs("receipts-none");
    nobody.note("No engine runs, and none is asked where no command waits.");
    assert_eq!(nobody.ok(&["receipt", "list"]), NONE);
    let empty = json!({"ok": {"reply": "receipts", "receipts": []}});
    assert_eq!(object(&nobody.ok(&["receipt", "list", "--json"])), empty);
    for (words, told) in [
        (
            &["receipt", "show", "w1"][..],
            "`w1` is no command identity",
        ),
        (
            &["receipt", "show", &ONE.to_uppercase()],
            "is no command identity",
        ),
        (&["receipt", "show"], "expected a command identity"),
        (&["receipt", "list", ONE], "unexpected `9f2c"),
    ] {
        let run = nobody.run(words);
        assert_eq!(run.status, 2, "{words:?}");
        let line = run.stderr.lines().next().unwrap();
        assert!(line.contains(told), "{words:?}: {line}");
    }

    let factory = Factory::start("receipts-list");
    let third = ONE.replace('9', "8");
    let add = Request::AddStandingAnswer {
        project: None,
        text: "The lowest.".into(),
    };
    factory.send(under(ONE, add));
    factory.send(under(OTHER, answer("The highest.")));
    let [one, other] = [ONE, OTHER].map(|id| contracts::utc(recorded_at(&factory, id)));
    let file = |identity: &str, command: &str, target: Option<&str>, second: u32| {
        let sent_at = format!("2026-12-01T10:15:{second:02}Z");
        let content =
            json!({"identity": identity, "command": command, "target": target, "sent_at": sent_at});
        keep(
            &factory,
            &format!("{identity}.json"),
            &format!("{content}\n"),
        );
        sent_at
    };
    let lose = || {
        let last = file(OTHER, "answer", Some("w1"), 3);
        let first = file(ONE, "add-standing-answer", None, 1);
        [first, file(&third, "consent", Some("w7"), 2), last]
    };
    factory.note("Three commands lost their replies, and the engine has no receipt of one.");
    let sent = lose();
    // what is no file of a command is none of the client
    keep(&factory, "notes.json", "mine");
    // nobody reads a list that a full disk or a reader that is gone does not take
    let full = OpenOptions::new().write(true).open("/dev/full").unwrap();
    let (_, gone) = std::io::pipe().unwrap();
    for (stdout, status) in [(Stdio::from(full), 1), (Stdio::from(gone), 0)] {
        let mut list = factory.command(&["receipt", "list"]);
        let run = list.stdout(stdout).output().unwrap();
        assert_eq!(run.status.code(), Some(status));
        assert_eq!(kept(&factory).len(), 4);
    }
    assert_eq!(
        factory.ok(&["receipt", "list"]),
        format!(
            "command {ONE}: add-standing-answer
state: completed
retry: not safe
accepted: {one}

command {third}: consent w7
state: never accepted
retry: safe
sent: {}

command {OTHER}: answer w1
state: failed
retry: not safe
accepted: {other}
failure: unknown-work: no work `…`
",
            sent[1]
        )
    );
    assert_eq!(kept(&factory), ["notes.json"]);
    assert_eq!(factory.ok(&["receipt", "list"]), NONE);

    lose();
    let listed = object(&factory.ok(&["receipt", "list", "--json"]))["ok"].take();
    let listed = listed["receipts"].as_array().unwrap();
    assert_eq!(listed.len(), 3);
    for (at, identity) in [(0, ONE), (2, OTHER)] {
        let mut shown = look_up(&factory, identity).with_nulls()["ok"].take();
        shown.as_object_mut().unwrap().remove("reply");
        shown["sent_at"] = json!(sent[at]);
        assert_eq!(listed[at], shown);
    }
    assert_eq!(
        listed[1],
        json!({"identity": third, "sent_at": sent[1], "authority": null, "command": "consent",
            "target": "w7", "precondition": null, "digest": null, "state": null,
            "retry_safe": true, "accepted_at": null, "failure": null})
    );
    assert_eq!(kept(&factory), ["notes.json"]);

    factory.note("A power cut left the file of a command empty.");
    keep(&factory, &format!("{ONE}.json"), "");
    keep(&factory, &format!("{third}.json"), "");
    assert_eq!(
        factory.ok(&["receipt", "list"]),
        format!(
            "command {third}\nstate: never accepted\nretry: safe\n\ncommand {ONE}: add-standing-answer\nstate: completed\nretry: not safe\naccepted: {one}\n"
        )
    );
    assert_eq!(kept(&factory), ["notes.json"]);
}

#[test]
fn a_lookup_that_does_not_tell_the_outcome_leaves_the_command_with_its_client() {
    let factory = Factory::without_programs("receipts-not-told");
    let name = format!("{ONE}.json");
    let sent_at = "2026-12-01T10:15:00Z";
    keep(&factory, &name, &json!({"sent_at": sent_at}).to_string());
    let lookups = [&["receipt", "show", ONE][..], &["receipt", "list"]];
    factory.note("No engine answers.");
    for lookup in lookups {
        let run = factory.run(lookup);
        assert_eq!((run.status, run.stdout.as_str()), (1, ""));
        let told = "factory: refused (engine-unreachable): ";
        assert!(run.stderr.starts_with(told), "{}", run.stderr);
        assert_eq!(kept(&factory), [&*name]);
    }

    factory.note("The engine, played here, does not know the outcome either.");
    let channel = factory.path("run/factory/engine.sock");
    let listener = contracts::bind_private(&channel).unwrap();
    let own = CLIENT.hello("factory-engine", env!("CARGO_PKG_VERSION"));
    for state in ["executing", "uncertain"] {
        let receipt = json!({"ok": {"reply": "receipt", "identity": ONE, "authority": "owner",
            "command": "remark", "target": "w1", "precondition": "", "digest": "", "state": state,
            "retry_safe": false, "accepted_at": sent_at, "failure": null}});
        for lookup in lookups {
            let waiting = factory.begin(lookup);
            let (stream, _) = listener.accept().unwrap();
            let opened = contracts::greet(stream, "factory", &CLIENT, &own);
            let (mut reader, mut writer) = opened.unwrap().unwrap();
            let asked = contracts::receive_request(&mut reader).unwrap().request;
            let expected = Request::ShowReceipt {
                identity: ONE.into(),
                sent_at: Some(sent_at.into()),
            };
            assert_eq!(asked, expected);
            contracts::write_message(&mut writer, &receipt).unwrap();
            let run = waiting.finish(&factory);
            assert_eq!(run.status, 0, "{}", run.stderr);
            assert!(run.stdout.contains(&format!("state: {state}\n")));
            assert_eq!(kept(&factory), [&*name]);
        }
    }
}

#[test]
fn of_two_clients_that_answer_one_consent_one_is_refused_with_the_state_the_work_has_then() {
    let factory = Factory::start("receipts-stale");
    set_up(&factory);
    factory.stand_in.then("Build", passed(Vec::new()));
    let refused = |words: &[&str], code: &str, told: &str| {
        let run = factory.run(words);
        let told = format!("factory: refused ({code}): {told}\n  work: {told} ({code})\n");
        assert_eq!((run.status, run.stderr), (1, told));
    };
    factory.exchange(filing("Add price alerts."));
    show_until(&factory, "waiting for the owner's consent at Approve");
    refused(
        &["answer", "w1", "Yes."],
        "no-question",
        "work `w1` waits for no answer; it is now waiting-consent Approve 1",
    );
    let stopped = "work `w1` is not stopped; it is now waiting-consent Approve 1";
    refused(&["work", "retry", "w1"], "no-retry", stopped);
    refused(&["work", "pass", "w1"], "no-pass", stopped);

    let pass = ["consent", "w1", "pass"];
    let mut runs = [(); 2]
        .map(|()| factory.begin(&pass))
        .map(|waiting| waiting.finish(&factory));
    runs.sort_by_key(|run| run.status);
    let [first, second] = runs;
    assert_eq!((first.status, second.status), (0, 1));
    assert_eq!(identified(&first.stdout).1, "passed the consent of w1\n");
    let told = "factory: refused (no-consent): work `w1` waits for no consent; it is now ended\n";
    assert!(second.stderr.starts_with(told), "{}", second.stderr);
    refused(
        &["work", "flow", "w1", "quick"],
        "not-waiting",
        "work `w1` does not wait for the owner; it is now ended",
    );

    factory.note("The harness of the next work is held, so that work runs nothing.");
    factory.stand_in.then_end("Build", no_login());
    factory.exchange(filing("Add stock alerts."));
    show_work_until(
        &factory,
        "w2",
        "waiting for stand-in to be resumed at Build",
    );
    refused(
        &["work", "retry", "w2"],
        "no-retry",
        "work `w2` is not stopped; it is now at Build 1",
    );
}

#[test]
fn with_json_a_change_tells_its_identity_and_a_failure_the_state_of_its_receipt_too() {
    let factory = Factory::start("receipts-json");
    let told = |status, words: &[&str]| {
        let run = factory.run(&[words, &["--json"]].concat());
        assert_eq!((run.status, run.stderr.as_str()), (status, ""));
        object(&run.stdout)
    };
    let add = ["answers", "add", "The lowest."];
    let added = told(0, &add)["ok"].take();
    let identity = added["identity"].as_str().unwrap();
    assert_eq!(
        added,
        json!({"reply": "standing-answer-added", "id": 1, "identity": identity})
    );
    let shown = told(0, &["receipt", "show", identity])["ok"].take();
    assert_eq!(shown["command"], "add-standing-answer");
    // the text alone names it for a command that moves a work
    assert_eq!(factory.ok(&add), "added standing answer 2\n");
    let view = told(0, &["answers", "list"])["ok"].take();
    let fields: Vec<_> = view.as_object().unwrap().keys().collect();
    assert_eq!(fields, ["answers", "reply"]);

    let refused = told(1, &["answers", "remove", "7"])["refused"].take();
    assert_eq!(refused["state"], "failed");
    let identity = refused["identity"].as_str().unwrap();
    let shown = told(0, &["receipt", "show", identity])["ok"].take();
    assert_eq!(shown["state"], "failed");
    assert_eq!(kept(&factory), [""; 0]);

    // the commit of the record fails, and the engine cannot say what became of it
    let hooks = format!("{STORE}/.git/hooks");
    at_next(&factory, &hooks, "pre-commit", "exit 1");
    let failed = told(1, &add)["refused"].take();
    assert_eq!(
        [&failed["code"], &failed["state"]],
        ["store-failed", "uncertain"]
    );
    let identity = failed["identity"].as_str().unwrap();
    assert_eq!(kept(&factory), [format!("{identity}.json")]);
    at_next(&factory, &hooks, "pre-commit", "exit 1");
    in_doubt(&factory.run(&add).stderr, "store-failed");

    // a view changes nothing and has no identity
    let unknown = told(1, &["work", "show", "w9"])["refused"].take();
    assert_eq!([&unknown["identity"], &unknown["state"]], [&Value::Null; 2]);
    let unknown = told(1, &["receipt", "show", identity])["refused"].take();
    assert_eq!(unknown["code"], "unknown-command");
    assert_eq!([&unknown["identity"], &unknown["state"]], [&Value::Null; 2]);
}
