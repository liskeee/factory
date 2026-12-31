use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, File, Permissions};
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use contracts::CLIENT;
use serde_json::{Value, json};

use crate::executor::{PASSED, origin, scene_of, show_work_until};
use crate::lifecycle::{
    AT_APPROVE, DRAINS, ENGINE, EXECUTOR, RESUMED, STOPS, file_held, intent, let_go,
};
use crate::on_demand::stop_of;
use crate::session_limit::{filing, set_up};
use crate::support::{Factory, program, read};

const PROGRAMS: [&str; 3] = ["factory", "factory-engine", "factory-executor"];
pub const COMPONENTS: &str = "data/factory/components";
const LINK: &str = "home/.local/bin/factory";
const UNITS: &str = "home/.config/systemd/user";

const RELOAD: &str = "--user daemon-reload\n";

pub const ENGINE_RUNS: &str = "the engine runs: stop it with `factory engine stop --wait`";
pub const EXECUTOR_RUNS: &str = "the executor runs: stop it with `factory executor stop --wait`";

// a directory of a build, whose programs hold their name and the word, and which nobody may run yet
fn build(factory: &Factory, directory: &str, word: &str) {
    fs::create_dir_all(factory.path(directory)).unwrap();
    for program in PROGRAMS {
        let content = format!("#!/bin/sh\n# {program}, {word}\n");
        factory.write(&format!("{directory}/{program}"), &content);
    }
}

// The version before this one, that of the factory of stage 3, with which this one does not work. It takes the place of
// this version in the file of a program, so it is as long.
pub const OTHER: &str = "0.3.0";

// a directory of a build with the real programs, without the greater part of them that only a debugger reads; with
// `other` they are of that version, and work with each other
pub fn real_build(factory: &Factory, directory: &str, other: bool) {
    fs::create_dir_all(factory.path(directory)).unwrap();
    let own = CLIENT.hello("factory", env!("CARGO_PKG_VERSION"));
    let lowest = own.requires.trim_start_matches(">=").split(' ').next();
    for name in PROGRAMS {
        let place = factory.path(&format!("{directory}/{name}"));
        let mut strip = Command::new("strip");
        let strip = strip.arg("-o").arg(&place).arg(program(name));
        assert!(strip.status().unwrap().success());
        for version in [own.version.as_str(), lowest.unwrap()] {
            if other {
                assert_eq!(version.len(), OTHER.len());
                let mut sed = Command::new("sed");
                let words = format!("s/{}/{OTHER}/g", version.replace('.', r"\."));
                let sed = sed.env("LC_ALL", "C").arg("-i").arg(words).arg(&place);
                assert!(sed.status().unwrap().success());
            }
        }
    }
}

// what stands at the place: a directory, a link with its target, or a file with its content, and the mode
fn at(path: &Path) -> String {
    let metadata = fs::symlink_metadata(path).unwrap();
    let mode = metadata.permissions().mode() & 0o7777;
    if metadata.is_dir() {
        format!("{mode:o} directory")
    } else if metadata.is_symlink() {
        format!("link to {}", fs::read_link(path).unwrap().display())
    } else {
        // one that nobody may read has its length alone
        let content = fs::read(path).map(|content| content.escape_ascii().to_string());
        let length = metadata.len();
        format!("{mode:o} {}", content.unwrap_or(format!("{length} bytes")))
    }
}

// everything in the root that an installation or a restore could change, by its path
pub fn tree(factory: &Factory) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    let mut open: Vec<String> = ["config", "data", "home", "run", "state"]
        .map(String::from)
        .into();
    while let Some(name) = open.pop() {
        let path = factory.path(&name);
        if fs::symlink_metadata(&path).is_err() {
            continue;
        }
        found.insert(name.clone(), at(&path));
        if !path.is_symlink() && path.is_dir() {
            let entries = fs::read_dir(&path).unwrap().map(|entry| entry.unwrap());
            open.extend(
                entries.map(|entry| format!("{name}/{}", entry.file_name().to_str().unwrap())),
            );
        }
    }
    found
}

// the calls of `systemctl` since the last look
pub fn calls(factory: &Factory) -> String {
    let log = factory.path("systemctl.log");
    let calls = fs::read_to_string(&log).unwrap_or_default();
    let _ = fs::remove_file(log);
    calls
}

// the status of the command and what it wrote to either stream
fn ran(command: &mut Command) -> (Option<i32>, String, String) {
    let output = command.output().unwrap();
    let [stdout, stderr] =
        [output.stdout, output.stderr].map(|text| String::from_utf8(text).unwrap());
    (output.status.code(), stdout, stderr)
}

// Asserts that the command is refused with these words, changes nothing and calls nobody.
pub fn assert_refused(factory: &Factory, command: &mut Command, code: &str, told: &str) {
    let before = tree(factory);
    let refused = format!("factory: refused ({code}): {told}\n");
    assert_eq!(ran(command), (Some(1), String::new(), refused));
    assert_eq!(tree(factory), before);
    assert_eq!(calls(factory), "");
}

fn install(factory: &Factory, directory: &str) {
    let done = format!("installed cli, engine and executor from {directory}\n");
    assert_eq!(factory.ok(&["install", "--from", directory]), done);
    assert_eq!(calls(factory), RELOAD);
}

