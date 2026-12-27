use std::fs;
use std::thread;

use contracts::{
    CLIENT, Failure, Reply, RepositorySetting, Request, Response, SentFile, SentRequest,
};
use serde_json::{Value, json};

use crate::executor::show_until;
use crate::peers::answers;
use crate::support::{Factory, passed, question, read};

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

pub fn refusal(response: Response) -> Failure {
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
    for (identity, request, kept) in [
        (ONE, filing("Add price alarms."), "file-work w1"),
        (ONE, consent(), "file-work w1"),
        (OTHER, changed, "consent w1"),
    ] {
        let failure = refusal(factory.send(under(identity, request)));
        assert_eq!(failure.code, "identity-reused");
        assert!(!failure.retry_safe);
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
    assert_eq!(last_events(&factory), ["command-received"]);

    factory.note("The work asks its question, and the answer arrives a second time.");
    stand_in.release();
    let asks = "waiting for the owner's answer at Build";
    show_until(&factory, asks);
    let before = log(&factory);
    let (shown, ..) = receipt(factory.send(command()));
    let told = "work `…` waits for no answer";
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
    const CHANGES: [&str; 30] = [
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
        "set-toolchains",
        "suspend",
    ];
    let factory = Factory::start("receipts-forms");
    set_up(&factory);
    let before = log(&factory);
    let hello = CLIENT.hello("factory", env!("CARGO_PKG_VERSION"));
    let hello = serde_json::to_string(&hello).unwrap();
    let time = "2026-12-01T10:15:00Z";
    let examples = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../crates/contracts/examples/client/23.0/valid"
    );
    let mut met = Vec::new();
    for file in fs::read_dir(examples).unwrap() {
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
