use std::fs::{self, File};
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use crate::install::tree;
use crate::session_limit::{filing, set_up};
use crate::support::Factory;

pub const STORE: &str = "data/factory/workspace";
pub const ENGINE_CHANNEL: &str = "run/factory/engine.sock";
// what each program owns: the directory for which it looks below a variable, its lock file and the channel at which it
// listens then
const OWNERS: [(&str, &str, &str, &str, &str); 2] = [
    (
        "factory-engine",
        "data",
        "factory/workspace",
        ".git/factory.lock",
        "engine.sock",
    ),
    (
        "factory-executor",
        "state",
        "factory",
        "executor.lock",
        "executor.sock",
    ),
];

// what the program tells as it ends because another one owns the directory
fn owned(factory: &Factory, program: &str, directory: &str) -> String {
    let place = factory.path(directory).display().to_string();
    match program {
        "factory-engine" => format!(
            "factory-engine: cannot open the store at {place}: another engine owns it, or a Git that one left still writes in it\n"
        ),
        _ => format!("{program}: another executor owns the state at {place}\n"),
    }
}

// what a program tells of a store that it refuses, behind its fault, where `kept` is the ending of the free place
pub fn aside(factory: &Factory, store: &str, kept: &str) -> String {
    let place = factory.path(store).display().to_string();
    format!(
        "nothing in it was changed, and after `mv -T '{place}' '{place}.{kept}'` the engine starts with a new store"
    )
}

pub fn signal(pid: u32, signal: &str) {
    let mut kill = Command::new("kill");
    let sent = kill.args([signal, &pid.to_string()]).status().unwrap();
    assert!(sent.success());
}

// Git runs the script at the next such hook of a record, where `$engine` is the program that started this Git. A shell
// writes it: had this process written it, a program that another scenario starts meanwhile would hold it open, and Git
// could not run it.
pub fn at_next(factory: &Factory, hooks: &str, hook: &str, script: &str) {
    let write = r#"mkdir -p "$1" && printf '%s\n' "$3" > "$1/$2" && chmod +x "$1/$2""#;
    // the hook of a reference runs once more after its change is made
    let script = format!(
        "#!/bin/sh
case \"$1\" in ''|prepared) rm .git/hooks/{hook} ;; *) exit 0 ;; esac
read -r git name state engine rest < /proc/$PPID/stat
{script}"
    );
    let mut shell = Command::new("sh");
    let hooks = factory.path(hooks);
    shell.args(["-c", write, "sh"]).arg(hooks);
    assert!(shell.args([hook, &script]).status().unwrap().success());
}

// the works the engine shows
fn works(factory: &Factory) -> Vec<String> {
    let listed = factory.ok(&["work", "list"]);
    let ids = listed.lines().map(|line| line.split(' ').next().unwrap());
    ids.map(str::to_string).collect()
}

#[test]
fn of_two_programs_started_at_once_on_one_directory_one_listens_and_the_other_ends() {
    let factory = Factory::without_programs("store-two-owners");
    for (program, base, directory, _, socket) in OWNERS {
        let variable = format!("XDG_{}_HOME", base.to_uppercase());
        let linked = format!("linked-{base}");
        fs::create_dir(factory.path(base)).unwrap();
        symlink(base, factory.path(&linked)).unwrap();
        // the first two make what they own, and the other two find it there
        for turn in 1..=2 {
            let both = [base, &linked].map(|base| {
                let runtime = factory.path(&format!("run-{base}-{turn}"));
                let mut started = factory.program(program);
                started
                    .env(&variable, factory.path(base))
                    .env("XDG_RUNTIME_DIR", &runtime)
                    .stderr(Stdio::piped());
                let channel = runtime.join("factory").join(socket);
                (base, channel, started.spawn().unwrap())
            });
            let (mut ended, mut runs) = (Vec::new(), Vec::new());
            // each ends or listens, and a program that did neither would be ended after 10 s
            for (base, channel, mut started) in both {
                let end = loop {
                    if let Some(end) = started.try_wait().unwrap() {
                        break Some(end);
                    }
                    if UnixStream::connect(&channel).is_ok() {
                        break None;
                    }
                    thread::sleep(Duration::from_millis(10));
                };
                match end {
                    Some(_) => ended.push((base, started)),
                    None => runs.push(started),
                }
            }
            for started in &runs {
                signal(started.id(), "-TERM");
            }
            assert_eq!((ended.len(), runs.len()), (1, 1), "of {program}");
            let (base, refused) = ended.remove(0);
            let refused = refused.wait_with_output().unwrap();
            assert_eq!(refused.status.code(), Some(1));
            let told = owned(&factory, program, &format!("{base}/{directory}"));
            assert_eq!(String::from_utf8(refused.stderr).unwrap(), told);
            runs.remove(0).wait().unwrap();
        }
    }
}

