use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use contracts::{Reply, Request, Response};
use serde_json::{Value, json};
use workspace::Sha256;

use crate::executor::{scene_of, show_work_until, wait_for_file};
use crate::install::{COMPONENTS, ENGINE_RUNS, EXECUTOR_RUNS, assert_refused, tree};
use crate::lifecycle::{
    AT_APPROVE, ENGINE, EXECUTOR, OWNER_STOPPED, PASSED, STOPS, assert_built_at_once, file_held,
    let_go, started,
};
use crate::receipts::{ONE, OTHER, last_events, log, look_up, receipt, refusal, under};
use crate::restored::next_second;
use crate::session_limit::{filing, set_up};
use crate::store::{ENGINE_CHANNEL, STORE, aside};
use crate::support::{Factory, identified, read};

// A bundle waits until the scenario writes `scenes/go`, and fails after half a minute: a request of the scenario that
// waits for its end would hold the run for good.
const HELD: &str = "touch scenes/bundles
for turn in $(seq 1500); do [ -e scenes/go ] && exit; sleep 0.02; done
exit 1";

// where an installation keeps the configuration
const SETTINGS: &str = "config/factory";
const MARKER: &str = "data/factory/restored";

// From now on the engine finds a `git` that runs the script in the root of the scenario as it is asked for a bundle.
fn at_bundle(factory: &Factory, script: &str) {
    at_git(factory, "bundle create", script);
}

// The same as Git is asked for these words, and then the true one runs. To the true one the directory of a backup belongs
// to another user, as on a share that shows its files so. The clone alone reads the store too, which is the engine's own.
fn at_git(factory: &Factory, words: &str, script: &str) {
    let root = factory.root.display();
    let git = format!(
        "#!/bin/sh
PATH=\"${{PATH#*:}}\"
case \"$PWD $*\" in
*.partial*' clone '*) ;;
*.partial*) export GIT_TEST_ASSUME_DIFFERENT_OWNER=1 ;;
esac
case \" $* \" in *' {words} '*)
(cd '{root}'
{script}) || exit
esac
exec git \"$@\"
"
    );
    factory.write("script", &git);
    // `install` writes the program, so no other test of this process holds it open while it is started
    let mut install = Command::new("install");
    install.args(["-m", "755", "script", "bin/git"]);
    let installed = install.current_dir(&factory.root).status();
    assert!(installed.unwrap().success());
}

fn backup(factory: &Factory, name: &str) -> Request {
    Request::Backup {
        path: factory.path(name).display().to_string(),
    }
}

fn sum(content: &[u8]) -> String {
    let mut sum = Sha256::default();
    sum.write_all(content).unwrap();
    sum.hex()
}

// the manifest of the backup and the members behind its checksum, each as the manifest lists it
fn opened(file: &Path) -> (Value, Vec<(String, Vec<u8>)>) {
    let mut members = Vec::new();
    workspace::read_backup(&mut File::open(file).unwrap(), |name, _, content| {
        let mut whole = Vec::new();
        content.read_to_end(&mut whole)?;
        members.push((name.to_string(), whole));
        Ok(())
    })
    .unwrap();
    let files = members.split_off(2);
    let [(first, manifest), (second, checksum)] = &members[..] else {
        panic!("{} members", members.len());
    };
    assert_eq!([first, second], ["manifest.json", "manifest.sha256"]);
    assert_eq!(checksum, format!("{}\n", sum(manifest)).as_bytes());
    let manifest: Value = serde_json::from_slice(manifest).unwrap();
    let listed = files.iter().map(
        |(path, content)| json!({"path": path, "bytes": content.len(), "sha256": sum(content)}),
    );
    assert_eq!(manifest["files"], Value::Array(listed.collect()));
    (manifest, files)
}

fn names(files: &[(String, Vec<u8>)]) -> Vec<&str> {
    files.iter().map(|(name, _)| name.as_str()).collect()
}

// the log of the store that the bundle rebuilds, and how many commits it has
fn rebuilt(factory: &Factory, bundle: &[u8], name: &str) -> (String, usize) {
    fs::write(factory.path("bundle"), bundle).unwrap();
    // the bundle has this branch alone
    let clone = ["clone", "--quiet", "--branch", "main", "bundle", name];
    factory.git(".", &clone);
    let branches = factory.git(
        name,
        &["for-each-ref", "--format=%(refname)", "refs/remotes"],
    );
    assert_eq!(branches, "refs/remotes/origin/main\n");
    let commits = factory.git(name, &["rev-list", "main"]).lines().count();
    (
        read(&factory.path(&format!("{name}/events.jsonl"))),
        commits,
    )
}

// every path of the scenario but those that Git makes and removes in the store
fn everything(factory: &Factory) -> BTreeSet<String> {
    let mut find = Command::new("find");
    find.args([".", "-name", ".git", "-prune", "-o", "-print"]);
    let found = find.current_dir(&factory.root).output().unwrap().stdout;
    let found = String::from_utf8(found).unwrap();
    found.lines().map(str::to_string).collect()
}