#[test]
fn an_installation_places_three_programs_the_link_and_two_units_and_nothing_else() {
    let factory = Factory::without_programs("install");
    build(&factory, "build", "first");
    factory.note("The owner installs the factory on a machine that has none.");
    install(&factory, "build");

    let private = [
        "config",
        "config/factory",
        "data",
        "data/factory",
        COMPONENTS,
        "home",
        "home/.config",
        "home/.config/systemd",
        UNITS,
        "home/.local",
        "home/.local/bin",
        "state",
        "state/factory",
    ];
    let mut expected: BTreeMap<String, String> = private
        .map(|directory| (directory.into(), "700 directory".into()))
        .into();
    for program in PROGRAMS {
        let content = format!("755 #!/bin/sh\\n# {program}, first\\n");
        expected.insert(format!("{COMPONENTS}/{program}"), content);
    }
    let link = format!("link to {}/factory", factory.path(COMPONENTS).display());
    expected.insert(LINK.into(), link);
    let mut found = tree(&factory);
    for unit in ["factory-engine.service", "factory-executor.service"] {
        let unit = found.remove(&format!("{UNITS}/{unit}")).unwrap();
        assert!(unit.starts_with("644 [Unit]\\n"), "{unit}");
    }
    assert_eq!(found, expected);
}

// The text of part 12 for a program of the factory, with the lines `Environment` after that of the `PATH`.
fn unit(component: &str, path: &str, more: &str) -> String {
    let (file, status) = match component {
        "engine" => ("EnvironmentFile=-<config>/engine.env\n", ""),
        _ => ("", "RestartPreventExitStatus=10\n"),
    };
    format!(
        "[Unit]
Description=Software Factory {component}
StartLimitIntervalSec=600
StartLimitBurst=4

[Service]
Type=exec
ExecStart=<data>/components/factory-{component}
{file}Environment=\"PATH={path}\"
{more}Restart=on-failure
RestartSec=1
{status}KillMode=mixed
TimeoutStopSec=infinity

[Install]
WantedBy=default.target
"
    )
}

#[test]
fn a_unit_has_the_text_of_the_specification_with_the_environment_of_the_installation() {
    let factory = Factory::without_programs("install-units");
    build(&factory, "build", "first");
    fs::create_dir(factory.path("run")).unwrap();
    let root = factory.root.display().to_string();
    let bin = format!("{root}/bin:/usr/bin:/bin");
    let variables = ["XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CONFIG_HOME"];
    let odd = format!("{bin}:/a \"b\" 'c':/50%/$HOME/\\d;#é");
    let [data, state, configuration] =
        ["data", "s t%a", "config"].map(|directory| format!("{root}/{directory}"));
    let in_home = [".local/share/factory", ".config/factory"];
    for (path, name, values, data, configuration, lines) in [
        // not set, and set to nothing, which is the same
        (&bin, None, None, in_home[0], in_home[1], String::new()),
        (
            &bin,
            Some(""),
            Some(["", "", ""]),
            in_home[0],
            in_home[1],
            String::new(),
        ),
        (
            &odd,
            Some("dev"),
            Some([data.as_str(), &state, &configuration]),
            "../data/factory-dev",
            "../config/factory-dev",
            format!(
                "Environment=\"FACTORY_INSTANCE=dev\"
Environment=\"XDG_DATA_HOME={root}/data\"
Environment=\"XDG_STATE_HOME={root}/s t%%a\"
Environment=\"XDG_CONFIG_HOME={root}/config\"
"
            ),
        ),
    ] {
        let mut command = factory.command(&["install", "--from", "build"]);
        command.env("PATH", path);
        match name {
            Some(name) => command.env("FACTORY_INSTANCE", name),
            // an installation opens no channel
            None => command.env_remove("XDG_RUNTIME_DIR"),
        };
        for (at, variable) in variables.iter().enumerate() {
            match values {
                Some(values) => command.env(variable, values[at]),
                None => command.env_remove(variable),
            };
        }
        assert_eq!(ran(&mut command).0, Some(0));
        assert_eq!(calls(&factory), RELOAD);

        let place = |directory: &str| match directory.strip_prefix("../") {
            Some(directory) => format!("{root}/{directory}"),
            None => format!("{root}/home/{directory}"),
        };
        let written = path
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%");
        let stem = match name {
            Some("dev") => "factory-dev",
            _ => "factory",
        };
        for component in ["engine", "executor"] {
            let expected = unit(component, &written, &lines)
                .replace("<data>", &place(data))
                .replace("<config>", &place(configuration));
            let file = factory.path(&format!("{UNITS}/{stem}-{component}.service"));
            assert_eq!(read(&file), expected);

            // it says so where it would read a line otherwise than it is meant or pass over one
            let mut verify = Command::new("systemd-analyze");
            factory.apart(&mut verify);
            match verify.args(["--user", "verify"]).arg(&file).output() {
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    eprintln!("not verified: systemd-analyze is missing");
                }
                verified => {
                    let verified = verified.unwrap();
                    let said = String::from_utf8_lossy(&verified.stderr);
                    assert!(!said.contains("factory-"), "{said}");
                }
            }
        }
    }
}

