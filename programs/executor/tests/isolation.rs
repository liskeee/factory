use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use repositories::{Fetched, Push, Pushed};
use rustix::process::{Pid, Resource, Rlimit, getrlimit, prlimit};
use sandbox::{Ended, Execution, Exit, Grant, MEDIATOR_LOG, Mediation, Role, SESSION_HOME};
use sessions::SILENCE;

const ROLES: &str = env!("CARGO_BIN_EXE_factory-executor");
const PUBLIC_PROBE: &str = "registry.npmjs.org:443";

struct Root(PathBuf);

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Root {
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn mediator_log(&self) -> String {
        fs::read_to_string(self.path("run").join(MEDIATOR_LOG)).unwrap_or_default()
    }
}

fn root(name: &str) -> Option<Root> {
    if !sandbox::available() {
        eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
        return None;
    }
    let root = std::env::temp_dir().join(format!("isolation-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for directory in ["home", "work", "input"] {
        fs::create_dir_all(root.join(directory)).unwrap();
    }
    Some(Root(root))
}

fn network() -> bool {
    let reachable = PUBLIC_PROBE
        .to_socket_addrs()
        .ok()
        .and_then(|mut addresses| addresses.next())
        .is_some_and(|address| {
            TcpStream::connect_timeout(&address, Duration::from_secs(3)).is_ok()
        });
    if !reachable {
        eprintln!("skipped: {PUBLIC_PROBE} is unreachable from the host");
    }
    reachable
}

fn session(root: &Root, script: &str) -> Execution {
    Execution {
        program: "/usr/bin/bash".into(),
        arguments: vec!["-c".into(), script.into()],
        directory: SESSION_HOME.into(),
        grants: vec![
            Grant::writable(root.path("work"), "/factory/work"),
            Grant::read_only(root.path("input"), "/factory/input"),
        ],
        environment: Vec::new(),
        home: Some(root.path("home")),
        mediation: Some(Mediation {
            roles: ROLES.into(),
            runtime: root.path("run"),
            refused: Vec::new(),
        }),
        ..Execution::default()
    }
}

// the roles of the executor, with a script in the place of its session entry
fn roles(root: &Root, entry: &str) -> PathBuf {
    let script = format!(
        "#!/bin/sh\n[ \"$2\" = session-entry ] || exec '{ROLES}' \"$@\"\nshift 2\n{entry}\n"
    );
    fs::write(root.path("script"), script).unwrap();
    // `install` writes the program, so no other test of this process holds it open while it is started
    let mut install = Command::new("install");
    install.args(["-m", "755", "script", "roles"]);
    assert!(install.current_dir(&root.0).status().unwrap().success());
    root.path("roles")
}

// makes or refreshes the mirror api.git, whose hosting is inside the execution
fn make(root: &Root, roles: &Path, remote: &str) -> Fetched {
    let mediation = Mediation {
        roles: roles.into(),
        runtime: root.path("run"),
        refused: Vec::new(),
    };
    let token = || Ok("token".into());
    repositories::mirror(&root.path("api.git"), remote, token, mediation, SILENCE).unwrap()
}

fn record(name: &str, command: &str, output: &str) {
    if let Some(directory) = std::env::var_os("FACTORY_TRANSCRIPT") {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(PathBuf::from(directory).join(format!("isolation-{name}.txt")))
            .unwrap();
        writeln!(file, "$ {command}\n{output}").unwrap();
    }
}

fn run(name: &str, root: &Root, execution: &Execution) -> (Ended, String) {
    let ran = sandbox::run(execution, SILENCE).unwrap();
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&ran.stderr)
    );
    let shown = execution.arguments.last().cloned().unwrap_or_default();
    record(name, &shown, &format!("{output}[{:?}]", ran.ended));
    let log = root.mediator_log();
    if !log.is_empty() {
        record(name, "cat mediator.log", &log);
    }
    (ran.ended, output)
}

fn alive(namespace: u64) -> bool {
    let link = PathBuf::from(format!("pid:[{namespace}]"));
    fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .any(|entry| fs::read_link(entry.path().join("ns/pid")).is_ok_and(|ns| ns == link))
}