#[test]
fn a_backup_holds_the_store_up_to_one_record_and_the_configuration_while_works_walk() {
    const SECRET: &str = "hunter-of-tokens";
    let Some(factory) = started("backup") else {
        return;
    };
    let kept = "FACTORY_POLL_SECONDS=30\n";
    for (directory, file, content) in [
        ("config/factory", "engine.env", kept),
        ("data/factory/credentials", "github", SECRET),
        ("data/factory/components", "factory-engine", SECRET),
        ("state/factory", "note", SECRET),
    ] {
        fs::create_dir_all(factory.path(directory)).unwrap();
        factory.write(&format!("{directory}/{file}"), content);
    }
    fs::create_dir(factory.path("copies")).unwrap();
    at_bundle(&factory, HELD);
    file_held(&factory, "w1");

    factory.note("The owner makes a backup while the session of w1 runs, and the engine records on beside it.");
    let before = log(&factory);
    let makes = factory.begin(&["backup", "copies/first.tar"]);
    wait_for_file(&factory, "bundles");
    let received = log(&factory);
    let received = received.strip_prefix(&before).unwrap();
    let received: Value = serde_json::from_str(received).unwrap();
    let began = received["at"].as_u64().unwrap();
    let identity = received["events"][0]["identity"].as_str().unwrap();
    let (shown, ..) = receipt(look_up(&factory, identity));
    assert_eq!(
        shown,
        json!({"reply": "receipt", "identity": identity, "authority": "owner", "command": "backup",
            "target": null, "precondition": "", "state": "executing", "retry_safe": false,
            "failure": null})
    );
    // the whole store lies there open
    let partial = fs::metadata(factory.path("copies/first.tar.partial")).unwrap();
    assert_eq!(partial.permissions().mode() & 0o777, 0o700);
    // so the backup ends in another second than it began
    thread::sleep(Duration::from_secs(1));
    for text in ["Prices are in euros.", "Dates are in UTC."] {
        factory.ok(&["answers", "add", text]);
    }
    factory.write("scenes/go", "");
    let run = makes.finish(&factory);
    let file = factory.path("copies/first.tar");
    let bytes = fs::metadata(&file).unwrap().len();
    assert_eq!((run.status, run.stderr.as_str()), (0, ""));
    let told = format!("backed up to {} ({bytes} bytes)\n", file.display());
    assert_eq!(run.stdout, told);
    assert_eq!(receipt(look_up(&factory, identity)).0["state"], "completed");

    let mode = fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(fs::read_dir(factory.path("copies")).unwrap().count(), 1);
    let (manifest, files) = opened(&file);
    assert_eq!(
        names(&files),
        ["workspace.bundle", "configuration/engine.env"]
    );
    assert_eq!(files[1].1, kept.as_bytes());
    let records = before.lines().count();
    assert_eq!(
        [
            &manifest["format"],
            &manifest["instance"],
            &manifest["store_format"],
            &manifest["record"]
        ],
        [&json!(1), &json!("main"), &json!(1), &json!(records)]
    );
    // the time of the boundary, which is taken right before the record of the command
    let made = manifest["made"].as_str().unwrap();
    assert!(
        [began - 1, began]
            .map(contracts::utc)
            .contains(&made.into())
    );
    let (backed_up, commits) = rebuilt(&factory, &files[0].1, "rebuilt-first");
    assert_eq!((backed_up, commits), (before, records + 1));
    // each content that a commit of the bundle brought
    let patches = factory.git("rebuilt-first", &["log", "--patch", "main"]);
    assert!(patches.contains("flow quick") && !patches.contains(SECRET));

    factory.note("The record after it names the time that its manifest names, and the next backup holds that record.");
    assert_eq!(last_events(&factory), ["command-ended", "backup-made"]);
    let made = json!({"event": "backup-made", "at": manifest["made"]});
    assert!(factory.changes().ends_with(&format!("{made}\n")));
    let told = format!("\nlast backup: {}\n", made["at"].as_str().unwrap());
    assert!(factory.ok(&["status"]).ends_with(&told));
    fs::remove_file(factory.path("config/factory/engine.env")).unwrap();
    let before = log(&factory);
    let printed = factory.ok(&["backup", "copies/second.tar", "--json"]);
    let file = factory.path("copies/second.tar");
    let bytes = fs::metadata(&file).unwrap().len();
    let printed: Value = serde_json::from_str(&printed).unwrap();
    let after = log(&factory);
    let received = after.strip_prefix(&before).unwrap().lines().next().unwrap();
    let received: Value = serde_json::from_str(received).unwrap();
    assert_eq!(
        printed,
        json!({"ok": {"reply": "backup", "path": file, "bytes": bytes,
            "identity": received["events"][0]["identity"]}})
    );
    let (_, files) = opened(&file);
    assert_eq!(names(&files), ["workspace.bundle"]);
    assert_eq!(rebuilt(&factory, &files[0].1, "rebuilt-second").0, before);

    let_go(&factory, "w1");
    assert_built_at_once(&factory, "w1");
}

#[test]
fn a_backup_that_cannot_be_made_is_refused_and_leaves_nothing() {
    let factory = Factory::start("backup-refused");
    let store = "data/factory/workspace";
    for directory in ["copies/late.tar.partial", "config"] {
        fs::create_dir_all(factory.path(directory)).unwrap();
    }
    factory.write("copies/taken.tar", "an earlier backup");
    symlink("nowhere", factory.path("copies/link.tar")).unwrap();
    symlink(factory.path(store), factory.path("copies/linked")).unwrap();
    factory.ok(&["answers", "add", "Prices are in euros."]);
    let before = everything(&factory);
    let refused = |name: &str, code: &str, why: &str| {
        let answer = factory.send(under(&sum(name.as_bytes())[..32], backup(&factory, name)));
        let failure = refusal(answer);
        let path = factory.path(name);
        let told = why.replace("<path>", &path.display().to_string());
        assert_eq!((failure.code.as_str(), failure.description), (code, told));
        assert_eq!(failure.retry_safe, code == "backup-failed", "{name}");
        assert_eq!(failure.problems[0].field.as_deref(), Some("path"));
        assert_eq!(last_events(&factory), ["command-ended"]);
        let (shown, ..) = receipt(look_up(&factory, &sum(name.as_bytes())[..32]));
        assert_eq!(
            (&shown["state"], &shown["failure"]["code"]),
            (&json!("failed"), &json!(code))
        );
        assert!(!shown.to_string().contains(name), "{shown}");
        assert_eq!(everything(&factory), before, "{name} left something");
    };

    factory.note("Something stands at the path already.");
    let stands = "something stands at `<path>` already";
    for name in ["copies/taken.tar", "copies/link.tar", "copies"] {
        refused(name, "path-exists", stands);
    }
    let partial = "something stands at `<path>.partial` already";
    refused("copies/late.tar", "path-exists", partial);
    assert_eq!(read(&factory.path("copies/taken.tar")), "an earlier backup");

    factory.note("The path lies where the factory keeps its own files.");
    let in_store = "`<path>` lies in the store of the factory";
    for name in [
        &format!("{store}/copy.tar"),
        "copies/linked/copy.tar",
        "copies/linked/.git/copy.tar",
    ] {
        refused(name, "path-invalid", in_store);
    }
    // where it is not made yet, the file would take its place
    let in_configuration = "`<path>` lies in the configuration of the factory";
    refused("config/factory", "path-invalid", in_configuration);
    let marker = "`<path>` is the place where a restore leaves its marker";
    refused("data/factory/restored", "path-invalid", marker);
    // no file has such a name, whatever stands there
    let no_file = "`<path>` is no absolute path of a file";
    for name in ["copies/", "copies/new/", "copies/taken.tar/", "copies/."] {
        refused(name, "path-invalid", no_file);
    }
    for path in ["copy.tar", "", "/"] {
        let answer = factory.exchange(Request::Backup { path: path.into() });
        let failure = refusal(answer);
        let told = format!("`{path}` is no absolute path of a file");
        assert_eq!(
            (failure.code.as_str(), failure.description),
            ("path-invalid", told)
        );
    }

    factory.note("The system refuses it.");
    let missing = "no backup was made at `<path>`: No such file or directory (os error 2)";
    refused("missing/copy.tar", "backup-failed", missing);

    factory.note("The configuration holds a file that the form of the archive has no room for, which comes behind the store.");
    fs::create_dir(factory.path("config/factory")).unwrap();
    let long = "f".repeat(101);
    factory.write(&format!("config/factory/{long}"), "");
    let printed = factory.exits(1, &["backup", "copies/copy.tar", "--json"]);
    let mut printed: Value = serde_json::from_str(&printed).unwrap();
    assert!(printed["refused"]["identity"].take().is_string());
    let path = factory.path("copies/copy.tar").display().to_string();
    let told = format!(
        "no backup was made at `{path}`: the archive cannot hold `configuration/{long}` with 0 bytes: the name or the length is past its form"
    );
    let problem = json!({"code": "backup-failed", "field": "path", "description": told});
    let failure = json!({"code": "backup-failed", "description": told, "retry_safe": true,
        "problems": [problem], "identity": null, "state": "failed"});
    assert_eq!(printed, json!({"refused": failure}));
    assert!(!factory.path("copies/copy.tar").exists());
    assert!(!factory.path("copies/copy.tar.partial").exists());
}