#[test]
fn a_path_or_a_value_that_no_unit_can_carry_refuses_the_installation_by_name() {
    let factory = Factory::without_programs("install-carried");
    build(&factory, "build", "first");
    let root = factory.root.display().to_string();
    let bare = |home: &OsStr| {
        let mut command = factory.command(&["install", "--from", "build"]);
        command.env("HOME", home);
        for variable in ["XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CONFIG_HOME"] {
            command.env_remove(variable);
        }
        command
    };
    let carried = |path: &str| {
        format!(
            "the unit of a service cannot carry the path `{path}`: it is not UTF-8, goes through `..`, or holds white space, a control character, a quote, a backslash or one of `%$*?[`"
        )
    };
    for (home, shown) in [
        (&b"o w"[..], "o w"),
        (b"o'w", "o'w"),
        (b"o\"w", "o\"w"),
        (b"o$w", "o$w"),
        (b"o%w", "o%w"),
        (b"o\\w", "o\\w"),
        (b"o*w", "o*w"),
        (b"o?w", "o?w"),
        (b"o[w", "o[w"),
        (b"o/../w", "o/../w"),
        (b"o\x1bw", "o\\u{1b}w"),
        (b"o\xffw", "o\u{fffd}w"),
    ] {
        let home = [root.as_bytes(), b"/", home].concat();
        let told = carried(&format!(
            "{root}/{shown}/.local/share/factory/components/factory-engine"
        ));
        let mut command = bare(OsStr::from_bytes(&home));
        assert_refused(&factory, &mut command, "client-failed", &told);
    }
    // the file of the settings has a place of its own
    let mut command = factory.command(&["install", "--from", "build"]);
    command.env("XDG_CONFIG_HOME", format!("{root}/c d"));
    let told = carried(&format!("{root}/c d/factory/engine.env"));
    assert_refused(&factory, &mut command, "client-failed", &told);

    for (variable, value, shown) in [
        (
            "PATH",
            &b"/usr/bin:/bin\nExecStartPre=/x"[..],
            "/usr/bin:/bin\\u{a}ExecStartPre=/x",
        ),
        ("PATH", b"/usr/bin:/bin\x1b", "/usr/bin:/bin\\u{1b}"),
        ("PATH", b"/usr/bin:/bin:/\xff", "/usr/bin:/bin:/\u{fffd}"),
        ("XDG_STATE_HOME", b"/s\nt", "/s\\u{a}t"),
        ("XDG_STATE_HOME", b"/s\xff", "/s\u{fffd}"),
    ] {
        let mut command = factory.command(&["install", "--from", "build"]);
        command.env(variable, OsStr::from_bytes(value));
        let told = format!(
            "the unit of a service cannot carry {variable}, which is `{shown}`: it is not UTF-8 or holds a control character"
        );
        assert_refused(&factory, &mut command, "client-failed", &told);
    }

    // with none the services would find no program of the machine
    for path in [None, Some("")] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_factory"));
        factory.apart(&mut command);
        match path {
            Some(path) => command.env("PATH", path),
            None => command.env_remove("PATH"),
        };
        command.args(["install", "--from", "build"]);
        let told = "PATH is not set, so the services would find no program of this machine";
        assert_refused(&factory, &mut command, "client-failed", told);
    }
}

#[test]
fn a_build_that_lacks_a_program_changes_nothing() {
    let factory = Factory::without_programs("install-build");
    let from = |command: &[&str], directory: &str| {
        factory.command(&[command, &["--from", directory]].concat())
    };
    let commands = [&["install"][..], &["update", "cli"]];
    let told = |directory: &str, missing: &str| {
        format!(
            "{directory} is no finished build: it holds no {missing}, which `cargo build --release --locked` makes"
        )
    };
    build(&factory, "whole", "first");
    install(&factory, "whole");
    build(&factory, "one", "second");
    fs::remove_file(factory.path("one/factory-executor")).unwrap();
    build(&factory, "two", "second");
    fs::remove_file(factory.path("two/factory")).unwrap();
    fs::remove_file(factory.path("two/factory-engine")).unwrap();
    // a directory is no program
    fs::create_dir(factory.path("two/factory-engine")).unwrap();
    for command in commands {
        for (directory, missing) in [
            ("one", "factory-executor"),
            ("two", "factory and no factory-engine"),
            (
                "nowhere",
                "factory and no factory-engine and no factory-executor",
            ),
            (
                "whole/factory",
                "factory and no factory-engine and no factory-executor",
            ),
        ] {
            assert_refused(
                &factory,
                &mut from(command, directory),
                "build-incomplete",
                &told(directory, missing),
            );
        }
    }
    // one that the owner cannot read
    fs::set_permissions(factory.path("whole/factory"), Permissions::from_mode(0o0)).unwrap();
    for command in commands {
        let told = "whole/factory: Permission denied (os error 13)";
        assert_refused(&factory, &mut from(command, "whole"), "client-failed", told);
    }
}

