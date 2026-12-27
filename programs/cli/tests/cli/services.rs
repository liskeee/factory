// An installed factory under the real service manager of the user. Each scenario places instances of its own among the
// services of the person who runs it, with all their directories in its root, and takes them away at its end. So that
// nobody's services are touched by chance, they run only where FACTORY_SERVICES is set, as in CI.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::check::log_in;
use crate::executor::{GIT, PASSED, origin, program, scene_of, show_work_until, wait_for_file};
use crate::install::{COMPONENTS, OTHER, real_build};
use crate::lifecycle::{
    AT_APPROVE, ENGINE, EXECUTOR, NO_EXECUTOR, RESUMED, STOPS, assert_built_at_once,
    executor_status, file_held, held, let_go, running,
};
use crate::on_demand::assert_refused;
use crate::session_limit::{filing, set_up};
use crate::support::{Factory, read};

const UNITS: &str = "home/.config/systemd/user";

struct Services {
    factory: Factory,
    // the units of the scenario, each with the log of its program
    units: Vec<(String, PathBuf)>,
}

impl Services {
    // a root whose units the real service manager reads, with the programs of a build in `build`
    fn new(name: &str) -> Option<Services> {
        if std::env::var_os("FACTORY_SERVICES").is_none_or(|value| value.is_empty()) {
            eprintln!(
                "skipped: it installs services of the user who runs it, and only where FACTORY_SERVICES is set"
            );
            return None;
        }
        let mut factory = Factory::for_sessions(name)?;
        fs::remove_file(factory.path("bin/systemctl")).unwrap();
        let runtime = std::env::var_os("XDG_RUNTIME_DIR");
        factory.runtime = runtime.expect("the service manager is found by it").into();
        // of the home of that user a scenario sees this directory alone
        let units = PathBuf::from(std::env::var_os("HOME").unwrap()).join(".config/systemd/user");
        fs::create_dir_all(&units).unwrap();
        fs::create_dir_all(factory.path("home/.config/systemd")).unwrap();
        std::os::unix::fs::symlink(units, factory.path(UNITS)).unwrap();
        real_build(&factory, "build", false);
        Some(Services {
            factory,
            units: Vec::new(),
        })
    }

    // Installs the build as an instance that is the scenario's alone, which every later command is for. `more` stands
    // in a file of the owner beside each unit.
    fn install(&mut self, stem: &str, build: &str, more: &str) {
        let factory = &mut self.factory;
        factory.instance = Some(format!("{stem}{}", std::process::id()));
        for name in [ENGINE, EXECUTOR] {
            let unit = factory.unit(name);
            let log = factory.path(&format!("{unit}.log"));
            // what a scenario gives its programs beside that which the unit has from the installation
            let mut machine = Command::new(name);
            factory.on_machine(&mut machine);
            let mut environment = String::new();
            for (variable, value) in machine.get_envs() {
                let variable = variable.to_str().unwrap();
                let of_unit = ["PATH", "XDG_", "FACTORY_INSTANCE"];
                if of_unit.iter().any(|start| variable.starts_with(start)) {
                    continue;
                }
                environment += &match value {
                    Some(value) => {
                        format!("Environment=\"{variable}={}\"\n", value.to_str().unwrap())
                    }
                    None => format!("UnsetEnvironment={variable}\n"),
                };
            }
            let root = factory.root.display();
            let drop_in = format!(
                "[Service]\nWorkingDirectory={root}\nStandardError=append:{}\n{environment}{more}",
                log.display()
            );
            let place = format!("{UNITS}/{unit}.d");
            self.units.push((unit, log));
            fs::create_dir_all(factory.path(&place)).unwrap();
            factory.write(&format!("{place}/scenario.conf"), &drop_in);
        }
        factory.cli = factory.path(&format!("{build}/factory"));
        factory.ok(&["install", "--from", build]);
    }

    // what the service manager says of the service of the program
    fn property(&self, name: &str, property: &str) -> String {
        let unit = self.factory.unit(name);
        systemctl(&["show", "--property", property, "--value", &unit])
    }

