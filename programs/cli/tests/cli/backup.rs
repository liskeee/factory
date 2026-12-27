use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::Duration;

use contracts::{Reply, Request, Response};
use serde_json::{Value, json};
use workspace::Sha256;

use crate::executor::wait_for_file;
use crate::lifecycle::{ENGINE, STOPS, assert_built_at_once, file_held, let_go, started};
use crate::receipts::{ONE, OTHER, last_events, log, look_up, receipt, refusal, under};
use crate::support::{Factory, read};

// A bundle waits until the scenario writes `scenes/go`, and fails after half a minute: a request of the scenario that
// waits for its end would hold the run for good.
const HELD: &str = "touch scenes/bundles
for turn in $(seq 1500); do [ -e scenes/go ] && exit; sleep 0.02; done
exit 1";

// From now on the engine finds a `git` that runs the script in the root of the scenario as it is asked for a bundle,
// and then the true one. To the true one the directory of a backup belongs to another user, as on a share that shows
// its files so. The clone alone reads the store too, which is the engine's own.
fn at_bundle(factory: &Factory, script: &str) {
    let root = factory.root.display();
    let git = format!(
        "#!/bin/sh
PATH=\"${{PATH#*:}}\"
case \"$PWD $*\" in
*.partial*' clone '*) ;;
*.partial*) export GIT_TEST_ASSUME_DIFFERENT_OWNER=1 ;;
esac
case \" $* \" in *' bundle create '*)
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
fn a_backup_of_a_named_instance_holds_the_configuration_of_that_instance() {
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