#[test]
fn a_backup_that_git_cannot_write_leaves_nothing() {
    let Some(factory) = started("backup-full") else {
        return;
    };
    fs::create_dir(factory.path("copies")).unwrap();
    // Git names a file by its whole path with no link in it, here that of its own directory
    symlink("copies", factory.path("linked")).unwrap();
    let full = "fatal: Unable to create '$OLDPWD/workspace.bundle.lock': No space left on device";
    at_bundle(&factory, &format!("echo \"{full}\" >&2\nexit 128"));
    let run = factory.run(&["backup", "linked/copy.tar"]);
    let path = factory.path("linked/copy.tar");
    let full = full.replace("$OLDPWD", ".");
    let told = format!(
        "no backup was made at `{}`: git --git-dir=store.git bundle create workspace.bundle main failed: {full}",
        path.display()
    );
    let told =
        format!("factory: refused (backup-failed): {told}\n  path: {told} (backup-failed)\n");
    assert_eq!(
        (run.status, run.stdout, run.stderr),
        (1, String::new(), told)
    );
    assert_eq!(fs::read_dir(factory.path("copies")).unwrap().count(), 0);
    let log = log(&factory);
    assert!(!log.contains("backup-made"));
    // no receipt keeps the path, which the owner typed, and each says why there is no backup
    assert!(log.contains(&full) && !log.contains("copy.tar"), "{log}");

    let path = factory.path("copies/copy.tar");
    at_bundle(&factory, "");
    factory.ok(&["backup", "copies/copy.tar"]);
    opened(&path);
}

#[test]
fn a_backup_sent_twice_is_made_once_and_holds_what_the_links_of_the_configuration_lead_to() {
    let factory = Factory::start("backup-twice");
    for directory in ["config/factory", "own/more/deep"] {
        fs::create_dir_all(factory.path(directory)).unwrap();
    }
    factory.write("own/engine.env", "FACTORY_POLL_SECONDS=5\n");
    factory.write("own/more/deep/note", "deep\n");
    let configuration = factory.path("config/factory");
    for (target, name) in [
        ("../../own/engine.env", "engine.env"),
        ("../../own/more", "more"),
        // as an editor leaves one beside an open file
        ("owner@host.4711", ".#engine.env"),
    ] {
        symlink(target, configuration.join(name)).unwrap();
    }
    let command = || under(ONE, backup(&factory, "copy.tar"));
    let first = factory.send(command());
    let file = factory.path("copy.tar");
    let made = fs::read(&file).unwrap();
    let path = file.display().to_string();
    let bytes = made.len() as u64;
    assert_eq!(first, Response::Ok(Reply::Backup { path, bytes }));
    let (_, files) = opened(&file);
    assert_eq!(
        names(&files),
        [
            "workspace.bundle",
            "configuration/engine.env",
            "configuration/more/deep/note"
        ]
    );
    assert_eq!(files[1].1, b"FACTORY_POLL_SECONDS=5\n");

    // the file that stands there now is its own
    let (shown, ..) = receipt(factory.send(command()));
    assert_eq!(shown["state"], "completed");
    assert_eq!(fs::read(&file).unwrap(), made);
    let other = factory.send(under(ONE, backup(&factory, "other.tar")));
    assert_eq!(refusal(other).code, "identity-reused");
    assert!(!factory.path("other.tar").exists());

    factory.note(
        "A backup beside the files that a link of the configuration leads to would take itself in.",
    );
    let place = factory.path("own/more/copy.tar");
    let failure = refusal(factory.exchange(backup(&factory, "own/more/copy.tar")));
    let told = format!(
        "`{}` lies in the configuration of the factory, behind a link of it",
        place.display()
    );
    assert_eq!(
        (failure.code.as_str(), failure.description),
        ("path-invalid", told)
    );
    assert_eq!(fs::read_dir(factory.path("own/more")).unwrap().count(), 1);

    factory.note("A link of the configuration leads back into it.");
    symlink(".", configuration.join("around")).unwrap();
    let failure = refusal(factory.send(under(OTHER, backup(&factory, "other.tar"))));
    assert_eq!(failure.code, "backup-failed");
    let told = format!(
        "cannot read the configuration at {}: ",
        configuration.display()
    );
    assert!(failure.description.contains(&told), "{failure:?}");
    assert!(!factory.path("other.tar").exists());
}

#[test]
fn a_backup_of_a_named_instance_holds_its_configuration_and_is_restored_into_that_instance() {
    let Some(factory) = Factory::start_instance("backup-instance", Some("mobile"), &[], &[]) else {
        return;
    };
    for (directory, content) in [("factory", "of main"), ("factory-mobile", "of mobile")] {
        fs::create_dir_all(factory.path(&format!("config/{directory}"))).unwrap();
        factory.write(&format!("config/{directory}/engine.env"), content);
    }
    factory.ok(&["backup", "copy.tar"]);
    let (manifest, files) = opened(&factory.path("copy.tar"));
    assert_eq!(manifest["instance"], "mobile");
    let setting = ("configuration/engine.env".into(), b"of mobile".to_vec());
    assert_eq!(files[1..], [setting]);

    factory.write("config/factory-mobile/engine.env", "newer");
    for program in ["engine", "executor"] {
        factory.ok(&[program, "stop", "--wait"]);
    }
    let before = tree(&factory);
    let replaced = restored(&factory, "copy.tar");
    let after = tree(&factory);
    let [store, configuration] = &replaced[..] else {
        panic!("{replaced:?}");
    };
    assert!(store.starts_with("data/factory-mobile/workspace.replaced-"));
    assert!(configuration.starts_with("config/factory-mobile.replaced-"));
    for (place, setting) in [
        (&configuration[..], "newer"),
        ("config/factory-mobile", "of mobile"),
    ] {
        assert_eq!(read(&factory.path(&format!("{place}/engine.env"))), setting);
    }
    for place in [SETTINGS, "data/factory"] {
        assert_eq!(below(&after, place), below(&before, place));
    }
}