#[test]
fn a_session_reads_and_writes_only_its_grants() {
    let Some(root) = root("grants") else {
        return;
    };
    fs::write(root.path("input/brief.md"), "input\n").unwrap();
    fs::write(root.path("host-secret"), "a host secret\n").unwrap();
    let host_home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
    // as a program of the factory that serves the machine, whose user the session runs as
    let _served = contracts::bind_private(&root.path("channels/engine.sock")).unwrap();
    let script = format!(
        r#"test -e {secret} && echo host-file-visible || echo host-file-hidden
test -e {host_home} && echo host-home-visible || echo host-home-hidden
test -e {channels} && echo channels-visible || echo channels-hidden
find / \( -path /proc -o -path /usr \) -prune -o -print 2>/dev/null | while read -r place; do [ -S "$place" ] && echo "socket $place"; done
cat /factory/input/brief.md
printf changed > /factory/input/brief.md 2>/dev/null && echo input-written || echo input-refused
cat /factory/handed
printf changed > /factory/handed 2>/dev/null && echo handed-written || echo handed-refused
for directory in /factory/work /home/session /tmp; do printf session > $directory/probe && echo wrote-$directory; done
printf x > /usr/probe 2>/dev/null && echo system-written || echo system-refused
printf x > /probe 2>/dev/null && echo root-written || echo root-refused
ls /"#,
        secret = root.path("host-secret").display(),
        channels = root.path("channels").display()
    );
    let mut execution = session(&root, &script);
    execution.files = vec![("from memory\n".into(), "/factory/handed".into())];
    let (ended, output) = run("grants", &root, &execution);

    assert_eq!(ended.exit, Exit::Code(0), "{output}");
    for line in [
        "host-file-hidden",
        "host-home-hidden",
        "channels-hidden",
        "input\n",
        "input-refused",
        "from memory\n",
        "handed-refused",
        "wrote-/factory/work",
        "wrote-/home/session",
        "wrote-/tmp",
        "system-refused",
        "root-refused",
    ] {
        assert!(output.contains(line), "{line} in {output}");
    }
    let sockets: Vec<_> = output
        .lines()
        .filter(|line| line.starts_with("socket "))
        .collect();
    assert_eq!(sockets, ["socket /factory/run/mediator.sock"], "{output}");
    assert_eq!(read(&root.path("input/brief.md")), "input\n");
    assert_eq!(read(&root.path("work/probe")), "session");
    assert_eq!(read(&root.path("home/probe")), "session");
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

#[test]
fn a_descriptor_that_the_executor_was_started_with_stays_outside_a_session() {
    let Some(root) = root("descriptors") else {
        return;
    };
    // as `flock <directory> factory-executor` hands its own on
    let held = fs::File::open(&root.0).unwrap();
    rustix::io::fcntl_setfd(&held, rustix::io::FdFlags::empty()).unwrap();
    let (_, output) = run("descriptors", &root, &session(&root, "ls /proc/self/fd"));
    // with the fourth `ls` reads the directory
    assert_eq!(output, "0\n1\n2\n3\n");
}

#[test]
fn a_session_environment_holds_only_the_fixed_set_and_no_privilege() {
    let Some(root) = root("environment") else {
        return;
    };
    let mut execution = session(&root, "");
    execution.program = "/usr/bin/env".into();
    execution.arguments = Vec::new();
    execution
        .environment
        .push(("FACTORY_ADDED".into(), "by the caller".into()));
    execution.path = vec!["/factory/toolchains/node/bin".into()];
    let identity = (
        "Ada \"the\" Owner".to_string(),
        "ada@example.org".to_string(),
    );
    execution.identity = Some(identity.clone());
    let (ended, output) = run("environment", &root, &execution);

    assert_eq!(ended.exit, Exit::Code(0), "{output}");
    let found: BTreeSet<String> = output.lines().map(str::to_string).collect();
    let mut expected: BTreeSet<String> =
        sandbox::session_environment(&execution.path, Some(&identity))
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect();
    expected.insert("FACTORY_ADDED=by the caller".into());
    expected.insert(format!("PWD={SESSION_HOME}"));
    assert_eq!(found, expected);
    assert!(found.contains("PATH=/factory/toolchains/node/bin:/usr/local/bin:/usr/bin:/bin"));
    assert!(found.contains("GIT_COMMITTER_EMAIL=ada@example.org"));

    // the identity is the read-only .gitconfig of the home, and no caller sets a key of it
    execution.program = "/usr/bin/bash".into();
    execution.arguments = vec![
        "-c".into(),
        "git config --global user.name; git config --global user.name other || echo refused".into(),
    ];
    let (_, output) = run("environment", &root, &execution);
    assert!(output.contains("Ada \"the\" Owner\n"), "{output}");
    assert!(output.contains("refused"), "{output}");
    execution
        .environment
        .push(("GIT_AUTHOR_NAME".into(), "other".into()));
    assert!(sandbox::run(&execution, SILENCE).is_err());

    let (_, output) = run(
        "environment",
        &root,
        &session(
            &root,
            "grep CapEff /proc/self/status; id -u; cut -d: -f1 /proc/net/dev | tail -n +3; cat ~/.ssh/config",
        ),
    );
    assert!(output.contains("CapEff:\t0000000000000000"), "{output}");
    assert!(output.contains(&rustix::process::getuid().as_raw().to_string()));
    assert_eq!(
        output
            .lines()
            .filter(|line| line.trim() == "lo" || line.contains("eth") || line.contains("en"))
            .map(str::trim)
            .collect::<Vec<_>>(),
        vec!["lo"],
        "{output}"
    );
    assert!(output.contains("ProxyCommand /factory/bin/factory-executor --role ssh-proxy %h %p"));
}

#[test]
fn a_session_reaches_no_host_service_and_no_non_public_address() {
    let Some(root) = root("host-services") else {
        return;
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let script = format!(
        r#"(echo > /dev/tcp/127.0.0.1/{port}) 2>/dev/null && echo host-loopback-reached || echo host-loopback-unreachable
for target in 127.0.0.1:{port} localhost:{port} 10.0.0.1:443 192.168.1.1:443 169.254.169.254:80 '[::1]:443' '[fd00::1]:443' '[::ffff:127.0.0.1]:{port}'; do
    exec 3<>/dev/tcp/127.0.0.1/8124
    printf 'CONNECT %s HTTP/1.1\r\n\r\n' "$target" >&3
    read -r status <&3
    echo "$target -> $status"
    exec 3<&-
done
curl -sS -o /dev/null -w 'plain http -> %{{http_code}}\n' http://example.com/"#
    );
    let (ended, output) = run("host-services", &root, &session(&root, &script));

    assert_eq!(ended.exit, Exit::Code(0), "{output}");
    assert!(output.contains("host-loopback-unreachable"), "{output}");
    for target in [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        "10.0.0.1:443".into(),
        "192.168.1.1:443".into(),
        "169.254.169.254:80".into(),
        "[::1]:443".into(),
        "[fd00::1]:443".into(),
        format!("[::ffff:127.0.0.1]:{port}"),
    ] {
        assert!(
            output.contains(&format!("{target} -> HTTP/1.1 403 Forbidden")),
            "{target} in {output}"
        );
    }
    assert!(output.contains("plain http -> 405"), "{output}");
    assert!(matches!(listener.accept(), Err(error) if error.kind() == ErrorKind::WouldBlock));
    let log = root.mediator_log();
    assert!(
        log.contains("refused CONNECT 10.0.0.1:443: 10.0.0.1 is not a public address"),
        "{log}"
    );
    assert!(log.contains("refused GET http://example.com/"), "{log}");
}

#[test]
fn a_session_reaches_a_public_host_only_through_the_mediator() {
    let Some(root) = root("public") else {
        return;
    };
    if !network() {
        return;
    }
    let script = r#"curl -fsS -o /dev/null -w 'through the mediator -> %{http_code}\n' https://registry.npmjs.org/is-number/latest
curl -sS --noproxy '*' --connect-timeout 3 -o /dev/null https://1.1.1.1/ 2>&1; echo "direct -> exit $?"
git ls-remote https://github.com/octocat/Hello-World.git HEAD | cut -c1-12 | sed 's/^/https git -> /'
ssh -o BatchMode=yes -o ConnectTimeout=10 -o StrictHostKeyChecking=accept-new -o UserKnownHostsFile=/tmp/known_hosts -T git@github.com 2>&1 | tail -n 1"#;
    let (_, output) = run("public", &root, &session(&root, script));

    assert!(output.contains("through the mediator -> 200"), "{output}");
    assert!(
        output.contains("direct -> exit 7") || output.contains("direct -> exit 6"),
        "{output}"
    );
    // GitHub turns the anonymous Git of a busy address away at times, and that answer crossed the mediator too
    let answers = ["https git -> ", "The requested URL returned error: "];
    assert!(
        answers.iter().any(|answer| output.contains(answer)),
        "{output}"
    );
    assert!(output.contains("Permission denied (publickey)"), "{output}");
    let log = root.mediator_log();
    for target in ["registry.npmjs.org:443", "github.com:443", "github.com:22"] {
        assert!(
            log.contains(&format!("allowed CONNECT {target} via ")),
            "{target} in {log}"
        );
    }
    assert!(!log.contains("1.1.1.1"), "{log}");
}

#[test]
fn a_session_keeps_its_own_loopback_for_its_servers() {
    let Some(root) = root("own-loopback") else {
        return;
    };
    if !Path::new("/usr/bin/python3").is_file() {
        eprintln!("skipped: /usr/bin/python3 is missing");
        return;
    }
    let script = r#"cd /factory/work && printf 'own server\n' > page.txt
python3 -m http.server 8123 --bind 127.0.0.1 >/dev/null 2>&1 &
for attempt in $(seq 50); do curl -fsS http://127.0.0.1:8123/page.txt 2>/dev/null && break; sleep 0.1; done"#;
    let (ended, output) = run("own-loopback", &root, &session(&root, script));

    assert_eq!(ended.exit, Exit::Code(0), "{output}");
    assert!(output.contains("own server"), "{output}");
    assert!(!root.mediator_log().contains("8123"));
}

#[test]
fn git_a_loopback_connection_and_a_sandbox_of_its_own_work_in_a_session() {
    let Some(root) = root("works-inside") else {
        return;
    };
    // the entry of the session listens at this port, and Codex starts its own sandbox much like this one
    let script = r#"set -e
git init --quiet repository
git -C repository -c user.name=a -c user.email=a@b commit --quiet --allow-empty --message committed
git -C repository log --format=%s
exec 3<>/dev/tcp/127.0.0.1/8124
echo connected
bwrap --unshare-all --ro-bind / / --dev /dev --proc /proc git -C repository log --format='%s, read in a sandbox'"#;
    let (ended, output) = run("works-inside", &root, &session(&root, script));

    assert_eq!(ended.exit, Exit::Code(0), "{output}");
    assert_eq!(
        output,
        "committed\nconnected\ncommitted, read in a sandbox\n"
    );
}

#[test]
fn a_process_left_in_the_background_is_dead_before_the_session_is_read_back() {
    let Some(root) = root("background") else {
        return;
    };
    let script = "setsid nohup sh -c 'trap \"\" TERM HUP; sleep 1; echo late > /factory/work/late' >/dev/null 2>&1 &
echo started";
    let mut isolated = sandbox::start(&session(&root, script)).unwrap();
    let namespace = isolated.namespace();
    let mut output = String::new();
    isolated
        .take_stdout()
        .unwrap()
        .read_to_string(&mut output)
        .unwrap();
    let ended = isolated.wait().unwrap();
    let alive_after_wait = alive(namespace);
    thread::sleep(Duration::from_secs(2));
    record(
        "background",
        script,
        &format!(
            "{output}[{ended:?}]\nprocesses of pid namespace {namespace} after the wait: {alive_after_wait}\nlate file two seconds later: {}",
            root.path("work/late").exists()
        ),
    );

    assert_eq!(output, "started\n");
    assert_eq!(ended.exit, Exit::Code(0));
    assert!(!alive_after_wait);
    assert!(!root.path("work/late").exists());
}

#[test]
fn a_piped_session_whose_background_holds_its_output_ends_whole_and_closes_both_pipes() {
    let Some(root) = root("piped") else {
        return;
    };
    let script =
        "setsid nohup sh -c 'trap \"\" TERM HUP; sleep 30; echo late > /factory/work/late' &
echo out; echo err >&2";
    let mut isolated = sandbox::start_piped(&session(&root, script)).unwrap();
    let namespace = isolated.namespace();
    let mut stdout = isolated.take_stdout().unwrap();
    let mut stderr = isolated.take_stderr().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let ended = loop {
        if let Some(ended) = isolated.try_wait().unwrap() {
            break ended;
        }
        assert!(Instant::now() < deadline, "the session did not end");
        thread::sleep(Duration::from_millis(50));
    };
    let alive_after_wait = alive(namespace);
    let (mut output, mut errors) = (String::new(), String::new());
    stdout.read_to_string(&mut output).unwrap();
    stderr.read_to_string(&mut errors).unwrap();
    record(
        "piped",
        script,
        &format!(
            "{output}{errors}[{ended:?}]\nprocesses of pid namespace {namespace} after the wait: {alive_after_wait}"
        ),
    );

    assert_eq!((output.as_str(), errors.as_str()), ("out\n", "err\n"));
    assert_eq!(ended.exit, Exit::Code(0));
    assert!(!alive_after_wait);
    assert!(!root.path("work/late").exists());
}

#[test]
fn a_forced_end_is_confirmed_also_where_nothing_reaps_the_orphans_of_the_machine() {
    if std::env::var_os("FACTORY_TEST_ORPHANS").is_none() {
        // this test once more, in a process that takes the orphans of its executions and reaps none
        let name = "a_forced_end_is_confirmed_also_where_nothing_reaps_the_orphans_of_the_machine";
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name])
            .env("FACTORY_TEST_ORPHANS", "")
            .output()
            .unwrap();
        let told = String::from_utf8_lossy(&child.stdout);
        assert!(told.contains("test result: ok. 1 passed"), "{told}");
        return;
    }
    let Some(root) = root("orphans") else {
        return;
    };
    rustix::process::set_child_subreaper(Some(rustix::process::getpid())).unwrap();
    let mut isolated = sandbox::start(&session(&root, "sleep 60")).unwrap();
    isolated.kill().unwrap();
    assert_eq!(isolated.wait().unwrap().exit, Exit::Signal(9));
}

