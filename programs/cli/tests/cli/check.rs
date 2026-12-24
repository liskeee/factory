use std::fs;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::executor::{hold_execution, program};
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
    factory.note("The owner names the programs of five harnesses, and the release of Codex goes away afterwards.");
    program(&factory, "claude", "echo 9.9.9\nexit 1");
    program(&factory, "opencode", "");
    // nothing a session would record as a version
    program(&factory, "agy", "echo '1.5.23\u{202e}'");
    fs::create_dir(factory.path("release")).unwrap();
    factory.write("release/codex", "");
    for (harness, location) in [
        ("zeta", "bin"),
        ("antigravity", "bin"),
        ("opencode", "bin"),
        ("codex", "release"),
        ("claude-code", "bin/claude"),
    ] {
        factory.ok(&["harness", "program", harness, location]);
    }
    fs::remove_dir_all(factory.path("release")).unwrap();
    factory.note("Files written by hand name the home directory for a sixth one and no plain path for a seventh.");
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
         ok       antigravity: version unknown\n\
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

#[test]
fn the_check_asks_each_built_in_harness_for_its_version_and_warns_of_one_it_was_not_run_against() {
    let Some(factory) = start("check-versions") else {
        return;
    };
    let bin = factory.path("bin").display().to_string();
    program(&factory, "gh", "echo token");
    let configured = [sessions::opencode(), sessions::antigravity()];
    for login in [
        sessions::CLAUDE_CODE_LOGIN,
        sessions::CODEX_LOGIN,
        &configured[0].login[0],
        &configured[1].login[0],
    ] {
        let login = factory.path("home").join(login);
        fs::create_dir_all(login.parent().unwrap()).unwrap();
        fs::write(login, "").unwrap();
    }
    // it answers this question alone, once its input has ended, and only where it sees no login and no route, cannot
    // write to itself and has a time limit that holds without the executor
    let tells = |name: &str, answer: &str| {
        let script = r#"[ "$*" = --version ] && [ -z "$(cat)" ] || exit 1
[ -z "$(ls -A "$HOME")" ] && [ "$(ls /factory)" = harness ] || exit 1
[ "$(wc -l < /proc/net/route)" = 1 ] && [ ! -w "$0" ] || exit 1
[ "$(tr '\0' ' ' < /proc/$PPID/cmdline)" = "/usr/bin/timeout --signal=KILL 11 $0 --version " ] || exit 1"#;
        program(&factory, name, &format!("{script}\necho '{answer}'"));
    };
    let [claude_code, codex] = [sessions::CLAUDE_CODE_VERSIONS, sessions::CODEX_VERSIONS];
    let [opencode, antigravity] = configured.map(|configured| configured.versions);
    let shown = |of_claude_code: &str, of_codex: String| {
        format!(
            "ok       claude-code: {of_claude_code}\n\
             {of_codex}\n\
             warning  opencode: {}-next.1 is installed and the configuration was run against {}\n\
             ok       antigravity: {}\n\
             ok       kilo: the directory {bin} exists, and its program is tested when a session starts\n\
             ready\n",
            opencode[0],
            opencode.join(", "),
            antigravity[0]
        )
    };
    let checked = || {
        let check = factory.ok(&["check"]);
        let (_, harnesses) = check.split_once("owner <owner@localhost>\n").unwrap();
        harnesses.to_string()
    };

    factory.note("Codex and OpenCode have another version than the factory was run against, and that alone leaves the machine ready.");
    tells("claude", &format!("{} (Claude Code)", claude_code[0]));
    tells("codex", "codex-cli 0.999.0");
    tells("opencode", &format!("opencode v{}-next.1", opencode[0]));
    tells("agy", &antigravity[0]);
    factory.ok(&["harness", "program", "claude-code", "bin/claude"]);
    for harness in ["codex", "opencode", "antigravity", "kilo"] {
        factory.ok(&["harness", "program", harness, "bin"]);
    }
    let warning = format!(
        "warning  codex: 0.999.0 is installed and the adapter was run against {}",
        codex.join(", ")
    );
    assert_eq!(checked(), shown(claude_code[0], warning));

    factory.note("Codex is the version its adapter names again, and the program of Claude Code does not end.");
    tells("codex", &format!("codex-cli {}", codex[0]));
    program(&factory, "claude", "exec sleep 60");
    let started = Instant::now();
    let named = format!("ok       codex: {}", codex[0]);
    assert_eq!(checked(), shown("version unknown", named));
    let taken = started.elapsed();
    assert!(
        (Duration::from_secs(10)..Duration::from_secs(20)).contains(&taken),
        "the check took {taken:?}"
    );
    // bubblewrap names the location in its arguments for as long as a process of the execution is there
    let left = fs::read_dir("/proc").unwrap().flatten().any(|process| {
        let command = fs::read(process.path().join("cmdline")).unwrap_or_default();
        String::from_utf8_lossy(&command).contains(&bin)
    });
    assert!(!left, "a program the check asked outlived it");
}

#[test]
fn the_check_tells_that_the_end_of_a_harness_could_not_be_confirmed_and_goes_on() {
    let Some(factory) = start("check-unconfirmed") else {
        return;
    };
    program(&factory, "gh", "echo token");
    program(&factory, "codex", "exec sleep 60");
    factory.ok(&["harness", "program", "codex", "bin"]);

    factory.note("The program of Codex does not end, and a process of it cannot go away.");
    let check = factory.begin(&["check"]);
    if !hold_execution(&factory, "bin") {
        return;
    }
    let check = check.finish(&factory).stdout;
    let (_, codex) = check.split_once("owner <owner@localhost>\n").unwrap();
    assert!(
        codex.starts_with(
            "ok       codex: version unknown: unresolved execution: processes of pid namespace "
        ) && codex.ends_with(" are still alive\nready\n"),
        "{check}"
    );
    // the check has no order to refuse, so the executor stays
    factory.ok(&["harness", "program", "codex", "bin"]);
}