#[test]
fn a_backup_whose_places_were_taken_from_it_says_so_and_touches_nothing_that_stands_there_now() {
    let Some(factory) = started("backup-replaced") else {
        return;
    };
    at_bundle(&factory, HELD);
    let (file, partial) = (factory.path("copy.tar"), factory.path("copy.tar.partial"));
    factory.note("The owner takes a backup that is being made for one that was given up, and clears its places.");
    let makes = factory.begin(&["backup", "copy.tar"]);
    wait_for_file(&factory, "bundles");
    fs::remove_file(&file).unwrap();
    fs::remove_dir_all(&partial).unwrap();
    factory.write("copy.tar", "another backup");
    fs::create_dir(&partial).unwrap();
    factory.write("copy.tar.partial/note", "of another backup");
    factory.write("scenes/go", "");
    let run = makes.finish(&factory);
    assert_eq!((run.status, run.stdout.as_str()), (1, ""));
    assert!(run.stderr.contains("(backup-failed)"), "{}", run.stderr);
    assert_eq!(read(&file), "another backup");
    assert_eq!(read(&partial.join("note")), "of another backup");
    fs::remove_file(&file).unwrap();
    fs::remove_dir_all(&partial).unwrap();

    factory.note("He removes the file alone.");
    for scene in ["scenes/bundles", "scenes/go"] {
        fs::remove_file(factory.path(scene)).unwrap();
    }
    let makes = factory.begin(&["backup", "copy.tar", "--json"]);
    wait_for_file(&factory, "bundles");
    fs::remove_file(&file).unwrap();
    factory.write("scenes/go", "");
    let run = makes.finish(&factory);
    let refused: Value = serde_json::from_str(&run.stdout).unwrap();
    let told = format!(
        "no backup was made at `{}`: the file was removed or replaced meanwhile",
        file.display()
    );
    assert_eq!(
        (
            &refused["refused"]["code"],
            &refused["refused"]["description"]
        ),
        (&json!("backup-failed"), &json!(told))
    );
    assert!(!file.exists() && !partial.exists());
    assert!(!factory.changes().contains("backup-made"));

    factory.note("He moves the directory away, and that of another backup takes its name.");
    for scene in ["scenes/bundles", "scenes/go"] {
        fs::remove_file(factory.path(scene)).unwrap();
    }
    let before = log(&factory);
    let makes = factory.begin(&["backup", "copy.tar"]);
    wait_for_file(&factory, "bundles");
    fs::rename(&partial, factory.path("moved")).unwrap();
    fs::create_dir(&partial).unwrap();
    factory.write("copy.tar.partial/workspace.bundle", "of another backup");
    factory.write("scenes/go", "");
    let run = makes.finish(&factory);
    assert_eq!((run.status, run.stderr.as_str()), (0, ""));
    let (_, files) = opened(&file);
    assert_eq!(rebuilt(&factory, &files[0].1, "rebuilt").0, before);
    let stands = read(&partial.join("workspace.bundle"));
    assert_eq!(stands, "of another backup");
}

#[test]
fn an_engine_that_stops_finishes_the_backup_it_took_and_begins_no_other() {
    let Some(mut factory) = started("backup-stop") else {
        return;
    };
    at_bundle(&factory, HELD);
    let makes = factory.begin(&["backup", "first.tar"]);
    wait_for_file(&factory, "bundles");
    let stops = STOPS.replace("1 session has", "0 sessions have");
    assert_eq!(factory.ok(&["engine", "stop"]), stops);

    let failure = refusal(factory.send(under(ONE, backup(&factory, "second.tar"))));
    assert_eq!(
        (failure.code.as_str(), failure.retry_safe),
        ("engine-stopping", true)
    );
    assert_eq!(failure.description, "the engine stops and begins no backup");
    assert_eq!(last_events(&factory), ["command-received"]);
    let (shown, ..) = receipt(look_up(&factory, ONE));
    assert_eq!(
        (&shown["state"], &shown["retry_safe"]),
        (&json!("failed"), &json!(true))
    );
    factory.note("Any other command is taken still.");
    factory.ok(&["answers", "add", "Prices are in euros."]);

    factory.write("scenes/go", "");
    let run = makes.finish(&factory);
    assert_eq!((run.status, run.stderr.as_str()), (0, ""));
    assert_eq!(factory.ended(ENGINE), Some(0));
    opened(&factory.path("first.tar"));
    assert_eq!(last_events(&factory), ["command-ended", "backup-made"]);
    assert!(!factory.path("second.tar").exists());
}

#[test]
fn a_backup_that_a_crash_cut_short_is_uncertain_at_the_next_start_and_its_file_is_none() {
    let Some(mut factory) = started("backup-crash") else {
        return;
    };
    at_bundle(&factory, HELD);
    let makes = factory.begin(&["backup", "copy.tar"]);
    wait_for_file(&factory, "bundles");
    let record: Value = serde_json::from_str(log(&factory).lines().last().unwrap()).unwrap();
    let identity = record["events"][0]["identity"].as_str().unwrap();
    factory.kill(ENGINE);
    assert_eq!(makes.finish(&factory).status, 1);
    // the Git that it left ends too
    factory.write("scenes/go", "");
    factory.start_again(ENGINE);
    assert_eq!(last_events(&factory), ["command-ended"]);
    let (shown, ..) = receipt(look_up(&factory, identity));
    let told = "the engine did not record how the backup ended: a file that stands at its path may be complete or cut short, and a directory of the same name with the ending .partial is what the making left";
    let problem = json!({"code": "outcome-unknown", "field": null, "description": told});
    assert_eq!(
        (&shown["state"], &shown["retry_safe"]),
        (&json!("uncertain"), &json!(false))
    );
    assert_eq!(
        shown["failure"],
        json!({"code": "outcome-unknown", "description": told, "retry_safe": false, "problems": [problem]})
    );
    assert!(!factory.changes().contains("backup-made"));

    let file = factory.path("copy.tar");
    let read = workspace::read_backup(&mut File::open(&file).unwrap(), |_, _, _| Ok(()));
    assert_eq!(read.unwrap_err().to_string(), "the archive is cut short");
    let again = || factory.exchange(backup(&factory, "copy.tar"));
    assert_eq!(refusal(again()).code, "path-exists");
    fs::remove_file(&file).unwrap();
    assert_eq!(refusal(again()).code, "path-exists");
    fs::remove_dir_all(factory.path("copy.tar.partial")).unwrap();
    assert!(matches!(again(), Response::Ok(Reply::Backup { .. })));
    opened(&file);
}

// Restores the backup and gives the places of the replaced data, each by its path in the scenario.
fn restored(factory: &Factory, file: &str) -> Vec<String> {
    let told = factory.ok(&["restore", file]);
    let told = told.strip_prefix(&format!("restored {file}\n"));
    let root = format!("the replaced data is at {}/", factory.root.display());
    let places = told.unwrap().lines();
    places
        .map(|line| line.strip_prefix(&root).unwrap().to_string())
        .collect()
}

// what `tree` found at the directory and below it, each by its path from there
fn below(tree: &BTreeMap<String, String>, directory: &str) -> BTreeMap<String, String> {
    let found = tree.iter().filter_map(|(path, stands)| {
        let rest = path.strip_prefix(directory)?;
        (rest.is_empty() || rest.starts_with('/')).then(|| (rest.to_string(), stands.clone()))
    });
    found.collect()
}

