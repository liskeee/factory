use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, File, Permissions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::Command;

use crate::support::{Factory, read};

const PROGRAMS: [&str; 3] = ["factory-engine", "factory-executor", "factory"];

// The status of a program that is to end by itself, what it told on standard error and what stands in the root of the
// scenario beside the directory `bin` that the test itself made there.
pub fn ended(factory: &Factory, program: &mut Command) -> (Option<i32>, String, Vec<String>) {
    let output = program.output().unwrap();
    let entries = fs::read_dir(&factory.root).unwrap();
    let made = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    (
        output.status.code(),
        String::from_utf8(output.stderr).unwrap(),
        made.filter(|name| name != "bin").collect(),
    )
}

// what the program tells of a start that it refuses
pub fn refusal(program: &str, reason: &str) -> String {
    match program {
        "factory" => format!("factory: refused (client-failed): {reason}\n"),
        _ => format!("{program}: {reason}\n"),
    }
}

#[test]
fn no_program_starts_under_a_name_that_no_instance_can_have() {
    let factory = Factory::without_programs("instance-names");
    let long = "a".repeat(33);
    let names: [(&[u8], &str); 6] = [
        (b"Main", "Main"),
        (b"a_b", "a_b"),
        (b"-a", "-a"),
        (b"main", "main"),
        (long.as_bytes(), &long),
        (b"a\xff\n", "a\u{fffd}\\u{a}"),
    ];
    for (name, shown) in names {
        let reason = format!(
            "FACTORY_INSTANCE is `{shown}`, which is no name of an instance: a name has 1 to 32 characters of a to z, 0 to 9 and `-`, begins with a letter or a digit and is not `main`"
        );
        let started = |program: &str, arguments: &[&str]| {
            let mut program = factory.program(program);
            program.env("FACTORY_INSTANCE", OsStr::from_bytes(name));
            program.args(arguments);
            program
        };
        for program in PROGRAMS {
            assert_eq!(
                ended(&factory, &mut started(program, &[])),
                (Some(1), refusal(program, &reason), Vec::new())
            );
        }
        // the CLI looks at the name before the words of the command, and tells a program of it in one object
        for command in [&["pending"][..], &["work", "shout"]] {
            assert_eq!(
                ended(&factory, &mut started("factory", command)),
                (Some(1), refusal("factory", &reason), Vec::new())
            );
        }
        let output = started("factory", &["pending", "--json"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(output.stderr, b"");
        let failure: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            failure,
            serde_json::json!({"refused": {"code": "client-failed", "description": reason,
                "retry_safe": false, "problems": [], "identity": null, "state": null}})
        );
    }
}

#[test]
fn an_empty_name_is_the_default_instance() {
    let empty = [("FACTORY_INSTANCE", String::new())];
    // both programs start only where they listen in the directory of the default instance
    let started = Factory::start_processes_with("instance-empty", &empty, &empty);
    let Some(factory) = started else {
        return;
    };
    let mut command = factory.command(&["work", "list"]);
    let output = command.env("FACTORY_INSTANCE", "").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(factory.path("data/factory/workspace").is_dir());
    assert!(factory.path("state/factory").is_dir());
}

#[test]
fn no_program_takes_a_place_from_the_directory_it_runs_in() {
    let factory = Factory::without_programs("instance-places");
    let relative =
        |variable: &str, value: &str| format!("{variable} is `{value}`, which is no absolute path");
    let no_channel = "XDG_RUNTIME_DIR is not set, so the private local channel has no place";
    for (program, variables, reason) in [
        (
            "factory-engine",
            &[("XDG_DATA_HOME", "data")][..],
            relative("XDG_DATA_HOME", "data"),
        ),
        (
            "factory-engine",
            &[("XDG_DATA_HOME", ""), ("HOME", "")],
            relative("HOME", ""),
        ),
        (
            "factory-executor",
            &[("XDG_STATE_HOME", "./state")],
            relative("XDG_STATE_HOME", "./state"),
        ),
        // where it looks for the works that the executor holds from before a restore
        (
            "factory-engine",
            &[("XDG_STATE_HOME", "./state")],
            relative("XDG_STATE_HOME", "./state"),
        ),
        // the logins of the harnesses rest there, also where the state has a variable of its own
        ("factory-executor", &[("HOME", "")], relative("HOME", "")),
        (
            "factory pending",
            &[("XDG_RUNTIME_DIR", "run")],
            relative("XDG_RUNTIME_DIR", "run"),
        ),
        (
            "factory-engine",
            &[("XDG_RUNTIME_DIR", "")],
            no_channel.into(),
        ),
        (
            "factory-executor",
            &[("XDG_RUNTIME_DIR", "")],
            no_channel.into(),
        ),
        (
            "factory pending",
            &[("XDG_RUNTIME_DIR", "")],
            no_channel.into(),
        ),
        // the command that asks the executor and not the engine
        (
            "factory check",
            &[("XDG_RUNTIME_DIR", "")],
            no_channel.into(),
        ),
    ] {
        let mut words = program.split(' ');
        let program = words.next().unwrap();
        let mut started = factory.program(program);
        started.args(words).envs(variables.iter().copied());
        assert_eq!(
            ended(&factory, &mut started),
            (Some(1), refusal(program, &reason), Vec::new())
        );
    }
}

#[test]
fn an_executor_needs_no_home_where_its_state_has_a_variable_of_its_own() {
    let Some(mut factory) = Factory::start_processes("instance-no-home") else {
        return;
    };
    factory.kill("factory-executor");
    // the start fails where the executor does not listen again
    factory.start_again_behind("factory-executor", &["env", "-u", "HOME"]);
}

#[test]
fn an_engine_starts_on_no_setting_but_a_whole_number_of_seconds_from_1() {
    let factory = Factory::without_programs("instance-settings");
    for setting in ["FACTORY_POLL_SECONDS", "FACTORY_CHECKS_SECONDS"] {
        for value in ["0", "+30", "", "x", "1.5", "18446744073709551616"] {
            let reason =
                format!("{setting} is `{value}`, which is no whole number of seconds from 1");
            assert_eq!(
                ended(
                    &factory,
                    factory.program("factory-engine").env(setting, value)
                ),
                (Some(1), refusal("factory-engine", &reason), Vec::new())
            );
        }
    }
}

#[test]
fn an_engine_starts_on_a_setting_that_no_clock_reaches() {
    let longest = u64::MAX.to_string();
    let settings = [
        ("FACTORY_POLL_SECONDS", longest.clone()),
        ("FACTORY_CHECKS_SECONDS", longest),
    ];
    let started = Factory::start_processes_with("instance-longest", &[], &settings);
    if let Some(factory) = started {
        factory.ok(&["pending"]);
    }
}

#[test]
fn the_directories_the_programs_make_are_private_and_one_that_was_there_keeps_its_mode() {
    let Some(mut factory) = Factory::start_processes("instance-modes") else {
        return;
    };
    let mode = |factory: &Factory, directory: &str| {
        let found = fs::metadata(factory.path(directory)).unwrap();
        found.permissions().mode() & 0o7777
    };
    for directory in [
        "data",
        "data/factory",
        "data/factory/workspace",
        "state",
        "state/factory",
        "run/factory",
    ] {
        assert_eq!(mode(&factory, directory), 0o700, "{directory}");
    }
    // each program holds the lock at the place where another one looks for it
    for lock in [
        "data/factory/workspace/.git/factory.lock",
        "state/factory/executor.lock",
    ] {
        let lock = File::open(factory.path(lock)).unwrap();
        assert!(lock.try_lock().is_err(), "{lock:?} is free");
    }

    factory.note("The owner opened both directories to others, and the programs start again.");
    let opened = ["data/factory/workspace", "state/factory"];
    for directory in opened {
        fs::set_permissions(factory.path(directory), Permissions::from_mode(0o755)).unwrap();
    }
    for program in ["factory-executor", "factory-engine"] {
        factory.kill(program);
        factory.start_again(program);
    }
    for directory in opened {
        assert_eq!(mode(&factory, directory), 0o755, "{directory}");
    }
}

#[test]
fn the_executor_takes_no_argument_and_the_engine_takes_a_restore_with_one_file_alone() {
    let factory = Factory::without_programs("instance-arguments");
    let engine = "the program takes no argument but `restore <file>`";
    let executor = "the program takes no argument";
    for (program, arguments, named, takes) in [
        (
            "factory-engine",
            &[&b"--version"[..]][..],
            "--version",
            engine,
        ),
        ("factory-engine", &[b"a\xff\n"], "a\u{fffd}\\u{a}", engine),
        ("factory-engine", &[b"restore"], "restore", engine),
        (
            "factory-engine",
            &[b"restore", b"1.tar", b"2.tar"],
            "2.tar",
            engine,
        ),
        ("factory-executor", &[b"x"], "x", executor),
        ("factory-executor", &[b"x\xff"], "x\u{fffd}", executor),
        // no role that the executor starts from its own file
        (
            "factory-executor",
            &[b"--role", b"cook", b"rice"],
            "--role",
            executor,
        ),
    ] {
        let mut started = factory.program(program);
        started.args(arguments.iter().map(|argument| OsStr::from_bytes(argument)));
        let told = format!("{program}: unexpected `{named}`: {takes}\n");
        assert_eq!(ended(&factory, &mut started), (Some(2), told, Vec::new()));
    }
}

#[test]
fn an_executor_whose_state_leaves_no_room_for_the_sockets_of_its_works_does_not_start() {
    let name = "instance-room";
    let root = std::env::temp_dir().join(format!("factory-{name}-{}", std::process::id()));
    // the base with which the path of the state directory has so many bytes
    let base = |bytes: usize| {
        let rest = bytes - root.as_os_str().len() - "//factory".len();
        root.join("s".repeat(rest)).display().to_string()
    };
    let started = Factory::start_processes_with(name, &[("XDG_STATE_HOME", base(66))], &[]);
    let Some(factory) = started else {
        return;
    };
    let mut refused = factory.program("factory-executor");
    let output = refused.env("XDG_STATE_HOME", base(67)).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        format!(
            "factory-executor: the state directory {}/factory has a path of 67 bytes, and only up to 66 leave room for the sockets of its works\n",
            base(67)
        )
    );
    assert!(!fs::exists(base(67)).unwrap());
}

