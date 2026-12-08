mod operation;
mod session;

use std::fs::{self, File};
use std::io::{self, BufReader};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use contracts::{
    Failure, Hello, MachineGreeting, Order, SessionReport, read_message, write_message,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");
// the status of an end the executor could not confirm, which its service never restarts
const UNCONFIRMED: u8 = 10;

pub struct Options {
    pub channel: PathBuf,
    pub state: PathBuf,
    pub origins: Option<PathBuf>,
    pub harness: Option<PathBuf>,
    pub scenes: Option<PathBuf>,
    // the stand-in harness of the tests may shorten the silence limit; no real harness can
    pub stand_in_silence: Duration,
    pub claude_code: Option<PathBuf>,
    pub codex: Option<PathBuf>,
    pub opencode: Option<PathBuf>,
    pub antigravity: Option<PathBuf>,
    pub owner_home: Option<PathBuf>,
    // each a name and an exact version, in the order of PATH
    pub toolchains: Vec<(String, String)>,
    pub roles: PathBuf,
    pub hosting_credential: PathBuf,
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
        // shortcut: one list for every work, as `node@22.23.5 rust@1.100.0`; the data of a project names its toolchains and a work records them, built with the specification.
        let toolchains = std::env::var("FACTORY_TOOLCHAINS")
            .unwrap_or_default()
            .split_whitespace()
            .map(|toolchain| {
                let plain = |word: &str| {
                    !word.is_empty()
                        && !word.starts_with('.')
                        && word
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
                };
                match toolchain.split_once('@') {
                    Some((name, version)) if plain(name) && plain(version) => {
                        Ok((name.to_string(), version.to_string()))
                    }
                    _ => Err(format!(
                        "FACTORY_TOOLCHAINS names `{toolchain}`, which is no name@version"
                    )),
                }
            })
            .collect::<Result<_, _>>()?;
        Ok(Options {
            channel: contracts::executor_channel_path()?,
            state: state.join(directory),
            origins: path("FACTORY_ORIGINS").map(PathBuf::from),
            harness: path("FACTORY_STAND_IN_HARNESS").map(PathBuf::from),
            scenes: path("STAND_IN_SCENES").map(PathBuf::from),
            stand_in_silence: match std::env::var("FACTORY_STAND_IN_SILENCE_SECONDS") {
                Ok(seconds) => Duration::from_secs(seconds.parse().map_err(|_| {
                    format!("FACTORY_STAND_IN_SILENCE_SECONDS is `{seconds}`, which is no number of seconds")
                })?),
                Err(_) => sessions::SILENCE,
            },
            claude_code: path("FACTORY_CLAUDE_CODE").map(PathBuf::from),
            codex: path("FACTORY_CODEX").map(PathBuf::from),
            opencode: path("FACTORY_OPENCODE").map(PathBuf::from),
            antigravity: path("FACTORY_ANTIGRAVITY").map(PathBuf::from),
            owner_home: path("HOME").map(PathBuf::from),
            toolchains,
            roles: std::env::current_exe().map_err(|error| error.to_string())?,
            hosting_credential: contracts::hosting_credential_path(operation::HOST)?,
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
    let listener = contracts::bind_private(&options.channel).map_err(|error| error.to_string())?;
    for stream in listener.incoming() {
        match stream.and_then(|stream| serve(&options, stream)) {
            Ok(Served::Resolved) => {}
            Ok(Served::Unresolved) => {
                eprintln!(
                    "factory-executor: an execution could not be confirmed as ended; the executor takes no more work"
                );
                return Ok(ExitCode::from(UNCONFIRMED));
            }
            Err(error) => {
                eprintln!("factory-executor: a connection of the engine failed: {error}")
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

enum Served {
    Resolved,
    Unresolved,
}

fn serve(options: &Options, stream: UnixStream) -> io::Result<Served> {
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
        return Ok(Served::Resolved);
    };
    write_message(
        &mut writer,
        &MachineGreeting::Welcome {
            executor_version: VERSION.into(),
            protocol,
        },
    )?;
    let report = match read_message::<Order>(&mut reader) {
        Ok(Order::RunSession(order)) => {
            session::run(options, &order, &session::EngineWatch::start(&writer)?)
        }
        Ok(Order::PushBranch(order)) => {
            let report = operation::push(options, &order);
            write_message(&mut writer, &report)?;
            return Ok(match report {
                contracts::PushReport::Refused { failure }
                    if failure.code == session::UNRESOLVED =>
                {
                    Served::Unresolved
                }
                _ => Served::Resolved,
            });
        }
        Ok(Order::EndWork(order)) => {
            write_message(&mut writer, &operation::end(options, &order))?;
            return Ok(Served::Resolved);
        }
        Err(error) => SessionReport::Refused {
            failure: Failure {
                code: "invalid-order".into(),
                description: error.to_string(),
                retry_safe: true,
                problems: Vec::new(),
            },
        },
    };
    write_message(&mut writer, &report)?;
    Ok(match report {
        SessionReport::Refused { failure } if failure.code == session::UNRESOLVED => {
            Served::Unresolved
        }
        _ => Served::Resolved,
    })
}