// the files that a list of `tree` holds
fn found(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
    let entries = entries.iter();
    entries
        .map(|(path, stands)| (path.to_string(), stands.to_string()))
        .collect()
}

fn settings(factory: &Factory, polls: u32) {
    fs::create_dir_all(factory.path(SETTINGS)).unwrap();
    let setting = format!("FACTORY_POLL_SECONDS={polls}\n");
    factory.write(&format!("{SETTINGS}/engine.env"), &setting);
}

// A factory with one work and the backup `copy.tar`, whose engine has stopped.
fn backed_up(name: &str) -> Factory {
    let mut factory = Factory::without_programs(name);
    factory.spawn(ENGINE, &[], ENGINE_CHANNEL);
    set_up(&factory);
    factory.ok(&filing("quick", "stand-in", false));
    settings(&factory, 30);
    factory.ok(&["backup", "copy.tar"]);
    factory.ok(&["engine", "stop", "--wait"]);
    factory
}

fn listed(factory: &Factory) -> Vec<String> {
    let list = factory.ok(&["work", "list"]);
    let works = list.lines().map(|line| line.split(' ').next().unwrap());
    works.map(str::to_string).collect()
}

#[test]
fn a_restore_puts_the_backup_in_place_and_sets_what_stood_there_aside_as_it_was() {
    let mut factory = Factory::without_programs("restore");
    factory.spawn(ENGINE, &[], ENGINE_CHANNEL);
    set_up(&factory);
    let files = filing("quick", "stand-in", false);
    factory.ok(&files);
    settings(&factory, 30);
    fs::create_dir(factory.path("config/factory/more")).unwrap();
    factory.write("config/factory/more/note", "of the owner\n");
    let backed_up = log(&factory);
    factory.ok(&["backup", "copy.tar"]);

    factory.note("Two more works are filed and the settings change. Then the owner stops the engine and restores the backup.");
    factory.ok(&files);
    factory.ok(&files);
    settings(&factory, 5);
    fs::remove_dir_all(factory.path("config/factory/more")).unwrap();
    factory.write("config/factory/later", "newer than the backup\n");
    for directory in [COMPONENTS, "data/factory/credentials", "state/factory"] {
        fs::create_dir_all(factory.path(directory)).unwrap();
        factory.write(&format!("{directory}/note"), "beside the store\n");
    }
    factory.ok(&["engine", "stop", "--wait"]);
    let before = tree(&factory);
    let replaced = restored(&factory, "copy.tar");
    let after = tree(&factory);

    let [store, configuration] = &replaced[..] else {
        panic!("{replaced:?}");
    };
    let time = store.strip_prefix("data/factory/workspace.replaced-");
    let time = time.unwrap();
    assert_eq!(
        configuration.strip_prefix("config/factory.replaced-"),
        Some(time)
    );
    let form = time.replace(|digit: char| digit.is_ascii_digit(), "0");
    assert_eq!(form, "00000000T000000Z");
    assert_eq!(below(&after, store), below(&before, STORE));
    assert_eq!(below(&after, configuration), below(&before, SETTINGS));
    assert_eq!(
        below(&after, SETTINGS),
        found(&[
            ("", "700 directory"),
            ("/engine.env", "600 FACTORY_POLL_SECONDS=30\\n"),
            ("/more", "700 directory"),
            ("/more/note", "600 of the owner\\n"),
        ])
    );
    // nothing else came or went but the marker
    let rest = |tree: &BTreeMap<String, String>| {
        let mut rest = tree.clone();
        rest.retain(|path, _| {
            [STORE, SETTINGS, store, configuration]
                .iter()
                .all(|moved| below(&found(&[(path, "")]), moved).is_empty())
        });
        rest
    };
    let mut others = rest(&after);
    let marker = others.remove(MARKER).unwrap();
    assert_eq!(others, rest(&before));

    factory.note(
        "The store of the backup stands there whole, and the marker names it for the engine.",
    );
    assert_eq!(after[STORE], "700 directory");
    assert_eq!(log(&factory), backed_up);
    assert_eq!(
        factory.git(STORE, &["status", "--porcelain", "--ignored"]),
        ""
    );
    let commits = factory.git(STORE, &["rev-list", "main"]);
    assert_eq!(commits.lines().count(), backed_up.lines().count() + 1);
    assert!(marker.starts_with("600 "), "{marker}");
    let marker: Value = serde_json::from_str(&read(&factory.path(MARKER))).unwrap();
    let at = marker["at"].as_u64().unwrap();
    assert_eq!(contracts::utc(at).replace(['-', ':'], ""), time);
    let file = factory.path("copy.tar");
    assert_eq!(
        marker,
        json!({"at": at, "file": file, "commit": commits.lines().next(), "last_work": 3})
    );

    factory.note("The replaced store knew w3, so the next work is w4.");
    factory.start_again(ENGINE);
    assert!(!factory.path(MARKER).exists());
    assert_eq!(listed(&factory), ["w1"]);
    assert_eq!(identified(&factory.ok(&files)).1, "filed w4\n");

    factory.note("He restores it once more. The store he replaces was restored itself, and the backup knows less than it.");
    factory.ok(&["engine", "stop", "--wait"]);
    // the replaced data is named by the second
    next_second();
    let done = json!({"ok": {"reply": "done"}});
    let printed = factory.ok(&["restore", "copy.tar", "--json"]);
    assert_eq!(serde_json::from_str::<Value>(&printed).unwrap(), done);
    factory.note("Before an engine starts he restores it again. The count of the first marker goes on, and what that restore set aside is named too.");
    next_second();
    let replaced: BTreeSet<_> = restored(&factory, "copy.tar").into_iter().collect();
    assert_eq!(replaced.len(), 4);
    assert!(replaced.iter().all(|place| factory.path(place).is_dir()));
    let marker: Value = serde_json::from_str(&read(&factory.path(MARKER))).unwrap();
    assert_eq!(marker["last_work"], 4);
    factory.start_again(ENGINE);
    assert_eq!(identified(&factory.ok(&files)).1, "filed w5\n");
}