#[test]
fn a_session_that_just_started_ends_with_the_program_that_started_it() {
    if let Some(place) = std::env::var_os("FACTORY_TEST_ENDS") {
        // the program that starts the session, which ends before bubblewrap has bound the sandbox to it
        let root = Root(place.into());
        let script = "sleep 2; touch /factory/work/outlived";
        let _isolated = sandbox::start(&session(&root, script)).unwrap();
        thread::sleep(Duration::from_millis(1));
        std::process::exit(10);
    }
    let Some(root) = root("just-started") else {
        return;
    };
    let name = "a_session_that_just_started_ends_with_the_program_that_started_it";
    // with no pipe, which a session that runs on would hold open
    let program = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name])
        .env("FACTORY_TEST_ENDS", &root.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(program.code(), Some(10));
    thread::sleep(Duration::from_secs(3));
    assert!(!root.path("work/outlived").exists(), "it ran to its end");
}

#[test]
fn losing_the_mediator_ends_the_session() {
    let Some(root) = root("mediator-lost") else {
        return;
    };
    let mut isolated = sandbox::start(&session(&root, "echo running; sleep 60")).unwrap();
    let namespace = isolated.namespace();
    let mut stdout = isolated.take_stdout().unwrap();
    let mut first = [0u8; 8];
    stdout.read_exact(&mut first).unwrap();
    let mediator = isolated.mediator_id().unwrap();
    let started = Instant::now();
    assert!(
        Command::new("kill")
            .args(["-KILL", &mediator.to_string()])
            .status()
            .unwrap()
            .success()
    );

    let ended = isolated.wait().unwrap();
    let elapsed = started.elapsed();
    record(
        "mediator-lost",
        &format!("kill -KILL {mediator}"),
        &format!(
            "[{ended:?}] after {elapsed:?}; processes left: {}",
            alive(namespace)
        ),
    );

    assert_eq!(ended.lost, Some(Role::Mediator));
    assert_eq!(ended.exit, Exit::Signal(9));
    assert!(elapsed < Duration::from_secs(10));
    assert!(!alive(namespace));
}

