// The locations of the harness programs the owner names on this machine, kept in
// `<state>/harness-programs/<harness>`, and the control channel that names and shows them.

use std::fs;
use std::io::{self, BufReader};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use crate::session::{CLAUDE_CODE, CODEX, STAND_IN};
use contracts::{
    Failure, Hello, MachineGreeting, ProtocolRange, Reply, Request, Response, read_message,
    write_message,
};

// What a location names: the program file itself, or the directory that holds the named file;
// an added harness holds the file its configuration names, which only an order carries.
enum Names {
    File,
    Holding(String),
    Added,
}

fn names(harness: &str) -> Result<Names, Failure> {
    match harness {
        CLAUDE_CODE => Ok(Names::File),
        CODEX => Ok(Names::Holding("codex".into())),
        "opencode" => Ok(Names::Holding(sessions::opencode().program)),
        "antigravity" => Ok(Names::Holding(sessions::antigravity().program)),
        STAND_IN => Err(refused(
            "unknown-harness",
            "the stand-in harness of the tests takes its program from FACTORY_STAND_IN_HARNESS",
        )),
        other if sessions::harness_name(other) => Ok(Names::Added),
        other => Err(refused(
            "unknown-harness",
            &contracts::escaped(&format!("no harness `{other}`")),
        )),
    }
}

fn refused(code: &str, description: &str) -> Failure {
    Failure {
        code: code.into(),
        description: description.into(),
        retry_safe: false,
        problems: Vec::new(),
    }
}

fn file(state: &Path, harness: &str) -> PathBuf {
    state.join("harness-programs").join(harness)
}

// The program at a location, its links resolved; `program` is the file an added harness names.
fn holds(location: &Path, names: &Names, program: Option<&str>) -> Result<PathBuf, String> {
    let shown = location.display();
    let resolved = fs::canonicalize(location).map_err(|_| format!("no program at {shown}"))?;
    let held = match (names, program) {
        (Names::File, _) => resolved.is_file(),
        (Names::Holding(file), _) => resolved.join(file).is_file(),
        (Names::Added, Some(file)) => resolved.join(file).is_file(),
        (Names::Added, None) => resolved.is_dir(),
    };
    match (held, names, program) {
        (true, ..) => Ok(resolved),
        (false, Names::File, _) => Err(format!("{shown} is no program file")),
        (false, Names::Holding(file), _) => Err(format!("{shown} holds no {file}")),
        (false, Names::Added, Some(file)) => Err(format!("{shown} holds no {file}")),
        (false, Names::Added, None) => Err(format!("{shown} is no directory")),
    }
}

pub fn name(state: &Path, harness: &str, path: &str) -> Result<(), Failure> {
    let names = names(harness)?;
    let location = Path::new(path);
    if !location.is_absolute() || path.contains(['\n', '\0']) {
        return Err(refused(
            "program-missing",
            &contracts::escaped(&format!("`{path}` is no absolute path")),
        ));
    }
    holds(location, &names, None)
        .map_err(|missing| refused("program-missing", &contracts::escaped(&missing)))?;
    let target = file(state, harness);
    let written = |error: io::Error| {
        refused(
            "state-unwritable",
            &format!("{}: {error}", target.display()),
        )
    };
    fs::create_dir_all(target.with_file_name("")).map_err(written)?;
    let draft = target.with_extension("new");
    fs::write(&draft, format!("{path}\n")).map_err(written)?;
    fs::rename(&draft, &target).map_err(written)
}

pub fn named(state: &Path, harness: &str) -> Option<String> {
    let text = fs::read_to_string(file(state, harness)).ok()?;
    Some(text.strip_suffix('\n').unwrap_or(&text).to_string())
}

// The program of a session, resolved at every start so that a harness that updates itself
// behind a link is found at its new place.
pub fn located(state: &Path, harness: &str, program: Option<&str>) -> Result<PathBuf, String> {
    let names = names(harness).map_err(|failure| failure.description)?;
    let location = named(state, harness).ok_or_else(|| {
        format!(
            "no location of the program of {harness} is named on this machine: name it with `factory harness program {harness} <path>`"
        )
    })?;
    holds(Path::new(&location), &names, program)
        .map_err(|missing| contracts::escaped(&format!("the program of {harness}: {missing}")))
}

pub fn serve(state: &Path, stream: UnixStream) -> io::Result<()> {
    contracts::verify_peer(&stream)?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;
    let invalid = |error: contracts::ChannelError| io::Error::other(error.to_string());
    let hello: Hello = read_message(&mut reader).map_err(invalid)?;
    let Some(protocol) = ProtocolRange::supported().select(&hello.protocol) else {
        let refusal = refused(
            "protocol-incompatible",
            &format!(
                "the control channel of factory-executor {} speaks protocol {}..{}, {} {} asked for {}..{}",
                crate::VERSION,
                contracts::PROTOCOL_MIN,
                contracts::PROTOCOL_MAX,
                hello.component,
                hello.version,
                hello.protocol.min,
                hello.protocol.max
            ),
        );
        return write_message(&mut writer, &MachineGreeting::Refused(refusal));
    };
    write_message(
        &mut writer,
        &MachineGreeting::Welcome {
            executor_version: crate::VERSION.into(),
            protocol,
        },
    )?;
    let response = match read_message::<Request>(&mut reader).map_err(invalid)? {
        Request::NameHarnessProgram { harness, path } => match name(state, &harness, &path) {
            Ok(()) => Response::Ok(Reply::Done),
            Err(failure) => Response::Refused(failure),
        },
        Request::ShowHarnessProgram { harness } => Response::Ok(Reply::HarnessProgram {
            program: named(state, &harness),
        }),
        _ => Response::Refused(refused(
            "wrong-channel",
            "the control channel of the executor takes only the location of a harness program",
        )),
    };
    write_message(&mut writer, &response)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("factory-programs-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("release")).unwrap();
        root
    }

    #[test]
    fn a_location_is_kept_as_named_and_its_program_found_behind_a_link() {
        let root = root("kept");
        let state = root.join("state");
        let path = root.join("current").display().to_string();
        std::os::unix::fs::symlink(root.join("release"), root.join("current")).unwrap();
        assert_eq!(
            name(&state, "codex", &path).unwrap_err().code,
            "program-missing"
        );
        fs::write(root.join("release/codex"), "").unwrap();
        name(&state, "codex", &path).unwrap();
        assert_eq!(
            fs::read_to_string(state.join("harness-programs/codex")).unwrap(),
            format!("{path}\n")
        );
        assert_eq!(
            located(&state, "codex", None).unwrap(),
            root.join("release")
        );
        assert!(
            located(&state, "opencode", None)
                .unwrap_err()
                .contains("factory harness program opencode")
        );
        assert_eq!(
            name(&state, "claude-code", &path).unwrap_err().code,
            "program-missing"
        );
        assert_eq!(
            name(&state, "Kilo", &path).unwrap_err().code,
            "unknown-harness"
        );
        assert_eq!(
            name(&state, "kilo", "relative").unwrap_err().code,
            "program-missing"
        );
        name(&state, "kilo", &path).unwrap();
        assert!(
            located(&state, "kilo", Some("kilo"))
                .unwrap_err()
                .ends_with("holds no kilo")
        );
        assert_eq!(
            located(&state, "kilo", Some("codex")).unwrap(),
            root.join("release")
        );
        fs::remove_dir_all(root).unwrap();
    }
}
