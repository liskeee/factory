mod locks;
mod operation;
mod programs;
mod session;

use std::fs::{self, File};
use std::io::{self, BufReader};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use contracts::{
    Failure, Hello, MachineGreeting, Order, PrepareReport, PushReport, SessionReport,
    UNRESOLVED_EXECUTION, read_message, write_message,
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
// the status of an end the executor could not confirm, which its service never restarts
const UNCONFIRMED: u8 = 10;

pub struct Options {
    pub channel: PathBuf,
    pub control: PathBuf,
    pub state: PathBuf,
    pub harness: Option<PathBuf>,
    pub scenes: Option<PathBuf>,
    // the stand-in harness of the tests may shorten the silence limit; no real harness can
    pub stand_in_silence: Duration,
    pub owner_home: Option<PathBuf>,
    pub roles: PathBuf,
}

impl Options {
    fn from_env() -> Result<Options, String> {
        let state = match std::env::var_os("XDG_STATE_HOME").filter(|value| !value.is_empty()) {
            Some(state) => PathBuf::from(state),
            None => PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?)
                .join(".local/state"),
        };
        let directory = match std::env::var("FACTORY_INSTANCE") {
            Ok(instance) if !instance.is_empty() => format!("factory-{instance}"),
            _ => "factory".to_string(),
        };
        let path = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
        Ok(Options {
            channel: contracts::executor_channel_path()?,
            control: contracts::executor_control_channel_path()?,
            state: state.join(directory),
            harness: path("FACTORY_STAND_IN_HARNESS").map(PathBuf::from),
            scenes: path("STAND_IN_SCENES").map(PathBuf::from),
            stand_in_silence: match std::env::var("FACTORY_STAND_IN_SILENCE_SECONDS") {
                Ok(seconds) => Duration::from_secs(seconds.parse().map_err(|_| {
                    format!("FACTORY_STAND_IN_SILENCE_SECONDS is `{seconds}`, which is no number of seconds")
                })?),
                Err(_) => sessions::SILENCE,
            },
            owner_home: path("HOME").map(PathBuf::from),
            roles: std::env::current_exe().map_err(|error| error.to_string())?,
        })
    }
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().collect();
    if let Some(code) = sandbox::run_role(&arguments) {
        return code;
    }
    match run() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("factory-executor: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode, String> {
    let options = Options::from_env()?;
    fs::create_dir_all(&options.state).map_err(|error| error.to_string())?;
    let lock =
        File::create(options.state.join("executor.lock")).map_err(|error| error.to_string())?;
    lock.try_lock().map_err(|_| {
        format!(
            "another executor owns the state at {}",
            options.state.display()
        )
    })?;
    let control = contracts::bind_private(&options.control).map_err(|error| error.to_string())?;
    let state = options.state.clone();
    // the control channel answers at once, also while a session holds the engine's channel
    std::thread::spawn(move || {
        for stream in control.incoming() {
            if let Err(error) = stream.and_then(|stream| programs::serve(&state, stream)) {
                eprintln!("factory-executor: a connection of the control channel failed: {error}");
            }
        }
    });
    let listener = contracts::bind_private(&options.channel).map_err(|error| error.to_string())?;
    let options = Arc::new(options);
    let (orders, taken) = mpsc::channel();
    let receiving = Arc::clone(&options);
    // each connection is received on a thread of its own, and the orders are carried out here one at a time
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let (options, orders) = (Arc::clone(&receiving), orders.clone());
            std::thread::spawn(
                move || match stream.and_then(|stream| receive(&options, stream)) {
                    Ok(Some(order)) => {
                        let _ = orders.send(order);
                    }
                    Ok(None) => {}
                    Err(error) => failed_connection(&error),
                },
            );
        }
    });
    for (order, writer) in taken {
        match carry_out(&options, order, writer) {
            Ok(Served::Resolved) => {}
            Ok(Served::Unresolved) => {
                eprintln!(
                    "factory-executor: an execution could not be confirmed as ended; the executor takes no more work"
                );
                return Ok(ExitCode::from(UNCONFIRMED));
            }
            Err(error) => failed_connection(&error),
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn failed_connection(error: &io::Error) {
    eprintln!("factory-executor: a connection of the engine failed: {error}");
}

enum Served {
    Resolved,
    Unresolved,
}

// The order of a welcomed engine, or none where the connection is already answered.
fn receive(options: &Options, stream: UnixStream) -> io::Result<Option<(Order, UnixStream)>> {
    contracts::verify_peer(&stream)?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;
    let hello: Hello =
        read_message(&mut reader).map_err(|error| io::Error::other(error.to_string()))?;
    let Some(protocol) = contracts::machine_protocol().select(&hello.protocol) else {
        let refusal = Failure {
            code: "protocol-incompatible".into(),
            description: format!(
                "factory-executor {VERSION} speaks machine protocol {}..{}, {} {} asked for {}..{}",
                contracts::MACHINE_PROTOCOL_MIN,
                contracts::MACHINE_PROTOCOL_MAX,
                hello.component,
                hello.version,
                hello.protocol.min,
                hello.protocol.max
            ),
            retry_safe: true,
            problems: Vec::new(),
        };
        write_message(&mut writer, &MachineGreeting::Refused(refusal))?;
        return Ok(None);
    };
    write_message(
        &mut writer,
        &MachineGreeting::Welcome {
            executor_version: VERSION.into(),
            protocol,
        },
    )?;
    match read_message::<Order>(&mut reader) {
        Ok(Order::ReadUnfinished(order)) => {
            write_message(&mut writer, &operation::unfinished(options, &order))?;
            Ok(None)
        }
        Ok(order) => Ok(Some((order, writer))),
        Err(error) => {
            let failure = Failure {
                code: "invalid-order".into(),
                description: error.to_string(),
                retry_safe: true,
                problems: Vec::new(),
            };
            write_message(&mut writer, &SessionReport::Refused { failure })?;
            Ok(None)
        }
    }
}

fn carry_out(options: &Options, order: Order, mut writer: UnixStream) -> io::Result<Served> {
    let (written, refused) = match order {
        Order::RunSession(order) => {
            let report = session::run(options, &order, &session::EngineWatch::start(&writer)?);
            let written = write_message(&mut writer, &report);
            match report {
                SessionReport::Refused { failure } => (written, Some(failure)),
                _ => (written, None),
            }
        }
        Order::PrepareWork(order) => {
            let report = operation::prepare(options, &order);
            let written = write_message(&mut writer, &report);
            match report {
                PrepareReport::Refused { failure } => (written, Some(failure)),
                _ => (written, None),
            }
        }
        Order::PushBranch(order) => {
            let report = operation::push(options, &order);
            let written = write_message(&mut writer, &report);
            match report {
                PushReport::Refused { failure } => (written, Some(failure)),
                _ => (written, None),
            }
        }
        Order::EndWork(order) => {
            let report = operation::end(options, &order);
            (write_message(&mut writer, &report), None)
        }
        // answered as it was received
        Order::ReadUnfinished(_) => (Ok(()), None),
    };
    served(written, refused)
}

// An end that could not be confirmed counts also when its report reaches no engine: the engine
// stops a session by closing the connection, and a gone engine leaves it closed.
fn served(written: io::Result<()>, refused: Option<Failure>) -> io::Result<Served> {
    match refused {
        Some(failure) if failure.code == UNRESOLVED_EXECUTION => {
            if let Err(error) = written {
                failed_connection(&error);
            }
            Ok(Served::Unresolved)
        }
        _ => written.map(|()| Served::Resolved),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::Path;
    use std::process::Command;
    use std::thread;

    use rustix::fs::{CWD, FileType, Mode, OFlags};

    use super::*;

    // an executor on a state directory of its own, with nothing else named
    pub fn options(name: &str) -> Options {
        let state = std::env::temp_dir().join(format!("executor-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&state);
        Options {
            channel: PathBuf::new(),
            control: PathBuf::new(),
            state,
            harness: None,
            scenes: None,
            stand_in_silence: Duration::ZERO,
            owner_home: None,
            roles: PathBuf::new(),
        }
    }

    // the mirror of github:owner/api with one commit and no remote, which the executor takes as it is
    pub fn mirror(options: &Options) -> PathBuf {
        let mirror = options.state.join("mirrors/github/owner/api.git");
        fs::create_dir_all(&mirror).unwrap();
        fs::write(mirror.join("notes.md"), "base\n").unwrap();
        for arguments in [
            &["init", "--quiet", "--initial-branch=main"][..],
            &["add", "--all"],
            &["commit", "--quiet", "--message", "base"],
        ] {
            let mut git = Command::new("git");
            git.args(arguments).current_dir(&mirror).envs([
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
        }
        mirror
    }

    // Makes the next Git in the mirror stand at the configuration it reads, which is a pipe until then. The call this
    // gives waits for that Git, has another order ask for the mirror and lets Git go on. It tells whether that order
    // entered beside Git, and gives the channel on which the order says that it entered.
    pub fn hold_next_git(mirror: &Path) -> impl FnOnce() -> (bool, mpsc::Receiver<()>) {
        let (mirror, config) = (mirror.to_path_buf(), mirror.join(".git/config"));
        let content = fs::read(&config).unwrap();
        fs::remove_file(&config).unwrap();
        let mode = Mode::RUSR | Mode::WUSR;
        rustix::fs::mknodat(CWD, &config, FileType::Fifo, mode, 0).unwrap();
        move || {
            let mut writes = File::options();
            // with NONBLOCK the pipe opens only where a Git reads it
            writes
                .write(true)
                .custom_flags(OFlags::NONBLOCK.bits() as i32);
            let pipe = (0..500).find_map(|_| {
                thread::sleep(Duration::from_millis(20));
                writes.open(&config).ok()
            });
            // every later read finds the file again
            fs::remove_file(&config).unwrap();
            fs::write(&config, &content).unwrap();
            let mut pipe = pipe.expect("no Git came into the mirror");
            let (says, entered) = mpsc::channel();
            thread::spawn(move || {
                let _held = locks::lock(&mirror);
                says.send(())
            });
            let beside_git = entered.recv_timeout(Duration::from_millis(200)).is_ok();
            pipe.write_all(&content).unwrap();
            (beside_git, entered)
        }
    }

    #[test]
    fn an_end_that_could_not_be_confirmed_counts_also_when_the_engine_cannot_be_told() {
        let refused = |code: &str| {
            Some(Failure {
                code: code.into(),
                description: String::new(),
                retry_safe: false,
                problems: Vec::new(),
            })
        };
        // the engine stops a session by closing the connection of its order
        let closed = || Err(io::Error::from(io::ErrorKind::BrokenPipe));
        assert!(matches!(
            served(closed(), refused(UNRESOLVED_EXECUTION)),
            Ok(Served::Unresolved)
        ));
        assert!(matches!(
            served(Ok(()), refused(UNRESOLVED_EXECUTION)),
            Ok(Served::Unresolved)
        ));
        assert!(matches!(
            served(Ok(()), refused("executor-failed")),
            Ok(Served::Resolved)
        ));
        assert!(served(closed(), refused("executor-failed")).is_err());
        assert!(served(closed(), None).is_err());
    }
}