#[test]
fn a_program_waits_a_moment_for_the_lock_of_its_directory() {
    let mut factory = Factory::without_programs("store-waits");
    for (program, base, directory, lock, socket) in OWNERS {
        // the build that the first start of a program waits for is over as the time below begins
        drop(factory.program(program));
        // as a program on its way out holds it
        let path = factory.path(&format!("{base}/{directory}/{lock}"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let lock = File::create(path).unwrap();
        lock.lock().unwrap();
        let released = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            lock.unlock().unwrap();
        });
        // fails where the program does not listen
        factory.spawn(program, &[], &format!("run/factory/{socket}"));
        released.join().unwrap();
    }
}

#[test]
fn a_second_program_beside_a_stopped_one_ends_and_the_first_goes_on() {
    let mut factory = Factory::without_programs("store-stopped");
    for (program, base, directory, _, socket) in OWNERS {
        let pid = factory.spawn(program, &[], &format!("run/factory/{socket}"));
        signal(pid, "-STOP");
        let refused = factory.program(program).output().unwrap();
        signal(pid, "-CONT");
        assert_eq!(refused.status.code(), Some(1));
        let told = owned(&factory, program, &format!("{base}/{directory}"));
        assert_eq!(String::from_utf8(refused.stderr).unwrap(), told);
    }
    set_up(&factory);
    // the engine orders the session, and the executor answers that this machine has no login of the hosting
    factory.exits(11, &filing("quick", "stand-in", true));
}

#[test]
fn an_engine_killed_on_its_way_starts_again_with_every_work_it_answered_for() {
    let mut factory = Factory::without_programs("store-killed");
    factory.note("The first engine and its Git are killed as they make the store.");
    let (kill, reference) = ("kill -KILL $engine $PPID", "reference-transaction");
    at_next(&factory, "template/hooks", reference, kill);
    let mut first = factory.program("factory-engine");
    first.env("GIT_TEMPLATE_DIR", factory.path("template"));
    assert!(!first.output().unwrap().status.success());
    assert!(!factory.path(ENGINE_CHANNEL).exists());
    assert!(factory.path(&format!("{STORE}/.git/HEAD.lock")).exists());
    factory.spawn("factory-engine", &[], ENGINE_CHANNEL);
    set_up(&factory);
    let filing = filing("quick", "stand-in", false);
    factory.ok(&filing);

    let mut known = vec!["w1".to_string()];
    for (hook, script, made) in [
        ("pre-commit", kill, false),
        // the locks of the branch stay behind
        (reference, kill, false),
        // Git goes on without its engine, and the next one waits until the record is made
        ("pre-commit", "kill -KILL $engine; sleep 0.3", true),
    ] {
        factory.note("The engine is killed inside the record of a new work, and starts again.");
        at_next(&factory, &format!("{STORE}/.git/hooks"), hook, script);
        assert_eq!(factory.run(&filing).status, 1);
        assert_eq!(factory.kill("factory-engine"), None);
        factory.start_again("factory-engine");
        known.extend(made.then(|| format!("w{}", known.len() + 1)));
        assert_eq!(works(&factory), known, "after {hook}: {script}");
        factory.ok(&filing);
        known.push(format!("w{}", known.len() + 1));
        assert_eq!(works(&factory), known);
    }
}