#[test]
fn a_file_of_the_owner_in_the_place_of_the_link_refuses_the_installation_and_a_right_link_stays() {
    let factory = Factory::without_programs("install-link");
    build(&factory, "build", "first");
    let (link, components) = (factory.path(LINK), factory.path(COMPONENTS));
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    let mut command = factory.command(&["install", "--from", "build"]);
    let told = format!(
        "{} stands there already and is no link to {}/factory: move it away and install again",
        link.display(),
        components.display()
    );
    factory.write(LINK, "the owner's\n");
    assert_refused(&factory, &mut command, "path-exists", &told);
    fs::remove_file(&link).unwrap();
    fs::create_dir(&link).unwrap();
    assert_refused(&factory, &mut command, "path-exists", &told);
    fs::remove_dir(&link).unwrap();
    // one that leads nowhere, and one into another directory, both with and without the programs
    for installed in [false, true] {
        for target in ["nowhere", "build/factory"] {
            symlink(factory.path(target), &link).unwrap();
            assert_refused(&factory, &mut command, "path-exists", &told);
            fs::remove_file(&link).unwrap();
        }
        if !installed {
            install(&factory, "build");
            fs::remove_file(&link).unwrap();
        }
    }

    // a link that cannot be made leaves the programs and the units as they were
    build(&factory, "build", "second");
    let commands = link.parent().unwrap();
    fs::set_permissions(commands, Permissions::from_mode(0o555)).unwrap();
    let denied = format!("{}: Permission denied (os error 13)", link.display());
    assert_refused(&factory, &mut command, "client-failed", &denied);
    fs::set_permissions(commands, Permissions::from_mode(0o755)).unwrap();

    // by a path of its own, and by the usual one also while there is no program yet
    let relative = Path::new("../../../data/factory/components/factory");
    symlink(relative, &link).unwrap();
    install(&factory, "build");
    assert_eq!(fs::read_link(&link).unwrap(), relative);
    fs::remove_file(&link).unwrap();
    symlink(components.join("factory"), &link).unwrap();
    fs::remove_dir_all(&components).unwrap();
    install(&factory, "build");
    assert!(read(&link).contains("second"));

    // a directory of the owner in the place of a file
    let unit = factory.path(&format!("{UNITS}/factory-executor.service"));
    fs::remove_file(&unit).unwrap();
    fs::create_dir(&unit).unwrap();
    let told = format!(
        "{} is a directory: move it away and install again",
        unit.display()
    );
    assert_refused(&factory, &mut command, "path-exists", &told);
}

#[test]
fn no_program_is_replaced_while_it_runs_and_the_cli_at_any_time() {
    let mut factory = Factory::without_programs("install-running");
    build(&factory, "build", "first");
    install(&factory, "build");
    build(&factory, "build", "second");
    fn from<'a>(command: &[&'a str]) -> Vec<&'a str> {
        [command, &["--from", "build"]].concat()
    }
    let assert_runs = |factory: &Factory, command: &[&str], running: &[(&str, &str)]| {
        let mut command = factory.command(&from(command));
        let told: Vec<_> = running.iter().map(|(_, told)| *told).collect();
        let lines = running
            .iter()
            .map(|(code, told)| format!("\n  -: {told} ({code})"));
        let told = told.join("; ") + &lines.collect::<String>();
        let code = match running {
            [(code, _)] => code,
            _ => "refused",
        };
        assert_refused(factory, &mut command, code, &told);
    };
    let holds = |factory: &Factory, component: &str, word: &str| {
        let program = factory.path(&format!("{COMPONENTS}/{component}"));
        assert!(read(&program).contains(word), "{component}");
    };
    let engine = [("engine-running", ENGINE_RUNS)];
    let executor = [("executor-running", EXECUTOR_RUNS)];

    factory.note("The owner started an engine by hand, and later it hangs.");
    factory.spawn("factory-engine", &[], "run/factory/engine.sock");
    assert_runs(&factory, &["install"], &engine);
    assert_runs(&factory, &["update", "executor", "engine"], &engine);
    factory.freeze("factory-engine");
    assert_runs(&factory, &["install"], &engine);
    assert_runs(&factory, &["update", "engine"], &engine);
    assert_eq!(
        factory.ok(&from(&["update", "cli"])),
        "updated cli from build\n"
    );
    assert_eq!(
        factory.ok(&from(&["update", "executor"])),
        "updated executor from build\n"
    );
    holds(&factory, "factory", "second");
    holds(&factory, "factory-engine", "first");
    holds(&factory, "factory-executor", "second");
    factory.thaw("factory-engine");

    factory.note("An executor runs beside it, and both are told at once.");
    factory.spawn("factory-executor", &[], "run/factory/executor.sock");
    let both = [engine[0], executor[0]];
    assert_runs(&factory, &["install"], &both);
    assert_runs(&factory, &["update", "engine", "executor"], &both);
    let refused = factory.exits(1, &from(&["--json", "install"]));
    let problem = |(code, told)| json!({"code": code, "field": null, "description": told});
    assert_eq!(
        serde_json::from_str::<Value>(&refused).unwrap(),
        json!({"refused": {"code": "refused", "description": format!("{ENGINE_RUNS}; {EXECUTOR_RUNS}"),
            "retry_safe": false, "problems": [problem(both[0]), problem(both[1])],
            "identity": null, "state": null}})
    );

    factory.note("The owner stops the engine, as the refusal told him.");
    factory.ok(&["engine", "stop", "--wait"]);
    assert_eq!(calls(&factory), stop_of("engine"));
    assert_eq!(
        factory.ok(&from(&["update", "engine"])),
        "updated engine from build\n"
    );
    assert_runs(&factory, &["install"], &executor);
    factory.freeze("factory-executor");
    assert_runs(&factory, &["update", "engine", "executor"], &executor);
    factory.ok(&from(&["update", "cli"]));
    factory.thaw("factory-executor");
    factory.ok(&["executor", "stop", "--wait"]);
    assert_eq!(calls(&factory), stop_of("executor"));
    install(&factory, "build");
}