#[test]
fn a_mediator_that_is_not_ready_starts_no_session_and_says_so_by_its_type() {
    let Some(root) = root("mediator-not-ready") else {
        return;
    };
    let mut execution = session(&root, "touch /factory/work/ran");
    // a mediator that ends before it takes a connection
    execution.mediation.as_mut().unwrap().roles = "/usr/bin/false".into();
    let error = sandbox::start(&execution).err().unwrap();
    assert_eq!(sandbox::not_ready(&error), Some(Role::Mediator), "{error}");
    assert!(sandbox::not_ready(&std::io::Error::other(error.to_string())).is_none());
    assert!(!root.path("work/ran").exists());
}

#[test]
fn a_session_runs_where_the_socket_of_its_mediator_has_a_path_that_is_not_utf_8() {
    use std::os::unix::ffi::OsStrExt;
    let Some(root) = root("mediator-not-utf-8") else {
        return;
    };
    let mut execution = session(&root, "true");
    let runtime = root.0.join(OsStr::from_bytes(b"run-\xe9"));
    execution.mediation.as_mut().unwrap().runtime = runtime;
    let (ended, output) = run("mediator-not-utf-8", &root, &execution);
    assert_eq!(ended.exit, Exit::Code(0), "{output}");
}

#[test]
fn a_session_cannot_start_when_a_grant_is_missing() {
    let Some(root) = root("missing-grant") else {
        return;
    };
    let mut execution = session(&root, "true");
    execution
        .grants
        .push(Grant::read_only(root.path("absent"), "/factory/absent"));
    assert!(sandbox::start(&execution).is_err());
    let mut execution = session(&root, "true");
    execution
        .environment
        .push(("HTTPS_PROXY".into(), "http://elsewhere".into()));
    assert!(sandbox::start(&execution).is_err());
}

