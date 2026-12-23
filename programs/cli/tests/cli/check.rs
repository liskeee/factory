use std::fs;
use std::process::Command;
use std::thread;
use std::time::Duration;

use serde_json::Value;

use crate::executor::program;
use crate::support::{Factory, read};

// the executor also reads the commit identity with it
const GIT: &str = r#"[ "$*" = --version ] && echo "git version 2.47.3" && exit
exec /usr/bin/git "$@""#;

// an executor whose PATH is `bin` of the scenario alone, with a `gh` that has no login, and whose home is `home`
fn start(name: &str) -> Option<Factory> {
    let root = std::env::temp_dir().join(format!("factory-{name}-{}", std::process::id()));
    let [path, home] = ["bin", "home"].map(|directory| root.join(directory).display().to_string());
    let settings = [
        ("PATH", path),
        ("HOME", home),
        // the runner of the tests sets CI too, and the check is to set it itself
        ("CI", String::new()),
        // only a start under the launch guard takes it away
        ("GIT_DIR", "/nowhere".into()),
    ];
    let factory = Factory::start_processes_with(name, &settings, &[])?;
    fs::create_dir(factory.path("home")).unwrap();
    program(&factory, "git", GIT);
    // outside CI mise writes down the newest version it found on the network
    let mise = r#"[ "$CI" ] || echo 2026.12.15 > home/latest-version
echo "2026.11.4 linux-x64 (2026-11-12)""#;
    program(&factory, "mise", mise);
    program(&factory, "gh", "exit 1");
    Some(factory)
}

#[test]
fn the_check_tells_each_subject_of_the_machine_and_whether_it_is_ready_and_needs_no_engine() {
    let Some(mut factory) = start("check") else {
        return;
    };
    let bubblewrap = Command::new("/usr/bin/bwrap").arg("--version").output();
    let bubblewrap = String::from_utf8(bubblewrap.unwrap().stdout).unwrap();
    let bubblewrap = bubblewrap.trim().trim_start_matches("bubblewrap ");
    let shown = |[git, gh, identity, last]: [&str; 4]| {
        format!(
            "ok       user namespaces: the kernel allows them\n\
             ok       bubblewrap: {bubblewrap}\n\
             {git}\n\
             ok       mise: 2026.11.4\n\
             {gh}\n\
             {identity}\n\
             {last}\n"
        )
    };
    let owner = "ok       commit identity: owner <owner@localhost>";

    factory.note("The engine is gone; the owner checks a machine on which gh has no login.");
    factory.kill("factory-engine");
    let not_ready = shown([
        "ok       git: 2.47.3",
        "failed   gh: not logged in on this machine",
        owner,
        "not ready",
    ]);
    assert_eq!(factory.ok(&["check"]), not_ready);
    // the hosting is not asked about a login that is not there
    let ran = read(&factory.path("ran"));
    assert!(
        ran.ends_with("gh auth token --hostname github.com\n"),
        "{ran}"
    );
    let json: Value = serde_json::from_str(&factory.ok(&["check", "--json"])).unwrap();
    assert_eq!(json["ok"]["reply"], "readiness");
    assert_eq!(json["ok"]["ready"], false);
    let lines = json["ok"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|check| {
            let field = |name: &str| check[name].as_str().unwrap();
            let (outcome, subject) = (field("outcome"), field("subject"));
            format!("{outcome:<7}  {subject}: {}\n", field("description"))
        });
    assert_eq!(lines.collect::<String>() + "not ready\n", not_ready);

    factory.note("gh is not installed, Git is too old and has no identity.");
    let identity = read(&factory.path("gitconfig"));
    fs::remove_file(factory.path("bin/gh")).unwrap();
    program(&factory, "git", &GIT.replace("2.47.3", "2.30.0"));
    factory.write("gitconfig", "");
    assert_eq!(
        factory.ok(&["check"]),
        shown([
            "failed   git: 2.30.0 is older than the minimum 2.32.0",
            "failed   gh: cannot be started: No such file or directory (os error 2)",
            "failed   commit identity: none on this machine: set user.name and user.email in the global Git configuration",
            "not ready"
        ])
    );

    factory.note("Git is not found either, so nothing is told of its identity.");
    fs::remove_file(factory.path("bin/git")).unwrap();
    factory.write("gitconfig", &identity);
    let check = factory.ok(&["check"]);
    assert!(
        check.contains("failed   git: cannot be started: No such file or directory (os error 2)\n")
            && check.contains("failed   commit identity: cannot be read without git\n"),
        "{check}"
    );

    factory.note("The owner mends all but the login of gh, whose token the hosting refuses.");
    program(&factory, "git", GIT);
    let refused = r#"[ "$1" = auth ] && echo token && exit
echo "gh: Bad credentials (HTTP 401)" >&2
exit 1"#;
    program(&factory, "gh", refused);
    assert_eq!(
        factory.ok(&["check"]),
        shown([
            "ok       git: 2.47.3",
            "failed   gh: the hosting refuses the login on this machine",
            owner,
            "not ready"
        ])
    );
    let ran = read(&factory.path("ran"));
    assert!(
        ran.ends_with("none gh api --hostname github.com --silent rate_limit\n"),
        "{ran}"
    );
    let guarded = ran.lines().all(|line| line.starts_with("none "));
    assert!(guarded, "started beside a launch: {ran}");

    factory.note(
        "The owner logs in. gh takes its time, and the executor answers another command meanwhile.",
    );
    let slow = "for _ in $(/usr/bin/seq 500); do [ -e go ] && echo token && exit; /usr/bin/sleep 0.02; done
exit 1";
    program(&factory, "gh", slow);
    let check = factory.begin(&["check"]);
    let gh_runs = (0..500).any(|_| {
        thread::sleep(Duration::from_millis(10));
        read(&factory.path("ran")).ends_with("gh auth token --hostname github.com\n")
    });
    assert!(gh_runs, "{}", read(&factory.path("ran")));
    factory.exits(1, &["harness", "program", "codex", "nowhere"]);
    factory.write("go", "");
    assert_eq!(
        check.finish(&factory).stdout,
        shown([
            "ok       git: 2.47.3",
            "ok       gh: logged in on this machine",
            owner,
            "ready"
        ])
    );
    // no check started an engine
    factory.exits(1, &["pending"]);
}