#[test]
fn an_update_of_a_factory_that_works_loses_no_work_and_uses_no_fresh_start() {
    let Some(mut factory) = Factory::for_sessions("install-round") else {
        return;
    };
    let installed = factory.path(LINK);
    for (directory, other) in [("old", true), ("new", false)] {
        real_build(&factory, directory, other);
    }
    factory.cli = factory.path("old/factory");
    install(&factory, "old");
    for name in [ENGINE, EXECUTOR] {
        let place = factory.path(&format!("{COMPONENTS}/{name}"));
        factory.serve_program(name, &place, &[]);
    }
    factory.cli = installed.clone();
    origin(&factory, "api", "alert.rs");
    set_up(&factory);
    factory.note("One work waits for a consent, and the session of another one runs.");
    scene_of(&factory, "w1", 1, PASSED);
    factory.exits(10, &filing("quick", "stand-in", true));
    file_held(&factory, "w2");
    let runs = |factory: &Factory, version: &str, sessions: &str| {
        let status = factory.ok(&["status"]);
        let [engine, executor] =
            ["engine", "executor"].map(|program| format!("{program}: running, version {version}"));
        let both = format!("{engine}\n{executor}{sessions}\n");
        assert!(status.starts_with(&both), "{status}");
    };
    runs(&factory, OTHER, ", 1 session");

    factory.note("The owner stops both programs for an update, and both wait for the session.");
    let mut engine = factory.begin(&["engine", "stop", "--wait"]);
    assert_eq!(engine.accepted(), STOPS);
    let mut executor = factory.begin(&["executor", "stop", "--wait"]);
    assert_eq!(executor.accepted(), DRAINS);
    let_go(&factory, "w2");
    for (waits, stopped) in [
        (engine, format!("{STOPS}stopped the engine\n")),
        (executor, format!("{DRAINS}stopped the executor\n")),
    ] {
        let run = waits.finish(&factory);
        assert_eq!((run.status, run.stdout), (0, stopped), "{}", run.stderr);
    }
    calls(&factory);
    factory.cli = factory.path("new/factory");
    install(&factory, "new");
    assert!(intent(&factory));

    factory.note("The word that stopped the executor ends with a word of the owner alone.");
    factory.cli = installed;
    assert_eq!(factory.ok(&["executor", "resume"]), RESUMED);
    assert!(!intent(&factory));
    assert_eq!(factory.ok(&["engine", "start"]), "started the engine\n");
    runs(&factory, env!("CARGO_PKG_VERSION"), "");
    for work in ["w1", "w2"] {
        let show = show_work_until(&factory, work, AT_APPROVE);
        assert!(!show.contains("did not finish"), "{show}");
        let ended = factory.ok(&["consent", work, "pass", "--wait"]);
        assert!(ended.contains("status: ended\n"), "{ended}");
        assert_eq!(
            read(&factory.path(&format!("scenes/{work}/sessions"))),
            "1\n"
        );
    }
}

#[test]
fn an_installation_waits_a_moment_for_a_program_that_just_ends() {
    let factory = Factory::without_programs("install-ending");
    build(&factory, "build", "first");
    fs::create_dir_all(factory.path("state/factory")).unwrap();
    let lock = File::create(factory.path("state/factory/executor.lock")).unwrap();
    lock.lock().unwrap();
    // one that runs on, on a machine that has no installation yet
    let mut command = factory.command(&["install", "--from", "build"]);
    let told = format!("{EXECUTOR_RUNS}\n  -: {EXECUTOR_RUNS} (executor-running)");
    assert_refused(&factory, &mut command, "executor-running", &told);
    let ends = thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        drop(lock);
    });
    install(&factory, "build");
    ends.join().unwrap();
}

#[test]
fn no_program_starts_while_a_command_puts_the_files_in_their_places() {
    let factory = Factory::without_programs("install-held");
    build(&factory, "build", "first");
    install(&factory, "build");
    factory.write("build/factory-executor", &"x".repeat(8_000_000));
    let lock = File::create(factory.path("state/factory/executor.lock")).unwrap();
    let draft = factory.path(&format!("{COMPONENTS}/factory-executor.new"));
    for command in [&["install"][..], &["update", "executor"]] {
        let command = [command, &["--from", "build"]].concat();
        // a look at the lock may miss the moment of the copy, and then the command runs again
        let held = (0..100).any(|_| {
            let mut command = factory.command(&command);
            let mut writes = command.stdout(Stdio::null()).spawn().unwrap();
            let mut held = false;
            while writes.try_wait().unwrap().is_none() {
                if draft.exists() {
                    let free = lock.try_lock().is_ok();
                    assert!(!(free && draft.exists()), "an executor could start");
                    held |= !free;
                    lock.unlock().unwrap();
                }
            }
            held
        });
        assert!(held, "no look fell into a copy of {command:?}");
    }
    calls(&factory);
}

#[test]
fn a_program_that_started_from_a_file_replaced_meanwhile_ends_behind_its_lock() {
    let mut factory = Factory::without_programs("install-replaced");
    build(&factory, "build", "first");
    install(&factory, "build");
    for (component, lock) in [
        ("engine", "data/factory/workspace/.git/factory.lock"),
        ("executor", "state/factory/executor.lock"),
    ] {
        let name = format!("factory-{component}");
        // the real program, without the greater part of it that only a debugger reads
        let place = factory.path(&format!("{COMPONENTS}/{name}"));
        let mut strip = Command::new("strip");
        let strip = strip.arg("-o").arg(&place).arg(program(&name));
        assert!(strip.status().unwrap().success());
        let path = factory.path(lock);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let lock = File::create(&path).unwrap();
        lock.lock().unwrap();

        factory.note("A program starts and waits for its lock, which an update takes first.");
        let files = format!("/proc/{}/fd", factory.spawn_installed(&name));
        let waits = (0..1000).any(|_| {
            thread::sleep(Duration::from_millis(1));
            let mut files = fs::read_dir(&files).unwrap();
            files.any(|file| fs::read_link(file.unwrap().path()).is_ok_and(|file| file == path))
        });
        assert!(waits, "{name} never waited for its lock");
        factory.freeze(&name);
        drop(lock);
        factory.ok(&["update", component, "--from", "build"]);
        factory.thaw(&name);
        assert_eq!(factory.ended(&name), Some(1));
        assert_eq!(
            read(&factory.path(&format!("{name}.log"))),
            format!("{name}: its file was replaced while it started: start it again\n")
        );
    }
}