#[test]
fn an_empty_execution_ends_with_its_program_and_one_bubblewrap_gives_up_tells_why() {
    let Some(_root) = root("empty") else {
        return;
    };
    // what the readiness check starts: no grant, no home and no mediator
    let mut execution = Execution {
        program: "/usr/bin/true".into(),
        ..Execution::default()
    };
    let ran = sandbox::run(&execution, SILENCE).unwrap();
    let told = String::from_utf8_lossy(&ran.stderr);
    assert_eq!(ran.ended.exit, Exit::Code(0), "{told}");

    // a name bubblewrap cannot set, at which it ends before it makes a namespace
    execution.environment.push(("A=B".into(), String::new()));
    let error = sandbox::run(&execution, SILENCE).err().unwrap().to_string();
    assert!(
        error.starts_with(
            "bubblewrap did not start the execution (exit status: 1): bwrap: setenv failed"
        ),
        "{error}"
    );
}

#[test]
fn an_execution_that_runs_past_its_limit_is_ended_by_force_with_all_its_processes() {
    let Some(root) = root("limit") else {
        return;
    };
    // no process of it holds an output, and one is no child of the program
    let script = "readlink /proc/self/ns/pid > /factory/work/namespace
exec > /dev/null 2>&1
setsid --fork sleep 600
sleep 600";
    let execution = Execution {
        mediation: None,
        ..session(&root, script)
    };
    let ran = sandbox::run(&execution, Duration::from_secs(1));
    let error = ran.err().unwrap();
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    assert_eq!(
        error.to_string(),
        "/usr/bin/bash ran for 1 s and was ended by force"
    );
    let namespace = fs::read_to_string(root.path("work/namespace")).unwrap();
    let namespace = namespace.trim().trim_matches(|c: char| !c.is_ascii_digit());
    assert!(!alive(namespace.parse().unwrap()), "a process runs on");
}

#[test]
fn an_execution_that_writes_past_the_cap_of_an_output_is_ended_by_force() {
    let Some(root) = root("output-cap") else {
        return;
    };
    let writes = |bytes: u32, then: &str| {
        let script = format!("head --bytes={bytes} /dev/zero {then}");
        let execution = Execution {
            mediation: None,
            ..session(&root, &script)
        };
        sandbox::run(&execution, Duration::from_secs(20))
    };
    for output in ["", ">&2"] {
        let ran = writes(50_000_000, output).unwrap();
        assert_eq!(ran.ended.exit, Exit::Code(0));
        assert_eq!(ran.stdout.len() + ran.stderr.len(), 50_000_000);

        let ran = writes(50_000_001, &format!("{output}; sleep 600"));
        assert_eq!(
            ran.err().unwrap().to_string(),
            "/usr/bin/bash wrote an output over the limit of 50000000 bytes and was ended by force"
        );
    }
}

#[test]
fn a_session_whose_program_is_missing_ends_with_127_also_where_nobody_reads_why() {
    let Some(root) = root("missing-program") else {
        return;
    };
    let mut execution = session(&root, "");
    execution.program = "/nowhere".into();
    let mut isolated = sandbox::start_piped(&execution).unwrap();
    drop(isolated.take_stderr());
    assert_eq!(isolated.wait().unwrap().exit, Exit::Code(127));
}

#[test]
fn a_host_the_session_refuses_is_refused_by_the_mediator_before_any_lookup() {
    let Some(root) = root("refused-host") else {
        return;
    };
    let mut execution = session(
        &root,
        "curl -sS -o /dev/null -w '%{http_code}\\n' https://refresh.invalid/ 2>&1; echo \"exit $?\"",
    );
    if let Some(mediation) = execution.mediation.as_mut() {
        mediation.refused = vec!["refresh.invalid".into()];
    }
    let (_, output) = run("refused-host", &root, &execution);

    assert!(output.contains("403"), "{output}");
    let log = root.mediator_log();
    assert!(
        log.contains(
            "refused CONNECT refresh.invalid:443: refresh.invalid is refused for this session"
        ),
        "{log}"
    );
}