#[test]
fn the_check_verifies_each_location_the_owner_named_in_a_fixed_order_and_changes_none() {
    let Some(factory) = start("check-harnesses") else {
        return;
    };
    let path = |name: &str| factory.path(name).display().to_string();
    factory.note("The owner names the programs of four harnesses, and the release of Codex goes away afterwards.");
    program(&factory, "claude", "");
    program(&factory, "opencode", "");
    fs::create_dir(factory.path("release")).unwrap();
    factory.write("release/codex", "");
    for (harness, location) in [
        ("zeta", "bin"),
        ("opencode", "bin"),
        ("codex", "release"),
        ("claude-code", "bin/claude"),
    ] {
        factory.ok(&["harness", "program", harness, location]);
    }
    fs::remove_dir_all(factory.path("release")).unwrap();
    factory.note("Files written by hand name the home directory for a fifth one and no plain path for a sixth.");
    let home = format!("{}\n", path("home"));
    factory.write("state/factory/harness-programs/kilo", &home);
    factory.write("state/factory/harness-programs/tau", "/opt/\u{1b}[2Jtau\n");

    // every file of the state and of the home, with its size and the time of its last change
    let files = || {
        let mut list = Command::new("ls");
        list.args(["-lR", "--full-time", "state", "home"]);
        let listed = list.current_dir(&factory.root).output().unwrap();
        String::from_utf8(listed.stdout).unwrap()
    };
    let before = files();
    let check = factory.ok(&["check"]);
    let expected = format!(
        "ok       claude-code: version unknown\n\
         failed   codex: no program at {}\n\
         ok       opencode: version unknown\n\
         failed   kilo: {} is the home directory or a directory above it\n\
         failed   tau: no program at /opt/\\u{{1b}}[2Jtau\n\
         ok       zeta: the directory {} exists, and its program is tested when a session starts\n\
         not ready\n",
        path("release"),
        path("home"),
        path("bin")
    );
    let (_, harnesses) = check.split_once("owner <owner@localhost>\n").unwrap();
    assert_eq!(harnesses, expected);
    assert!(before.contains(" kilo\n"), "{before}");
    assert_eq!(files(), before);
}