#[test]
fn a_command_waits_for_the_one_before_it_and_takes_it_for_no_program_that_runs() {
    let factory = Factory::without_programs("install-turns");
    build(&factory, "build", "first");
    install(&factory, "build");
    let program = factory.path(&format!("{COMPONENTS}/factory-executor"));
    let lock = File::create(factory.path("state/factory/executor.lock")).unwrap();
    for (command, word) in [
        (&["install"][..], "second"),
        (&["update", "executor"], "third"),
    ] {
        build(&factory, "build", word);
        // the test is the command before it, which needs longer than a program that just ends
        let turn = File::open(factory.path(COMPONENTS)).unwrap();
        turn.lock().unwrap();
        lock.lock().unwrap();
        let waiting = factory.begin(&[command, &["--from", "build"]].concat());
        thread::sleep(Duration::from_millis(1500));
        lock.unlock().unwrap();
        thread::sleep(Duration::from_millis(100));
        lock.try_lock()
            .expect("it keeps an executor out while it waits");
        lock.unlock().unwrap();
        assert!(!read(&program).contains(word));
        drop(turn);
        let run = waiting.finish(&factory);
        assert_eq!((run.status, run.stderr.as_str()), (0, ""), "{command:?}");
        assert!(read(&program).contains(word));
        lock.try_lock().unwrap();
        lock.unlock().unwrap();
    }
    calls(&factory);
}

#[test]
fn two_first_installations_at_once_are_both_done() {
    let factory = Factory::without_programs("install-twice");
    build(&factory, "build", "first");
    // the first one still copies as the second one looks at the machine
    factory.write("build/factory-executor", &"x".repeat(8_000_000));
    for _ in 0..5 {
        let both = [(); 2].map(|()| factory.begin(&["install", "--from", "build"]));
        for one in both {
            let run = one.finish(&factory);
            assert_eq!((run.status, run.stderr.as_str()), (0, ""));
        }
        assert_eq!(calls(&factory), RELOAD.repeat(2));
        for directory in ["config", "data", "home", "state"] {
            fs::remove_dir_all(factory.path(directory)).unwrap();
        }
    }

    // the test is the first one here: it makes the link once the second one has looked for it and waits for a lock
    fs::create_dir_all(factory.path("state/factory")).unwrap();
    let lock = File::create(factory.path("state/factory/executor.lock")).unwrap();
    lock.lock().unwrap();
    let second = factory.begin(&["install", "--from", "build"]);
    thread::sleep(Duration::from_millis(300));
    let link = factory.path(LINK);
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink(factory.path(COMPONENTS).join("factory"), &link).unwrap();
    drop(lock);
    let run = second.finish(&factory);
    assert_eq!((run.status, run.stderr.as_str()), (0, ""));
    assert_eq!(calls(&factory), RELOAD);
}