#[test]
fn a_mediator_that_cannot_write_its_log_answers_the_session() {
    let Some(root) = root("mediator-full-log") else {
        return;
    };
    fs::create_dir(root.path("run")).unwrap();
    symlink("/dev/full", root.path("run").join(MEDIATOR_LOG)).unwrap();
    let ask = "curl -sS https://refresh.invalid/; curl -sS http://refresh.invalid/";
    let mut execution = session(&root, ask);
    execution.mediation.as_mut().unwrap().refused = vec!["refresh.invalid".into()];
    let ran = sandbox::run(&execution, SILENCE).unwrap();
    let output = String::from_utf8_lossy(&[ran.stdout, ran.stderr].concat()).into_owned();
    assert!(output.contains("403"), "{output}");
    assert!(output.contains("speaks HTTP CONNECT only"), "{output}");
}

#[test]
fn a_connection_that_gets_no_thread_is_lost_alone_in_the_mediator_and_in_the_relay() {
    let Some(root) = root("no-thread") else {
        return;
    };
    // it runs each line of its input and then asks for an address that the mediator refuses with 405; of a connection
    // that is closed with no answer `curl` says 000
    let script = r#"while read -r line; do
    eval "$line"
    curl -s -o /dev/null -w '%{http_code}\n' http://refresh.invalid/
done"#;
    let mut isolated = sandbox::start(&session(&root, script)).unwrap();
    let mut input = isolated.take_stdin().unwrap();
    let mut output = BufReader::new(isolated.take_stdout().unwrap());
    let mut answer_after = |line: &str| {
        let _ = writeln!(input, "{line}");
        let mut answer = String::new();
        output.read_line(&mut answer).unwrap();
        answer
    };
    let mediator = Pid::from_raw(isolated.mediator_id().unwrap() as i32);
    let own = getrlimit(Resource::Nproc);
    // the system gives the mediator one more thread only while its user has fewer than `current`
    let mut answer_within = |current| {
        prlimit(mediator, Resource::Nproc, Rlimit { current, ..own }).unwrap();
        answer_after(":")
    };
    assert_eq!(answer_within(own.current), "405\n");
    assert_eq!(answer_within(Some(1)), "000\n");
    assert_eq!(answer_within(own.current), "405\n");
    // the relay is the parent of the program of the session
    let limit = "prlimit --pid $PPID --nproc=1:";
    assert_eq!(answer_after(limit), "000\n");
    let lift = "prlimit --pid $PPID --nproc=$(ulimit -Su):";
    assert_eq!(answer_after(lift), "405\n");

    drop(input);
    let ended = isolated.wait().unwrap();
    assert_eq!((ended.exit, ended.lost), (Exit::Code(0), None));
}

#[test]
fn a_mediator_that_may_open_no_more_files_takes_the_next_connection_once_it_may() {
    let Some(root) = root("no-file") else {
        return;
    };
    let script = r#"while read -r line; do
    curl -s -o /dev/null -w '%{http_code}\n' http://refresh.invalid/
done"#;
    let mut isolated = sandbox::start(&session(&root, script)).unwrap();
    let mut input = isolated.take_stdin().unwrap();
    let mut output = BufReader::new(isolated.take_stdout().unwrap());
    let mut answer = || {
        let _ = writeln!(input);
        let mut answer = String::new();
        output.read_line(&mut answer).unwrap();
        answer
    };
    assert_eq!(answer(), "405\n");
    let mediator = Pid::from_raw(isolated.mediator_id().unwrap() as i32);
    let own = getrlimit(Resource::Nofile);
    // its three streams and its socket: the connection it waits for already has its number, and no other gets one
    let current = Some(4);
    prlimit(mediator, Resource::Nofile, Rlimit { current, ..own }).unwrap();
    assert_eq!(answer(), "405\n");
    thread::sleep(Duration::from_millis(500));
    prlimit(mediator, Resource::Nofile, own).unwrap();
    assert_eq!(answer(), "405\n");

    drop(input);
    let ended = isolated.wait().unwrap();
    assert_eq!((ended.exit, ended.lost), (Exit::Code(0), None));
    let refusals = root.mediator_log().matches("Too many open files").count();
    assert!((1..20).contains(&refusals), "{refusals} lines");
}