#[test]
fn an_engine_starts_on_no_log_it_cannot_read_and_says_so_in_one_line() {
    let factory = Factory::without_programs("store-refused");
    let store = "later/factory/workspace";
    fs::create_dir_all(factory.path(store)).unwrap();
    // an event of a later engine
    let log = r#"{"record":1,"at":5,"events":[{"event":"work-\u001b[2Jpaused","work":"w1"}]}"#;
    factory.write(&format!("{store}/events.jsonl"), &format!("{log}\n"));
    factory.write(&format!("{store}/format"), "1\n");
    factory.git(store, &["init", "--quiet", "--initial-branch=main"]);
    factory.git(store, &["add", "--all"]);
    factory.git(
        store,
        &["commit", "--quiet", "--message", "record 1: later"],
    );
    let mut started = factory.program("factory-engine");
    let refused = started.env("XDG_DATA_HOME", factory.path("later")).output();
    let refused = refused.unwrap();
    assert_eq!(refused.status.code(), Some(1));
    let told = String::from_utf8(refused.stderr).unwrap();
    let start = format!(
        "factory-engine: cannot open the store at {}: record 1: unknown variant `work-\\u{{1b}}[2Jpaused`, expected ",
        factory.path(store).display()
    );
    assert!(told.starts_with(&start), "{told}");
    let end = format!("; {}\n", aside(&factory, store, "old"));
    assert!(told.ends_with(&end), "{told}");
    assert_eq!(factory.git(store, &["status", "--porcelain"]), "");
    assert!(!factory.path(ENGINE_CHANNEL).exists());
}

#[test]
fn a_store_without_a_format_version_is_refused_and_stays_until_the_owner_sets_it_aside() {
    let mut factory = Factory::without_programs("store-unnumbered");
    for (directory, file) in [
        ("data/factory/credentials/hosting", "github.com"),
        ("state/factory/works/w1", "notes.md"),
    ] {
        fs::create_dir_all(factory.path(directory)).unwrap();
        factory.write(&format!("{directory}/{file}"), "of the earlier build\n");
    }
    let run = |command: &str| Command::new("sh").args(["-c", command]).output().unwrap();
    let mut command = String::new();
    for (kept, build, log) in [
        (
            "old",
            "the proof of November 2026",
            r#"{"record":1,"events":[{"event":"project-added","project":"shop"}]}"#,
        ),
        (
            "old-2",
            "a build that gave its store no format, whose log reads as one of today",
            r#"{"record":1,"at":1798365300,"events":[{"event":"factory-suspended"}]}"#,
        ),
    ] {
        factory.note(&format!("The store is of {build}."));
        fs::create_dir_all(factory.path(&format!("{STORE}/works/w1"))).unwrap();
        factory.write(&format!("{STORE}/events.jsonl"), &format!("{log}\n"));
        factory.write(&format!("{STORE}/works/w1/request.md"), "Add alerts.\n");
        factory.git(STORE, &["init", "--quiet", "--initial-branch=main"]);
        factory.write(&format!("{STORE}/.git/factory.lock"), "");
        factory.git(STORE, &["add", "--all"]);
        let commit = ["commit", "--quiet", "--message", "record 1: a record"];
        factory.git(STORE, &commit);
        let before = tree(&factory);
        let refused = factory.program("factory-engine").output().unwrap();
        assert_eq!(refused.status.code(), Some(1));
        let told = format!(
            "factory-engine: cannot open the store at {}: it has no format version, so an early build or another program made it, and this engine reads format 1 alone; {}\n",
            factory.path(STORE).display(),
            aside(&factory, STORE, kept)
        );
        assert_eq!(String::from_utf8(refused.stderr).unwrap(), told);
        assert_eq!(tree(&factory), before);

        factory.note("The owner gives the command that the engine named.");
        command = told.split('`').nth(1).unwrap().to_string();
        assert!(run(&command).status.success());
        let held = tree(&factory);
        assert!(!held.contains_key(STORE));
        assert!(held.contains_key(&format!("{STORE}.{kept}/works/w1/request.md")));
        assert!(held.contains_key("data/factory/credentials/hosting/github.com"));
    }

    factory.note(
        "The engine starts with a new store, which the command given once more leaves where it is.",
    );
    factory.spawn("factory-engine", &[], ENGINE_CHANNEL);
    assert!(works(&factory).is_empty());
    let before = tree(&factory);
    assert!(before.contains_key(&format!("{STORE}.old/works/w1/request.md")));
    assert!(!run(&command).status.success());
    assert_eq!(tree(&factory), before);
}