    fn until(&self, name: &str, property: &str, wanted: impl Fn(&str) -> bool) -> String {
        let asked = Instant::now();
        loop {
            let found = self.property(name, property);
            if wanted(&found) {
                return found;
            }
            let took = asked.elapsed();
            assert!(
                took < Duration::from_secs(30),
                "{name}: {property}={found} after {took:?}"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn main_process(&self, name: &str) -> i32 {
        let process = self.until(name, "MainPID", |process| process != "0");
        process.parse().unwrap()
    }

    // the program crashes, and gives how long the service manager took to start it again
    fn crash(&self, name: &str) -> Duration {
        let old = self.main_process(name);
        let crashed = Instant::now();
        kill(old);
        self.back_after(name, old);
        crashed.elapsed()
    }

    // the process of the service that follows this one
    fn back_after(&self, name: &str, old: i32) -> i32 {
        let old = old.to_string();
        let new = self.until(name, "MainPID", |process| process != old && process != "0");
        new.parse().unwrap()
    }

    // every process that the service manager counts to the service
    fn processes(&self, group: &str) -> Vec<i32> {
        let group = format!("/sys/fs/cgroup{group}/cgroup.procs");
        let processes = fs::read_to_string(group).unwrap_or_default();
        processes.lines().map(|id| id.parse().unwrap()).collect()
    }

    // The service stays as it is, for longer than a restart would take.
    fn assert_stays(&self, name: &str, state: &str) {
        self.until(name, "ActiveState", |found| found == state);
        thread::sleep(Duration::from_millis(1500));
        assert_eq!(self.property(name, "ActiveState"), state, "{name}");
    }

    fn failed(&self, name: &str) -> String {
        let program = name.strip_prefix("factory-").unwrap();
        let unit = self.factory.unit(name);
        format!(
            "the service {unit} has failed: `journalctl --user -u {unit}` tells why, and `factory {program} start` starts it again"
        )
    }
}

impl Drop for Services {
    fn drop(&mut self) {
        if thread::panicking() {
            for (unit, log) in &self.units {
                eprintln!("----- {unit}\n{}", systemctl(&["show", unit]));
                let mut journal = Command::new("journalctl");
                let journal = journal.args(["--user", "--no-pager", "--lines", "50", "-u", unit]);
                let journal = journal
                    .output()
                    .map(|told| [told.stdout, told.stderr].concat());
                let journal = journal.unwrap_or_else(|error| error.to_string().into());
                eprintln!("----- its journal\n{}", String::from_utf8_lossy(&journal));
                let log = fs::read_to_string(log).unwrap_or_else(|error| error.to_string());
                eprintln!("----- the log of its program\n{log}");
            }
        }
        for (unit, _) in &self.units {
            systemctl(&["disable", unit]);
            // it starts no more, and the end signal alone would wait for a session
            systemctl(&["stop", "--no-block", unit]);
            systemctl(&["kill", "--signal=KILL", unit]);
            systemctl(&["stop", unit]);
            systemctl(&["reset-failed", unit]);
            let _ = fs::remove_file(self.factory.path(&format!("{UNITS}/{unit}")));
            let _ = fs::remove_dir_all(self.factory.path(&format!("{UNITS}/{unit}.d")));
            let instance = unit.rsplit_once('-').unwrap().0;
            let _ = fs::remove_dir_all(self.factory.runtime.join(instance));
        }
        systemctl(&["daemon-reload"]);
    }
}

fn kill(process: i32) {
    assert_eq!(unsafe { libc::kill(process, libc::SIGKILL) }, 0);
}

// what the service manager says to a call, as the owner makes it
fn systemctl(arguments: &[&str]) -> String {
    let mut systemctl = Command::new("timeout");
    systemctl
        .args(["30", "systemctl", "--user"])
        .args(arguments);
    let output = systemctl.output().unwrap();
    let said = [output.stdout, output.stderr].concat();
    String::from_utf8_lossy(&said).trim().to_string()
}

// how many sessions of the history did not finish, and not of the consent, which repeats them
fn unfinished(show: &str) -> usize {
    let line = "\n  Build visit 1: a session did not finish";
    show.matches(line).count()
}

#[test]
fn a_program_that_crashes_is_back_after_a_second_and_after_the_fourth_time_the_owner_starts_it() {
    let Some(mut services) = Services::new("units-crash") else {
        return;
    };
    services.install("crash", "build", "");
    let factory = &services.factory;
    for name in [ENGINE, EXECUTOR] {
        assert_eq!(services.property(name, "ActiveState"), "inactive");
    }
    origin(factory, "api", "alert.rs");
    factory.note("The first command starts the engine, and the first work the executor.");
    set_up(factory);
    assert_eq!(services.property(ENGINE, "ActiveState"), "active");
    assert_eq!(services.property(EXECUTOR, "ActiveState"), "inactive");
    scene_of(factory, "w1", 2, &held());
    scene_of(factory, "w1", 3, PASSED);
    file_held(factory, "w1");

    factory.note("Each program crashes under the session, and the work walks on by itself.");
    let back = |took: Duration| assert!(took >= Duration::from_millis(900), "back after {took:?}");
    back(services.crash(ENGINE));
    wait_for_file(factory, "w1/2.runs");
    back(services.crash(EXECUTOR));
    let show = show_work_until(factory, "w1", AT_APPROVE);
    assert_eq!(unfinished(&show), 2, "{show}");

    factory.note("The executor crashes three times more.");
    back(services.crash(EXECUTOR));
    back(services.crash(EXECUTOR));
    kill(services.main_process(EXECUTOR));
    services.assert_stays(EXECUTOR, "failed");
    scene_of(factory, "w2", 1, PASSED);
    let show = factory.exits(12, &filing("quick", "stand-in", true));
    let waits = format!(
        "status: waiting for an executor at Build: {}\n",
        services.failed(EXECUTOR)
    );
    assert!(show.contains(&waits), "{show}");
    services.assert_stays(EXECUTOR, "failed");
    assert_eq!(factory.ok(&["executor", "start"]), "started the executor\n");
    let show = show_work_until(factory, "w2", AT_APPROVE);
    assert_eq!(unfinished(&show), 0, "{show}");

    factory.note("Each crashes once more, the engine under a stop that waits and under one that does not, and the executor before its stop.");
    let stays_down = |name| {
        thread::sleep(Duration::from_millis(1500));
        assert_eq!(services.property(name, "MainPID"), "0", "{name}");
    };
    scene_of(factory, "w3", 2, &held());
    file_held(factory, "w3");
    let mut waits = factory.begin(&["engine", "stop", "--wait"]);
    assert_eq!(waits.accepted(), STOPS);
    kill(services.main_process(ENGINE));
    let run = waits.finish(factory);
    let stopped = format!("{STOPS}stopped the engine\n");
    assert_eq!((run.status, run.stdout), (0, stopped), "{}", run.stderr);
    stays_down(ENGINE);
    assert_eq!(factory.ok(&["engine", "start"]), "started the engine\n");
    wait_for_file(factory, "w3/2.runs");
    assert_eq!(factory.ok(&["engine", "stop"]), STOPS);
    kill(services.main_process(ENGINE));
    stays_down(ENGINE);
    kill(services.main_process(EXECUTOR));
    let stop = ["executor", "stop", "--wait"];
    assert_eq!(factory.ok(&stop), NO_EXECUTOR);
    stays_down(EXECUTOR);
}

#[test]
fn an_executor_that_is_killed_as_it_launches_leaves_no_process_behind() {
    let Some(mut services) = Services::new("units-launch") else {
        return;
    };
    // what this scenario looks at is the end of the service alone, which its own restarts would hold up for half a minute
    let often = "RestartSec=50ms\n[Unit]\nStartLimitIntervalSec=0\n";
    services.install("launch", "build", often);
    let factory = &services.factory;
    program(factory, "git", GIT);
    program(factory, "gh", "exit 1");
    program(factory, "mise", "echo 2026.11.4");
    // a harness with a login that never tells its version
    program(factory, "codex", "exec sleep 1000");
    log_in(factory, &["codex"]);
    // With this file a round leaves a process, so a kill does hit the launch before it is bound to the executor.
    let spares = format!("{UNITS}/{}.d/spares.conf", factory.unit(EXECUTOR));
    factory.write(&spares, "[Service]\nKillMode=process\n");
    systemctl(&["daemon-reload"]);
    factory.ok(&["executor", "start"]);
    factory.ok(&["harness", "program", "codex", "bin"]);
    let group = services.property(EXECUTOR, "ControlGroup");
    let launched = |old: i32, of: &str| {
        services.processes(&group).into_iter().find(|process| {
            let command = fs::read(format!("/proc/{process}/cmdline")).unwrap_or_default();
            let command = String::from_utf8_lossy(&command);
            *process != old && command.starts_with("/usr/bin/bwrap") && command.contains(of)
        })
    };
    // kills the executor as it launches, and gives what the next one finds in the control group beside itself
    let left = |round: usize| -> Vec<i32> {
        let serves = (0..1000).any(|_| {
            thread::sleep(Duration::from_millis(5));
            executor_status(factory) == running("running")
        });
        assert!(serves, "round {round}");
        let old = services.main_process(EXECUTOR);
        let check = factory.begin(&["check"]);
        // the empty execution, with which the check begins, or the one of the harness
        let of = if round % 4 == 3 {
            "/factory/harness/codex"
        } else {
            "--"
        };
        let asked = Instant::now();
        let launch = loop {
            if let Some(launch) = launched(old, of) {
                break launch;
            }
            if asked.elapsed() > Duration::from_secs(20) {
                let check = check.finish(factory);
                panic!(
                    "round {round}: no launch: {} {}",
                    check.stdout, check.stderr
                );
            }
        };
        // Bubblewrap starts its child and binds itself to the executor within a millisecond of this moment, so it is
        // held where it stands. It may have ended.
        unsafe { libc::kill(launch, libc::SIGSTOP) };
        kill(old);
        let new = services.back_after(EXECUTOR, old);
        let mut left = services.processes(&group);
        left.retain(|process| *process != new);
        assert_eq!(check.finish(factory).status, 1);
        left
    };
    let hit = (0..100).any(|round| !left(round).is_empty());
    assert!(hit, "no kill hit a launch, so this shows nothing");
    fs::remove_file(factory.path(&spares)).unwrap();
    systemctl(&["daemon-reload"]);
    systemctl(&["kill", "--signal=KILL", &factory.unit(EXECUTOR)]);
    for round in 0..32 {
        let left = left(round);
        assert!(left.is_empty(), "round {round}: {left:?}");
    }
}

#[test]
fn a_stop_by_the_service_manager_waits_for_the_session_and_an_executor_with_status_10_stays_down() {
    let Some(mut services) = Services::new("units-stop") else {
        return;
    };
    services.install("stop", "build", "");
    let factory = &services.factory;
    origin(factory, "api", "alert.rs");
    set_up(factory);
    file_held(factory, "w1");
    let before = [ENGINE, EXECUTOR].map(|name| services.main_process(name));

    factory.note("The service manager stops both, as at the end of the last login.");
    let mut stop = Command::new("timeout");
    stop.args(["60", "systemctl", "--user", "stop"]);
    stop.args([ENGINE, EXECUTOR].map(|name| factory.unit(name)));
    let mut stop = stop.stdout(Stdio::null()).spawn().unwrap();
    for name in [ENGINE, EXECUTOR] {
        services.until(name, "ActiveState", |state| state == "deactivating");
    }
    thread::sleep(Duration::from_millis(1500));
    assert!(stop.try_wait().unwrap().is_none(), "it left the session");
    let after = [ENGINE, EXECUTOR].map(|name| services.main_process(name));
    assert_eq!(after, before);
    let_go(factory, "w1");
    assert!(stop.wait().unwrap().success());
    for name in [ENGINE, EXECUTOR] {
        services.assert_stays(name, "inactive");
        assert_eq!(services.property(name, "Result"), "success");
    }
    let state = factory.path(&format!("state/{}", factory.directory()));
    assert!(
        !state.join("stopped").exists(),
        "nobody but the owner says so"
    );
    assert_built_at_once(factory, "w1");

    factory.note("The owner stops both, and the executor ends by itself.");
    // no `--wait`, with which the command would tell the service manager of its end too, as of each stop of the engine
    factory.ok(&["executor", "start"]);
    let drains = "the executor drains: 0 sessions run\n";
    assert_eq!(factory.ok(&["executor", "stop"]), drains);
    let stops = "the engine stops when 0 sessions have ended\n";
    assert_eq!(factory.ok(&["engine", "stop"]), stops);
    for name in [ENGINE, EXECUTOR] {
        services.assert_stays(name, "inactive");
    }

    factory.note(
        "An executor could not confirm the end of a session, for which it has a status of its own.",
    );
    let place = COMPONENTS.replace("factory", &factory.directory());
    factory.write("status-10", "#!/bin/sh\nexit 10\n");
    let mut install = Command::new("install");
    let install = install.args(["-m", "755", "status-10"]);
    let install = install.arg(format!("{place}/{EXECUTOR}"));
    assert!(
        install
            .current_dir(&factory.root)
            .status()
            .unwrap()
            .success()
    );
    let told = services.failed(EXECUTOR);
    assert_refused(
        factory,
        &["executor", "start"],
        "executor-unreachable",
        &told,
    );
    services.assert_stays(EXECUTOR, "failed");
    assert_eq!(services.property(EXECUTOR, "ExecMainStatus"), "10");
    assert_eq!(services.property(EXECUTOR, "NRestarts"), "0");
}

#[test]
fn the_engine_has_the_settings_of_the_owner_and_each_program_a_start_at_login_of_its_own() {
    let Some(mut services) = Services::new("units-settings") else {
        return;
    };
    services.install("set", "build", "");
    let factory = &services.factory;
    let settings = format!("config/{}/engine.env", factory.directory());
    factory.note("The engine refuses a setting, and the command that needs it says so.");
    factory.write(&settings, "FACTORY_POLL_SECONDS=x\n");
    let told = services.failed(ENGINE);
    assert_refused(factory, &["pending"], "engine-unreachable", &told);
    let log = read(&factory.path(&format!("{}.log", factory.unit(ENGINE))));
    let refusals = log.matches("FACTORY_POLL_SECONDS is `x`").count();
    // a start of the command that met the end of the program counts beside those of the service manager
    assert!((3..=4).contains(&refusals), "{log}");
    factory.note("The owner mends it.");
    factory.write(&settings, "FACTORY_POLL_SECONDS=7\n");
    assert_eq!(factory.ok(&["engine", "start"]), "started the engine\n");
    let engine = services.main_process(ENGINE);
    let environment = read(&PathBuf::from(format!("/proc/{engine}/environ")));
    let has = |setting: &str| environment.split('\0').any(|variable| variable == setting);
    assert!(has("FACTORY_POLL_SECONDS=7"), "{environment}");

    let enabled = || [ENGINE, EXECUTOR].map(|name| systemctl(&["is-enabled", &factory.unit(name)]));
    assert_eq!(enabled(), ["disabled", "disabled"]);
    for (component, turned, both) in [
        ("engine", "on", ["enabled", "disabled"]),
        ("executor", "on", ["enabled", "enabled"]),
        ("engine", "off", ["disabled", "enabled"]),
        ("executor", "off", ["disabled", "disabled"]),
    ] {
        factory.ok(&[component, "autostart", turned]);
        assert_eq!(enabled(), both, "{component} {turned}");
    }
    assert_eq!(services.main_process(ENGINE), engine);
    assert_eq!(services.property(EXECUTOR, "ActiveState"), "inactive");
}

#[test]
fn an_update_from_another_version_loses_no_work_while_a_second_instance_works_on() {
    let Some(mut services) = Services::new("units-update") else {
        return;
    };
    real_build(&services.factory, "old", true);
    services.install("old", "old", "");
    let updated = services.factory.instance.clone();
    let factory = &services.factory;
    origin(factory, "api", "alert.rs");
    set_up(factory);
    scene_of(factory, "w1", 1, PASSED);
    factory.exits(10, &filing("quick", "stand-in", true));
    file_held(factory, "w2");

    let scenes = factory.path("scenes/second");
    let scenes = format!(
        "Environment=\"FACTORY_STAND_IN_SCENES={}\"\n",
        scenes.display()
    );
    services.install("new", "build", &scenes);
    let second = services.factory.instance.clone();
    let factory = &services.factory;
    origin(factory, "api", "alert.rs");
    set_up(factory);
    scene_of(factory, "second/w1", 1, &held());
    factory.ok(&filing("quick", "stand-in", false));
    wait_for_file(factory, "second/w1/runs");
    let of_second = [ENGINE, EXECUTOR].map(|name| services.main_process(name));

    let factory = &mut services.factory;
    factory.instance = updated;
    factory.note(
        "The CLI of the new build stops the programs of the old one, which wait for their session.",
    );
    let refused = factory.exits(1, &["pending", "--json"]);
    assert!(refused.contains("protocol-incompatible"), "{refused}");
    let stops = [
        ("engine", "the engine stops when its sessions have ended\n"),
        (
            "executor",
            "the executor drains: it stops when its sessions have ended\n",
        ),
    ];
    let mut waiting = stops.map(|(component, _)| factory.begin(&[component, "stop", "--wait"]));
    for (waits, (_, told)) in waiting.iter_mut().zip(stops) {
        assert_eq!(waits.accepted(), told);
    }
    let factory = &services.factory;
    for name in [ENGINE, EXECUTOR] {
        services.until(name, "ActiveState", |state| state == "deactivating");
    }
    thread::sleep(Duration::from_millis(500));
    let status = factory.ok(&["status"]);
    let running_yet =
        format!("engine: running, version {OTHER}\nexecutor: running, version {OTHER}");
    assert!(status.starts_with(&running_yet), "{status}");
    let_go(factory, "w2");
    for (waits, (component, told)) in waiting.into_iter().zip(stops) {
        let run = waits.finish(factory);
        let stopped = format!("{told}stopped the {component}\n");
        assert_eq!((run.status, run.stdout), (0, stopped), "{}", run.stderr);
    }
    for name in [ENGINE, EXECUTOR] {
        assert_eq!(services.property(name, "ActiveState"), "inactive");
    }
    factory.ok(&["install", "--from", "build"]);
    assert_eq!(factory.ok(&["executor", "resume"]), RESUMED);
    assert_eq!(factory.ok(&["engine", "start"]), "started the engine\n");
    assert_eq!(executor_status(factory), running("running"));
    for work in ["w1", "w2"] {
        let show = show_work_until(factory, work, AT_APPROVE);
        assert_eq!(unfinished(&show), 0, "{show}");
        let ended = factory.ok(&["consent", work, "pass", "--wait"]);
        assert!(ended.contains("status: ended\n"), "{ended}");
    }

    services.factory.instance = second;
    let factory = &services.factory;
    factory.note("Nothing of it reached the second instance.");
    let now = [ENGINE, EXECUTOR].map(|name| services.main_process(name));
    assert_eq!(now, of_second);
    let_go(factory, "second/w1");
    let show = show_work_until(factory, "w1", AT_APPROVE);
    assert_eq!(unfinished(&show), 0, "{show}");
}