#[test]
fn a_mirror_and_a_push_reach_the_hosting_through_the_mediator_alone_and_tell_a_refusal() {
    let Some(root) = root("hosting-git") else {
        return;
    };
    let git = |arguments: &[&str]| {
        let mut git = Command::new("git");
        git.args(arguments).current_dir(root.path("work")).envs([
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_AUTHOR_NAME", "test"),
            ("GIT_AUTHOR_EMAIL", "test@localhost"),
            ("GIT_COMMITTER_NAME", "test"),
            ("GIT_COMMITTER_EMAIL", "test@localhost"),
        ]);
        let ran = sandbox::run_unisolated(&mut git).unwrap();
        let told = String::from_utf8_lossy(&ran.stderr);
        assert!(ran.status.success(), "{told}");
        String::from_utf8(ran.stdout).unwrap().trim().to_string()
    };
    // the mediator refuses the host before any lookup, so nothing leaves the machine
    let remote = "https://git.invalid/owner/api.git";
    let mediation = || Mediation {
        roles: ROLES.into(),
        runtime: root.path("run"),
        refused: vec!["git.invalid".into()],
    };
    let refresh = |mirror: &str| {
        let token = || Ok("token".to_string());
        repositories::mirror(&root.path(mirror), remote, token, mediation(), SILENCE).unwrap()
    };
    let refused = || {
        let log = root.mediator_log();
        log.matches("refused CONNECT git.invalid:443").count()
    };

    let making = refresh("new.git");
    assert!(matches!(making, Fetched::Failed(_)), "{making:?}");
    assert_eq!(refused(), 1);
    let left = fs::read_dir(root.path("new.git")).unwrap().count();
    assert_eq!(left, 0, "a making that failed left a mirror behind");

    // a repository that is a mirror with a remote, and holds the commit to push
    git(&["init", "--quiet", "--bare"]);
    let tree = git(&["hash-object", "-w", "-t", "tree", "/dev/null"]);
    let commit = git(&["commit-tree", &tree, "-m", "base"]);
    git(&["remote", "add", "--mirror=fetch", "origin", remote]);
    let refreshed = refresh("work");
    assert!(matches!(refreshed, Fetched::Failed(_)), "{refreshed:?}");
    assert_eq!(refused(), 2);

    let push = Push {
        verification: &root.path("work"),
        commit: &commit,
        remote,
        branch: "factory/main/w1",
        token: "token",
        mediation: mediation(),
        limit: SILENCE,
    };
    let pushed = push.run().unwrap();
    assert!(matches!(pushed, Pushed::Failed(_)), "{pushed:?}");
    assert_eq!(refused(), 3);

    // a repository that a loss of power left with nothing in a file that Git does not sync holds the commit too
    let emptied = root.path("emptied.git");
    git(&["init", "--quiet", "--bare", "../emptied.git"]);
    git(&[
        "push",
        "--quiet",
        "../emptied.git",
        &format!("{commit}:refs/heads/handed"),
    ]);
    fs::write(emptied.join("HEAD"), "").unwrap();
    let from_emptied = Push {
        verification: &emptied,
        mediation: mediation(),
        ..push
    };
    let pushed = from_emptied.run().unwrap();
    assert!(matches!(pushed, Pushed::Failed(_)), "{pushed:?}");
    assert_eq!(refused(), 4);

    // a refusal is no failure for a while: in this repository as the remote the branch holds a commit of somebody else,
    // and Git repeats the name of a remote that is not there, here what the hosting says of a repository that is gone
    let theirs = git(&["commit-tree", &tree, "-m", "theirs"]);
    git(&["update-ref", "refs/heads/factory/main/w1", &theirs]);
    let gone = "/factory/Repository not found";
    for remote in ["/factory/verification", gone] {
        let push = Push {
            remote,
            mediation: mediation(),
            ..push
        };
        let pushed = push.run().unwrap();
        // a push with force would be refused here too, but only because this remote is read-only
        let refused = |told: &str| remote == gone || told.contains("(non-fast-forward)");
        assert!(
            matches!(&pushed, Pushed::Rejected(told) if refused(told)),
            "{pushed:?}"
        );
    }
    // a commit that is not on the machine is told apart, and it asks no remote
    let lost = "1".repeat(40);
    let of_lost = Push {
        verification: &emptied,
        commit: &lost,
        mediation: mediation(),
        ..push
    };
    let told = format!("the verified commit {lost} is not on this machine");
    assert_eq!(of_lost.run().unwrap(), Pushed::Lost(told));
    assert_eq!(refused(), 4);
    git(&["remote", "set-url", "origin", gone]);
    let refreshed = refresh("work");
    assert!(matches!(refreshed, Fetched::Rejected(_)), "{refreshed:?}");

    // a hosting that never answers, in the place of the ssh of the execution
    let silent = "ssh://git.invalid/owner/api.git";
    let roles = roles(&root, "GIT_SSH_COMMAND='sleep 600;' exec \"$@\"");
    let mediation = || Mediation {
        roles: roles.clone(),
        ..mediation()
    };
    let limit = Duration::from_secs(1);
    let push = Push {
        remote: silent,
        mediation: mediation(),
        limit,
        ..push
    };
    git(&["remote", "set-url", "origin", silent]);
    let token = || Ok("token".to_string());
    let refreshed = repositories::mirror(&root.path("work"), silent, token, mediation(), limit);
    for error in [push.run().unwrap_err(), refreshed.unwrap_err()] {
        assert_eq!(error.kind(), ErrorKind::TimedOut, "{error}");
    }
}

#[test]
fn one_push_of_a_parent_brings_the_commits_of_its_collected_child_works_to_the_hosting() {
    let Some(root) = root("collected-push") else {
        return;
    };
    // a hosting inside the execution, which has to hold the commits of every work behind the push
    let roles = roles(
        &root,
        r#"git init --quiet --bare /tmp/api
"$@"
pushed=$(git -C /tmp/api log --format=%s factory/main/w1)
[ "$pushed" = "$(printf 'of w3\nof w2\nof w1')" ]"#,
    );
    let git = |work: &str, arguments: &[&str]| {
        let mut git = Command::new("git");
        git.args(arguments).current_dir(root.path(work)).envs([
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_AUTHOR_NAME", "test"),
            ("GIT_AUTHOR_EMAIL", "test@localhost"),
            ("GIT_COMMITTER_NAME", "test"),
            ("GIT_COMMITTER_EMAIL", "test@localhost"),
        ]);
        let ran = sandbox::run_unisolated(&mut git).unwrap();
        let told = String::from_utf8_lossy(&ran.stderr);
        assert!(ran.status.success(), "{told}");
        String::from_utf8(ran.stdout).unwrap().trim().to_string()
    };
    for work in ["w1", "w2", "w3"] {
        fs::create_dir(root.path(work)).unwrap();
        git(work, &["init", "--quiet", "--bare"]);
    }
    let bring = |from: &str, to: &str, commit: &str| {
        let branch = format!("factory/main/{to}");
        repositories::bring(&root.path(from), &root.path(to), &branch, commit, SILENCE).unwrap();
    };
    let tree = git("w1", &["hash-object", "-w", "-t", "tree", "/dev/null"]);
    let mut commit = git("w1", &["commit-tree", &tree, "-m", "of w1"]);
    for child in ["w2", "w3"] {
        // each starts at the commit of the parent and gives it its own, and then its files go
        bring("w1", child, &commit);
        let message = format!("of {child}");
        commit = git(
            child,
            &["commit-tree", &tree, "-p", &commit, "-m", &message],
        );
        bring(child, "w1", &commit);
        fs::remove_dir_all(root.path(child)).unwrap();
    }

    let push = Push {
        verification: &root.path("w1"),
        commit: &commit,
        remote: "/tmp/api",
        branch: "factory/main/w1",
        token: "token",
        mediation: Mediation {
            roles,
            runtime: root.path("run"),
            refused: Vec::new(),
        },
        limit: SILENCE,
    };
    let pushed = push.run().unwrap();
    assert!(matches!(pushed, Pushed::Done), "{pushed:?}");
}