#[test]
fn a_restore_needs_no_data_to_replace_and_none_that_the_engine_reads() {
    let mut factory = backed_up("restore-places");
    let files = filing("quick", "stand-in", false);

    factory.note("A new machine has no directory of the factory, and one where it was just installed an empty configuration.");
    for installed in [false, true] {
        for directory in ["config", "data", "state"] {
            let _ = fs::remove_dir_all(factory.path(directory));
        }
        if installed {
            fs::create_dir_all(factory.path(SETTINGS)).unwrap();
        }
        assert_eq!(restored(&factory, "copy.tar"), [""; 0]);
        let tree = tree(&factory);
        assert_eq!(tree["data/factory"], "700 directory");
        let setting = &tree["config/factory/engine.env"];
        assert_eq!(setting, "600 FACTORY_POLL_SECONDS=30\\n");
        factory.start_again(ENGINE);
        assert_eq!(listed(&factory), ["w1"]);
        assert_eq!(identified(&factory.ok(&files)).1, "filed w2\n");
        factory.ok(&["engine", "stop", "--wait"]);
    }

    factory.note("No engine of today reads the store, which an old one left with what lies beside it. The configuration is a link of the owner.");
    fs::remove_dir_all(factory.path("data/factory")).unwrap();
    fs::create_dir_all(factory.path(STORE)).unwrap();
    factory.write(&format!("{STORE}/events.jsonl"), "{\"event\":\"old\"}\n");
    fs::create_dir_all(factory.path(&format!("{STORE}/works/w7"))).unwrap();
    factory.write(&format!("{STORE}/works/w7/brief.md"), "of the old store\n");
    factory.git(STORE, &["init", "--quiet"]);
    factory.git(STORE, &["add", "."]);
    let commit = ["commit", "--quiet", "--message", "old"];
    let owner = ["-c", "user.name=owner", "-c", "user.email=owner@localhost"];
    factory.git(STORE, &[&owner[..], &commit].concat());
    factory.write("data/factory/executions", "beside it\n");
    fs::rename(factory.path(SETTINGS), factory.path("settings")).unwrap();
    symlink("../settings", factory.path(SETTINGS)).unwrap();
    let before = tree(&factory);
    let replaced = restored(&factory, "copy.tar");
    let after = tree(&factory);
    assert_eq!(below(&after, &replaced[0]), below(&before, STORE));
    assert_eq!(after[&replaced[1]], "link to ../settings");
    assert_eq!(after["config/factory"], "700 directory");
    assert_eq!(
        after["data/factory/executions"],
        before["data/factory/executions"]
    );
    let kept = read(&factory.path("settings/engine.env"));
    assert_eq!(kept, "FACTORY_POLL_SECONDS=30\n");
    factory.start_again(ENGINE);
    assert_eq!(listed(&factory), ["w1"]);
    // its files still name its works
    assert_eq!(identified(&factory.ok(&files)).1, "filed w8\n");
}

#[test]
fn a_backup_is_restored_whatever_the_git_of_the_machine_does_by_itself_and_out_of_a_pipe() {
    let factory = backed_up("restore-git");
    factory.note("Git makes new repositories with SHA-256, as its version 3.0 is to do. The one of 2.46.0 reads a bundle only within a repository.");
    at_git(
        &factory,
        "bundle list-heads",
        "[ -d \"$OLDPWD/.git\" ] || kill -SEGV $$",
    );
    let mut restores = factory.command(&["restore", "copy.tar"]);
    let ended = restores.env("GIT_DEFAULT_HASH", "sha256").output().unwrap();
    assert_eq!(String::from_utf8(ended.stderr).unwrap(), "");

    factory.note(
        "The owner keeps his copies encrypted, and pipes one out of the program that opens it.",
    );
    next_second();
    let mut opens = Command::new("cat");
    let opens = opens.arg(factory.path("copy.tar")).stdout(Stdio::piped());
    let mut opens = opens.spawn().unwrap();
    let mut restores = factory.command(&["restore", "/dev/stdin"]);
    let ended = restores.stdin(opens.stdout.take().unwrap()).output();
    let ended = ended.unwrap();
    opens.wait().unwrap();
    assert_eq!(String::from_utf8(ended.stderr).unwrap(), "");
    let told = String::from_utf8(ended.stdout).unwrap();
    assert!(told.starts_with("restored /dev/stdin\n"), "{told}");
}

// The archive with the first or the last such bytes replaced by as many others.
fn patched(archive: &[u8], last: bool, from: &str, to: &str) -> Vec<u8> {
    assert_eq!(from.len(), to.len());
    let mut places = archive
        .windows(from.len())
        .enumerate()
        .filter(|(_, bytes)| *bytes == from.as_bytes())
        .map(|(at, _)| at);
    let at = if last {
        places.next_back()
    } else {
        places.next()
    };
    let at = at.unwrap_or_else(|| panic!("no {from} in the archive"));
    let mut patched = archive.to_vec();
    patched[at..at + to.len()].copy_from_slice(to.as_bytes());
    patched
}

#[test]
fn a_backup_that_is_not_whole_or_not_for_this_factory_is_refused_and_touches_nothing() {
    let factory = backed_up("restore-refused");
    settings(&factory, 5);
    let copy = factory.path("copy.tar");
    let whole = fs::read(&copy).unwrap();
    let (_, files) = opened(&copy);
    let mut manifest = Vec::new();
    workspace::read_backup(&mut &whole[..], |name, _, content| {
        if name == "manifest.json" {
            content.read_to_end(&mut manifest)?;
        }
        Ok(())
    })
    .unwrap();
    // the same with a change in the manifest for which its checksum holds
    let told = |archive: &[u8], from: &str, to: &str| {
        let text = String::from_utf8(manifest.clone()).unwrap();
        let changed = text.replacen(from, to, 1);
        let archive = patched(archive, false, &text, &changed);
        patched(&archive, false, &sum(&manifest), &sum(changed.as_bytes()))
    };
    let refused = |file: &str, code: &str, why: &str| {
        let mut command = factory.command(&["restore", file]);
        assert_refused(&factory, &mut command, code, why);
    };
    let invalid = |archive: &[u8], why: &str| {
        fs::write(factory.path("bad.tar"), archive).unwrap();
        let told = format!("`bad.tar` is no whole backup: {why}");
        refused("bad.tar", "backup-invalid", &told);
    };

    factory.note("One byte of each member differs, and one of a header.");
    let unlisted = "the checksum of `manifest.json` does not hold";
    invalid(&patched(&whole, false, "\"made\"", "\"mode\""), unlisted);
    let first = sum(&manifest);
    let other = if first.starts_with('0') { "1" } else { "0" };
    let other = format!("{other}{}", &first[1..]);
    invalid(&patched(&whole, false, &first, &other), unlisted);
    let differs = |member| format!("the length or the checksum of `{member}` does not hold");
    let bundle = patched(&whole, false, "git bundle", "gut bundle");
    invalid(&bundle, &differs("workspace.bundle"));
    let setting = patched(&whole, true, "SECONDS=30", "SECONDS=31");
    invalid(&setting, &differs("configuration/engine.env"));
    let header = patched(
        &whole,
        true,
        "configuration/engine.env\0",
        "configuration/engine.enw\0",
    );
    invalid(&header, "the header of member 4 is not one of a backup");

    factory.note("It is cut short, holds too much or too little, or a length differs.");
    for length in [0, 700, whole.len() / 2, whole.len() - 1] {
        invalid(&whole[..length], "the archive is cut short");
    }
    let unlisted = "the manifest lists no member `configuration/engine.env`";
    invalid(&told(&whole, "engine.env", "engine.enw"), unlisted);
    let last = whole.len() - 2 * 512;
    let less = [&whole[..last - 2 * 512], &whole[last..]].concat();
    invalid(&less, "the member `configuration/engine.env` is missing");
    let bytes = |bytes| format!("\"bytes\": {bytes},");
    let longer = told(&whole, &bytes(24), &bytes(25));
    invalid(&longer, &differs("configuration/engine.env"));

    factory.note("Every checksum holds, and Git cannot read the store.");
    let unread = [b"# v2 gut bundle", &files[0].1[15..]].concat();
    let bundle = told(&bundle, &sum(&files[0].1), &sum(&unread));
    fs::write(factory.path("bad.tar"), bundle).unwrap();
    let before = tree(&factory);
    let refusal = factory.exits(1, &["restore", "bad.tar", "--json"]);
    let mut refusal: Value = serde_json::from_str(&refusal).unwrap();
    let why = refusal["refused"]["description"].take();
    let start = "`bad.tar` is no whole backup: git bundle list-heads workspace.bundle failed: ";
    assert!(why.as_str().unwrap().starts_with(start), "{why}");
    assert_eq!(
        refusal,
        json!({"refused": {"code": "backup-invalid", "description": null, "retry_safe": false,
            "problems": [], "identity": null, "state": null}})
    );
    assert_eq!(tree(&factory), before);

    factory.note("It is one of a newer factory, or of another instance.");
    for (field, form, store) in [("format", 2, 1), ("store_format", 1, 2)] {
        let field = format!("\"{field}\": ");
        let newer = told(&whole, &format!("{field}1"), &format!("{field}2"));
        fs::write(factory.path("bad.tar"), newer).unwrap();
        let told = format!(
            "`bad.tar` is of a newer factory: its format is {form} and that of its store {store}, and this one reads 1 and 1: update the engine first"
        );
        refused("bad.tar", "backup-too-new", &told);
    }
    let of_mine = told(&whole, "\"main\"", "\"mine\"");
    fs::write(factory.path("bad.tar"), of_mine).unwrap();
    let told = "`bad.tar` is a backup of the instance `mine`, and this is the instance `main`";
    refused("bad.tar", "instance-mismatch", told);

    factory.note("There is no file.");
    let missing = "missing.tar cannot be restored: No such file or directory (os error 2)";
    refused("missing.tar", "client-failed", missing);
    refused(
        "config",
        "client-failed",
        "config cannot be restored: Is a directory (os error 21)",
    );
    assert_eq!(restored(&factory, "copy.tar").len(), 2);
}