#[test]
fn whatever_a_scenario_starts_finds_its_places_in_the_root_and_no_bus_of_the_person() {
    let Some(mut factory) = Factory::start_processes("instance-apart") else {
        return;
    };
    let (root, path) = (factory.root.display(), std::env::var("PATH").unwrap());
    let places = [
        ("HOME", format!("{root}/home")),
        ("PATH", format!("{root}/bin:{path}")),
        ("XDG_CONFIG_HOME", format!("{root}/config")),
        ("XDG_DATA_HOME", format!("{root}/data")),
        ("XDG_RUNTIME_DIR", format!("{root}/run")),
        ("XDG_STATE_HOME", format!("{root}/state")),
    ];
    let bus = "DBUS_SESSION_BUS_ADDRESS";
    for command in [factory.command(&["pending"]), factory.program("factory")] {
        let given: BTreeMap<_, _> = command.get_envs().collect();
        for (variable, place) in &places {
            assert_eq!(given[OsStr::new(variable)], Some(OsStr::new(place)));
        }
        assert_eq!(given[OsStr::new(bus)], None);
    }

    // the engine once more, behind a shell that writes down what both are started with
    factory.kill("factory-engine");
    let shell = ["sh", "-c", r#"env > started; exec "$@""#, "sh"];
    factory.start_again_behind("factory-engine", &shell);
    let started = read(&factory.path("started"));
    for (variable, place) in places {
        let place = format!("{variable}={place}");
        assert!(started.lines().any(|line| line == place), "{started}");
    }
    assert!(!started.contains(bus), "{started}");
}

#[test]
fn a_scenario_meets_a_stand_in_for_the_services_of_the_user_and_fails_once_it_called_them() {
    let factory = Factory::without_programs("instance-services");
    let root = factory.root.clone();
    let mut shell = Command::new("sh");
    factory.apart(&mut shell);
    // nothing is called where the shell finds another one
    let call =
        r#"[ "$(command -v systemctl)" = "$1" ] && systemctl --user start factory-engine.service"#;
    shell.args(["-c", call, "sh"]);
    let output = shell.arg(factory.path("bin/systemctl")).output().unwrap();
    let told = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(5), "{told}");
    assert_eq!(told, "Unit factory-engine.service not found.\n");

    let failure = catch_unwind(AssertUnwindSafe(|| drop(factory))).unwrap_err();
    assert_eq!(
        failure.downcast_ref::<String>().unwrap(),
        "the scenario called systemctl:\n--user start factory-engine.service\n"
    );
    // it stays for whoever reads why the scenario failed
    fs::remove_dir_all(root).unwrap();
}