#[test]
fn an_installation_over_another_one_replaces_the_programs_and_the_units_and_nothing_of_the_owner() {
    let factory = Factory::without_programs("install-again");
    build(&factory, "old", "first");
    build(&factory, "new", "second");
    // what the proof of an earlier factory left, open to others as it was
    for directory in [
        "data/factory/workspace/.git",
        "data/factory/credentials/hosting",
        "state/factory/works/w1",
        "config/factory",
    ] {
        fs::create_dir_all(factory.path(directory)).unwrap();
    }
    for directory in ["data/factory", "state/factory"] {
        fs::set_permissions(factory.path(directory), Permissions::from_mode(0o775)).unwrap();
    }
    for (file, content) in [
        ("data/factory/workspace/events.jsonl", "{\"record\":1}\n"),
        ("data/factory/workspace/.git/factory.lock", ""),
        ("data/factory/credentials/hosting/github.com", "token\n"),
        ("state/factory/works/w1/notes.md", "kept\n"),
        ("state/factory/stopped", ""),
        ("config/factory/engine.env", "FACTORY_POLL_SECONDS=60\n"),
    ] {
        factory.write(file, content);
    }
    let kept = tree(&factory);
    let assert_kept = |factory: &Factory| {
        let now = tree(factory);
        for (path, was) in &kept {
            assert_eq!(now.get(path), Some(was), "{path}");
        }
    };
    install(&factory, "old");
    assert_kept(&factory);

    factory.note("The owner changed a unit by a file beside it, and another one in its place.");
    let installed = tree(&factory);
    let drop_in = format!("{UNITS}/factory-engine.service.d");
    fs::create_dir(factory.path(&drop_in)).unwrap();
    factory.write(&format!("{drop_in}/owner.conf"), "[Service]\nNice=5\n");
    factory.write(&format!("{UNITS}/factory-executor.service"), "[Service]\n");
    // what a command left that was killed
    let left = format!("{COMPONENTS}/factory.new");
    factory.write(&left, "half");
    fs::set_permissions(factory.path(&left), Permissions::from_mode(0o0)).unwrap();
    let done = factory.ok(&["install", "--json", "--from", "new"]);
    assert_eq!(done, "{\"ok\":{\"reply\":\"done\"}}\n");
    assert_eq!(calls(&factory), RELOAD);
    assert_kept(&factory);
    let mut again = tree(&factory);
    let beside = again.remove(&format!("{drop_in}/owner.conf")).unwrap();
    assert!(beside.ends_with(" [Service]\\nNice=5\\n"), "{beside}");
    again.remove(&drop_in);
    let replaced = |tree: &BTreeMap<String, String>, programs: &[&str]| {
        let mut tree = tree.clone();
        for program in programs {
            let program = tree.get_mut(&format!("{COMPONENTS}/{program}")).unwrap();
            *program = program.replace("first", "second");
        }
        tree
    };
    assert_eq!(again, replaced(&installed, &PROGRAMS));

    factory.note("An update replaces the programs it names, and leaves a unit as it is.");
    install(&factory, "old");
    factory.write(&format!("{UNITS}/factory-executor.service"), "[Service]\n");
    fs::remove_file(factory.path(LINK)).unwrap();
    let before = tree(&factory);
    assert_eq!(
        factory.ok(&["update", "executor", "--from", "new", "engine"]),
        "updated executor from new\nupdated engine from new\n"
    );
    assert_eq!(calls(&factory), "");
    assert_eq!(tree(&factory), replaced(&before, &PROGRAMS[1..]));
    assert_eq!(
        factory.ok(&["--json", "update", "cli", "--from", "new"]),
        "{\"ok\":{\"reply\":\"done\"}}\n"
    );
    assert_eq!(tree(&factory), replaced(&before, &PROGRAMS));
}

#[test]
fn an_update_and_a_start_at_login_need_what_an_installation_brings() {
    let factory = Factory::without_programs("install-not-installed");
    build(&factory, "build", "first");
    let assert_missing = |command: &[&str], component: &str| {
        let told = format!(
            "the {component} is not installed: `factory install --from <directory>` installs the factory from a local build"
        );
        assert_refused(
            &factory,
            &mut factory.command(command),
            "not-installed",
            &told,
        );
    };
    for component in ["cli", "engine", "executor"] {
        assert_missing(&["update", component, "--from", "build"], component);
    }
    for component in ["engine", "executor"] {
        for turned in ["on", "off"] {
            assert_missing(&[component, "autostart", turned], component);
        }
    }
    // no named component is replaced where one of them is not there
    install(&factory, "build");
    fs::remove_file(factory.path(&format!("{COMPONENTS}/factory-executor"))).unwrap();
    build(&factory, "build", "second");
    assert_missing(
        &["update", "engine", "executor", "--from", "build"],
        "executor",
    );
    // a start at login needs the unit, whatever became of the program
    fs::remove_file(factory.path(&format!("{UNITS}/factory-engine.service"))).unwrap();
    assert_missing(&["engine", "autostart", "on"], "engine");
    factory.ok(&["executor", "autostart", "on"]);
    calls(&factory);
}