#[test]
fn a_restore_runs_only_while_neither_program_does_and_beside_the_program_of_the_engine() {
    let mut factory = backed_up("restore-running");
    let refused = |factory: &Factory, running: &[(&str, &str)]| {
        let told: Vec<_> = running.iter().map(|(_, told)| *told).collect();
        let lines = running
            .iter()
            .map(|(code, told)| format!("\n  -: {told} ({code})"));
        let told = told.join("; ") + &lines.collect::<String>();
        let code = match running {
            [(code, _)] => code,
            _ => "refused",
        };
        let mut command = factory.command(&["restore", "copy.tar"]);
        assert_refused(factory, &mut command, code, &told);
    };
    let engine = ("engine-running", ENGINE_RUNS);
    let executor = ("executor-running", EXECUTOR_RUNS);

    factory.note("The engine runs, then it hangs. Then the executor runs too.");
    factory.start_again(ENGINE);
    // so that it records nothing by itself once an executor runs
    factory.ok(&["suspend"]);
    refused(&factory, &[engine]);
    factory.freeze(ENGINE);
    refused(&factory, &[engine]);
    factory.thaw(ENGINE);
    factory.spawn(EXECUTOR, &[], "run/factory/executor.sock");
    refused(&factory, &[engine, executor]);
    factory.ok(&["engine", "stop", "--wait"]);
    refused(&factory, &[executor]);
    factory.freeze(EXECUTOR);
    refused(&factory, &[executor]);
    factory.thaw(EXECUTOR);
    factory.ok(&["executor", "stop", "--wait"]);

    factory.note("The program of the engine is not beside the one that the owner calls.");
    let mut copy = Command::new("cp");
    let copy = copy.args([env!("CARGO_BIN_EXE_factory"), "alone"]);
    assert!(copy.current_dir(&factory.root).status().unwrap().success());
    let mut alone = Command::new(factory.path("alone"));
    factory.apart(&mut alone);
    let told = "the engine is not installed: `factory install --from <directory>` installs the factory from a local build";
    let alone = alone.args(["restore", "copy.tar"]);
    assert_refused(&factory, alone, "not-installed", told);

    factory.note("It is there, and of a version that knows no restore.");
    factory.write(
        "script",
        "#!/bin/sh\nprintf 'unexpected \\033[2J\\n' >&2\nexit 2\n",
    );
    let mut install = Command::new("install");
    install.args(["-m", "755", "script", "factory-engine"]);
    let installed = install.current_dir(&factory.root).status();
    assert!(installed.unwrap().success());
    let told = format!(
        "the restore of copy.tar did not come to its end: {} ended with exit status: 2 and said: unexpected \\u{{1b}}[2J; give the command again",
        factory.path("factory-engine").display()
    );
    assert_refused(&factory, alone, "client-failed", &told);

    factory.note("It waits for an installation, and for another restore.");
    fs::create_dir_all(factory.path(COMPONENTS)).unwrap();
    for place in [COMPONENTS, "data/factory"] {
        next_second();
        let turn = File::open(factory.path(place)).unwrap();
        turn.lock().unwrap();
        let before = tree(&factory);
        let waits = factory.begin(&["restore", "copy.tar"]);
        thread::sleep(Duration::from_millis(1500));
        assert_eq!(tree(&factory), before, "it did not wait for {place}");
        drop(turn);
        let run = waits.finish(&factory);
        assert_eq!((run.status, run.stderr.as_str()), (0, ""), "{place}");
    }

    factory.note(
        "It is about to exchange the directories, and neither program starts before it is done.",
    );
    next_second();
    fs::create_dir_all(factory.path("scenes")).unwrap();
    let held = HELD.replace("bundles", "looks");
    let held = format!("case \"$OLDPWD\" in */workspace) ;; *) exit 0 ;; esac\n{held}");
    at_git(&factory, "log -1 --format=%s", &held);
    let restores = factory.begin(&["restore", "copy.tar"]);
    wait_for_file(&factory, "looks");
    let lock = format!("{STORE}/.git/factory.lock");
    for held in ["data/factory", &lock, "state/factory/executor.lock"] {
        let lock = File::open(factory.path(held)).unwrap();
        assert!(lock.try_lock().is_err(), "{held}");
    }
    assert_no_engine_starts(&factory);
    factory.write("scenes/go", "");
    let run = restores.finish(&factory);
    assert_eq!((run.status, run.stderr.as_str()), (0, ""));
    factory.start_again(ENGINE);
    assert_eq!(listed(&factory), ["w1"]);
}