#[test]
fn a_mirror_is_made_whole_or_not_at_all_and_a_refresh_brings_what_changed_since() {
    let Some(root) = root("making") else {
        return;
    };
    // a hosting inside the execution; its ssh kills the Git that asks it for the branches, when the configuration names
    // the hosting and no branch yet. Once a mirror is there, the hosting has moved its base and deleted its branch
    // `gone`
    let roles = roles(
        &root,
        r#"git init --quiet --initial-branch=main /tmp/api
commit='git -C /tmp/api -c user.name=test -c user.email=test@localhost commit --quiet --allow-empty -m'
$commit base
if [ -e HEAD ]; then $commit moved; else git -C /tmp/api branch gone; fi
GIT_SSH_COMMAND='kill -KILL $PPID;' exec "$@""#,
    );
    let mirror = root.path("api.git");
    let make = |remote: &str| make(&root, &roles, remote);

    let killed = make("ssh://git.invalid/owner/api.git");
    assert!(matches!(killed, Fetched::Failed(_)), "{killed:?}");
    let left = fs::read_dir(&mirror).unwrap().count();
    assert_eq!(left, 0, "a making ended by force passes for a mirror");
    let heads =
        || ["main", "gone"].map(|of| repositories::base_head(&mirror, of, SILENCE).unwrap());
    assert_eq!(make("/tmp/api"), Fetched::Done);
    let [made, gone] = heads();
    assert!(made.is_some() && gone == made);

    // what a refresh ended by force leaves holds no later one, and is no reason to make the mirror anew
    let unfinished = "objects/pack/tmp_pack_left";
    for left in [
        "refs/heads/main.lock",
        "HEAD.lock",
        "packed-refs.lock",
        "packed-refs.new",
        unfinished,
    ] {
        fs::write(mirror.join(left), "").unwrap();
    }
    assert_eq!(make("/tmp/api"), Fetched::Done);
    let [moved, gone] = heads();
    assert!(
        moved.is_some() && moved != made,
        "a refresh brought nothing"
    );
    assert_eq!(gone, None, "a refresh left a branch that is deleted");
    let kept = mirror.join(unfinished).exists();
    assert!(kept, "a whole mirror was made anew");
}

#[test]
fn a_mirror_that_a_loss_of_power_emptied_is_made_anew_at_the_next_refresh() {
    let Some(root) = root("emptied") else {
        return;
    };
    // a hosting that has one more commit once a mirror is there, and a branch named like a file that Git left unfinished
    let roles = roles(
        &root,
        r#"git init --quiet --initial-branch=main /tmp/api
cd /tmp/api
for content in base $([ ! -e "$OLDPWD/HEAD" ] || date +%N); do
    echo "$content" > notes.md
    git add notes.md
    git -c user.name=test -c user.email=test@localhost commit --quiet -m "$content"
done
git branch tmp_fix
cd "$OLDPWD"
exec "$@""#,
    );
    let refresh = || make(&root, &roles, "/tmp/api");
    let shell = |command: &str| {
        let mut shell = Command::new("sh");
        shell
            .args(["-ec", command])
            .current_dir(root.path("api.git"))
            .envs([
                ("GIT_CONFIG_NOSYSTEM", "1"),
                ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ]);
        let ran = sandbox::run_unisolated(&mut shell).unwrap();
        let told = String::from_utf8_lossy(&ran.stderr);
        assert!(ran.status.success(), "{command}: {told}");
    };
    assert_eq!(refresh(), Fetched::Done);
    for emptied in [
        "HEAD",
        "config",
        "refs/heads/main",
        "refs/heads/tmp_fix",
        // a refresh does not notice that one of these is empty
        "objects/$(git rev-parse main:notes.md | sed 's,^..,&/,')",
        "objects/$(git rev-parse main^{tree} | sed 's,^..,&/,')",
        "$(find objects -type f)",
    ] {
        // Git syncs neither the reference nor the objects of a commit that a refresh brings
        assert_eq!(refresh(), Fetched::Done);
        shell(&format!("chmod u+w {emptied}; truncate --size 0 {emptied}"));
        assert_eq!(refresh(), Fetched::Done, "{emptied}");
        shell("git fsck; git config --get remote.origin.url");
    }
}