#[test]
fn a_copy_that_fails_half_way_leaves_the_old_set_whole() {
    let factory = Factory::without_programs("install-half");
    build(&factory, "build", "first");
    install(&factory, "build");
    build(&factory, "build", "second");
    factory.write("build/factory-executor", &"x".repeat(200_000));
    for command in [&["install"][..], &["update", "cli", "engine", "executor"]] {
        // the shell gives the command a limit for the length of a file, as a full disk would
        let mut shell = Command::new("sh");
        factory.apart(&mut shell);
        shell
            .args(["-c", r#"trap '' XFSZ; ulimit -f 100; exec "$@""#, "sh"])
            .arg(env!("CARGO_BIN_EXE_factory"))
            .args(command)
            .args(["--from", "build"]);
        let told = format!(
            "{}/factory-executor: File too large (os error 27)",
            factory.path(COMPONENTS).display()
        );
        assert_refused(&factory, &mut shell, "client-failed", &told);
    }
}

#[test]
fn a_named_instance_is_installed_beside_the_default_one_and_gets_no_link() {
    let mut factory = Factory::without_programs("install-instance");
    build(&factory, "build", "first");
    install(&factory, "build");
    let default = tree(&factory);
    build(&factory, "build", "second");
    factory.instance = Some("dev".into());
    install(&factory, "build");

    let mut both = tree(&factory);
    for (path, was) in &default {
        assert_eq!(both.remove(path).as_ref(), Some(was), "{path}");
    }
    let files: Vec<_> = both.keys().map(String::as_str).collect();
    let expected = [
        "config/factory-dev",
        "data/factory-dev",
        "data/factory-dev/components",
        "data/factory-dev/components/factory",
        "data/factory-dev/components/factory-engine",
        "data/factory-dev/components/factory-executor",
        "home/.config/systemd/user/factory-dev-engine.service",
        "home/.config/systemd/user/factory-dev-executor.service",
        "state/factory-dev",
    ];
    assert_eq!(files, expected);

    factory.ok(&["executor", "autostart", "on"]);
    let call = "--user enable factory-dev-executor.service\n";
    assert_eq!(calls(&factory), call);
    // the link of the default instance is no matter of another one
    fs::remove_file(factory.path(LINK)).unwrap();
    factory.write(LINK, "the owner's\n");
    install(&factory, "build");
}

#[test]
fn the_owner_turns_the_start_of_each_program_at_login_on_and_off() {
    let factory = Factory::without_programs("install-autostart");
    build(&factory, "build", "first");
    install(&factory, "build");
    // the word of the owner that stopped the executor stays
    factory.write("state/factory/stopped", "");
    let before = tree(&factory);
    for component in ["engine", "executor"] {
        for (turned, call) in [("on", "enable"), ("off", "disable")] {
            let call = format!("--user {call} factory-{component}.service\n");
            assert_eq!(
                factory.ok(&[component, "autostart", turned]),
                format!("turned the start of the {component} at login {turned}\n")
            );
            assert_eq!(calls(&factory), call);
            assert_eq!(
                factory.ok(&["--json", component, "autostart", turned]),
                "{\"ok\":{\"reply\":\"done\"}}\n"
            );
            assert_eq!(calls(&factory), call);
        }
    }
    assert_eq!(tree(&factory), before);
}

#[test]
fn a_service_manager_that_fails_gives_its_own_words_and_the_installation_stays() {
    let factory = Factory::without_programs("install-systemctl");
    build(&factory, "build", "first");
    let nowhere = factory.path("nowhere");
    let lost = |words: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_factory"));
        factory.apart(&mut command);
        command.args(words).env("PATH", &nowhere);
        command
    };
    let refused = |told: &str| {
        let told = format!("factory: refused (client-failed): {told}\n");
        (Some(1), String::new(), told)
    };
    let reload = ["install", "--from", "build"];
    let autostart = ["engine", "autostart", "on"];
    let unread = |told: &str| {
        format!(
            "the programs and the units are in their places, but the service manager has not read the units: {told}; run `factory install` again"
        )
    };

    let missing = "`systemctl` cannot be started: No such file or directory (os error 2)";
    assert_eq!(ran(&mut lost(&reload)), refused(&unread(missing)));
    let whole = tree(&factory);
    assert_eq!(whole.len(), 19, "{whole:?}");
    assert_eq!(ran(&mut lost(&autostart)), refused(missing));

    let says = factory.path("systemctl.says");
    fs::write(&says, "Failed to connect to bus: \x1b[1mno medium\n").unwrap();
    let said = |call: &str| {
        format!(
            "`systemctl --user {call}` ended with exit status: 1 and said: Failed to connect to bus: \\u{{1b}}[1mno medium"
        )
    };
    assert_eq!(
        ran(&mut factory.command(&reload)),
        refused(&unread(&said("daemon-reload")))
    );
    assert_eq!(calls(&factory), RELOAD);
    assert_eq!(
        ran(&mut factory.command(&autostart)),
        refused(&said("enable factory-engine.service"))
    );
    calls(&factory);

    // it opens a pipe that nobody writes into
    fs::remove_file(&says).unwrap();
    let made = Command::new("mkfifo").arg(&says).status().unwrap();
    assert!(made.success());
    let hangs = "`systemctl --user daemon-reload` gave no answer within 30 s";
    assert_eq!(ran(&mut factory.command(&reload)), refused(&unread(hangs)));
    calls(&factory);

    // and once it is back, the same command ends what the first one began
    fs::remove_file(&says).unwrap();
    install(&factory, "build");
    let mut again = tree(&factory);
    // the first one ran with another PATH
    let mut whole = whole;
    for tree in [&mut whole, &mut again] {
        tree.retain(|path, _| !path.ends_with(".service"));
    }
    assert_eq!(again, whole);
}

#[test]
fn a_component_is_named_once_and_a_build_always() {
    let factory = Factory::without_programs("install-usage");
    build(&factory, "build", "first");
    for (line, told) in [
        (&["install"][..], "install needs --from"),
        (&["install", "--from"], "install needs --from"),
        (&["install", "build"], "install needs --from"),
        (
            &["install", "--from", "build", "engine"],
            "unexpected `engine`",
        ),
        (
            &["install", "--from", "build", "--wait"],
            "unexpected `--wait`",
        ),
        (
            &["install", "--from", "build", "--from", "build"],
            "unexpected `--from`",
        ),
        (&["update", "engine"], "update needs --from"),
        (
            &["update", "--from", "build"],
            "expected cli, engine or executor",
        ),
        (
            &["update", "ui", "--from", "build"],
            "expected cli, engine or executor, found `ui`",
        ),
        (
            &["update", "engine", "cli", "engine", "--from", "build"],
            "update names engine twice",
        ),
        (
            &["update", "cli", "--from", "build", "--force"],
            "unexpected `--force`",
        ),
        (&["engine", "autostart"], "expected on or off"),
        (
            &["executor", "autostart", "yes"],
            "autostart takes on or off, not `yes`",
        ),
        (
            &["engine", "autostart", "on", "--now"],
            "unexpected `--now`",
        ),
        (&["executor", "autostart", "on", "off"], "unexpected `off`"),
    ] {
        let (status, stdout, stderr) = ran(&mut factory.command(line));
        assert_eq!((status, stdout.as_str()), (Some(2), ""), "{line:?}");
        let first = stderr.lines().next();
        assert_eq!(first, Some(format!("factory: {told}").as_str()), "{line:?}");
    }
    assert_eq!(tree(&factory), BTreeMap::new());
}