// asserts that an engine is refused while a restore runs
fn assert_no_engine_starts(factory: &Factory) {
    let ended = factory.program(ENGINE).output().unwrap();
    let told = format!(
        "factory-engine: cannot open the store at {}: a restore runs; start the engine again once it has ended\n",
        factory.path(STORE).display()
    );
    assert_eq!(String::from_utf8(ended.stderr).unwrap(), told);
    assert_eq!(ended.status.code(), Some(1));
}

#[test]
fn a_restore_that_is_killed_or_overtaken_as_it_builds_the_store_leaves_the_data_as_it_was() {
    let mut factory = backed_up("restore-killed");
    settings(&factory, 5);
    let before = tree(&factory);
    at_git(&factory, "fetch", "kill -KILL $PPID");
    let run = factory.run(&["restore", "copy.tar"]);
    let engine = crate::support::program(ENGINE);
    let told = format!(
        "factory: refused (client-failed): the restore of copy.tar did not come to its end: {} ended with signal: 9 (SIGKILL) and said: ; give the command again\n",
        engine.display()
    );
    assert_eq!(
        (run.status, run.stdout, run.stderr),
        (1, String::new(), told)
    );
    let after = tree(&factory);
    for place in [STORE, SETTINGS] {
        assert_eq!(below(&after, place), below(&before, place));
    }
    assert!(!factory.path(MARKER).exists());

    factory.note("The disk is full.");
    let full = "fatal: write error: No space left on device";
    at_git(
        &factory,
        "fetch",
        &format!("printf '{full}\\n\\033[2J' >&2\nexit 128"),
    );
    let told = format!(
        "copy.tar cannot be restored: git fetch --quiet --update-head-ok workspace.bundle main:main failed: {full}\\u{{a}}\\u{{1b}}[2J"
    );
    let run = factory.run(&["restore", "copy.tar"]);
    let told = format!("factory: refused (client-failed): {told}\n");
    assert_eq!((run.status, run.stderr), (1, told));
    assert_eq!(
        tree(&factory),
        before,
        "what the killed one left is gone too"
    );

    factory.note("On a new machine the first engine and the first executor start while the restore builds the store.");
    for directory in ["config", "data", "state"] {
        let _ = fs::remove_dir_all(factory.path(directory));
    }
    fs::create_dir_all(factory.path("scenes")).unwrap();
    at_git(&factory, "fetch", &HELD.replace("bundles", "fetches"));
    let restores = factory.begin(&["restore", "copy.tar"]);
    wait_for_file(&factory, "fetches");
    assert_no_engine_starts(&factory);
    factory.spawn(EXECUTOR, &[], "run/factory/executor.sock");
    factory.write("scenes/go", "");
    let run = restores.finish(&factory);
    let told = format!(
        "factory: refused (executor-running): {EXECUTOR_RUNS}\n  -: {EXECUTOR_RUNS} (executor-running)\n"
    );
    assert_eq!((run.status, run.stderr), (1, told));
    let after = tree(&factory);
    assert!(!after.contains_key(STORE), "{after:?}");
    let left: Vec<_> = after
        .keys()
        .filter(|path| path.contains("restor"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn a_work_goes_on_from_a_restored_backup_once_the_owner_answers_and_resumes_the_executor() {
    let Some(mut factory) = started("restore-walk") else {
        return;
    };
    file_held(&factory, "w1");
    factory.ok(&["backup", "copy.tar"]);
    let_go(&factory, "w1");
    show_work_until(&factory, "w1", AT_APPROVE);

    factory.note("The session of w1 ran at the backup. The owner stops both programs, restores it and starts them again.");
    factory.ok(&["engine", "stop", "--wait"]);
    factory.ok(&["executor", "stop", "--wait"]);
    assert_eq!(restored(&factory, "copy.tar").len(), 1);
    factory.start_again(EXECUTOR);
    factory.start_again(ENGINE);
    let shown = factory.ok(&["work", "show", "w1"]);
    let stopped = "status: stopped at Build: the step was in progress in the restored backup\ntakes: retry, end\n";
    assert!(shown.contains(stopped), "{shown}");

    factory.note("The stop of the executor is the word of the owner, and holds over the restore.");
    scene_of(&factory, "w1", 2, PASSED);
    factory.ok(&["work", "retry", "w1"]);
    show_work_until(&factory, "w1", OWNER_STOPPED);
    factory.ok(&["executor", "resume"]);
    let shown = show_work_until(&factory, "w1", AT_APPROVE);
    assert!(shown.contains("  Build visit 2: passed"), "{shown}");
    let ended = factory.exits(0, &["consent", "w1", "pass", "--wait"]);
    assert!(ended.contains("status: ended\n"), "{ended}");
}

#[test]
fn the_backup_made_before_an_update_brings_the_works_back_from_a_store_of_a_later_format() {
    let Some(mut factory) = started("restore-format") else {
        return;
    };
    scene_of(&factory, "w1", 1, PASSED);
    factory.ok(&filing("quick", "stand-in", false));
    let stood = show_work_until(&factory, "w1", AT_APPROVE);
    factory.ok(&["backup", "copy.tar"]);
    for program in ["engine", "executor"] {
        factory.ok(&[program, "stop", "--wait"]);
    }

    factory.note("The engine of the update raised the format of the store and was stopped. The one of the build before it reads the older format alone.");
    factory.write(&format!("{STORE}/format"), "2\n");
    let commit = ["commit", "--quiet", "--all", "--message", "record 5: later"];
    factory.git(STORE, &commit);
    let before = tree(&factory);
    let refused = factory.program(ENGINE).output().unwrap();
    assert_eq!(refused.status.code(), Some(1));
    let told = format!(
        "factory-engine: cannot open the store at {}: its format is 2, and this engine reads 1: update the engine, or restore a backup of format 1 with `factory restore <file>`; {}\n",
        factory.path(STORE).display(),
        aside(&factory, STORE, "old")
    );
    assert_eq!(String::from_utf8(refused.stderr).unwrap(), told);
    assert_eq!(tree(&factory), before);

    factory.note("The owner restores the backup that he made before the update, and the works stand as they stood.");
    let replaced = restored(&factory, "copy.tar");
    assert_eq!(
        read(&factory.path(&format!("{}/format", replaced[0]))),
        "2\n"
    );
    factory.start_again(EXECUTOR);
    factory.ok(&["executor", "resume"]);
    factory.start_again(ENGINE);
    let shown = factory.ok(&["work", "show", "w1"]);
    // the time of a work that waits goes on
    let [shown, stood] = [&shown, &stood].map(|told| {
        let lines = told.lines().filter(|line| !line.starts_with("work time: "));
        lines.collect::<Vec<_>>()
    });
    assert_eq!(shown, stood);
    let ended = factory.exits(0, &["consent", "w1", "pass", "--wait"]);
    assert!(ended.contains("status: ended\n"), "{ended}");
}
