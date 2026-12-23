// The locations of the harness programs the owner names on this machine, kept in
// `<state>/harness-programs/<harness>`, and the control channel, which names and shows them and asks for the readiness
// check.

use std::fs;
use std::io::{self, BufReader};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use crate::session::{CLAUDE_CODE, CODEX, STAND_IN};
use crate::{Options, locks, readiness};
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
fn holds(
    options: &Options,
    location: &Path,
    names: &Names,
    program: Option<&str>,
) -> Result<PathBuf, String> {
    let shown = location.display();
    let resolved = fs::canonicalize(location).map_err(|_| format!("no program at {shown}"))?;
    // a session is granted the whole of its location, and never the home directory of the machine
    let home = options.owner_home.as_ref().map(fs::canonicalize);
    if home.is_some_and(|home| home.is_ok_and(|home| home.starts_with(&resolved))) {
        return Err(format!(
            "{shown} is the home directory or a directory above it"
        ));
    }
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

pub fn name(options: &Options, harness: &str, path: &str) -> Result<(), Failure> {
    let names = names(harness)?;
    let location = Path::new(path);
    if !location.is_absolute() || path.contains(['\n', '\0']) {
        return Err(refused(
            "program-missing",
            &contracts::escaped(&format!("`{path}` is no absolute path")),
        ));
    }
    holds(options, location, &names, None)
        .map_err(|missing| refused("program-missing", &contracts::escaped(&missing)))?;
    let target = file(&options.state, harness);
    // two commands at once would write one draft
    let _location = locks::lock(&target);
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
pub fn located(options: &Options, harness: &str, program: Option<&str>) -> Result<PathBuf, String> {
    let names = names(harness).map_err(|failure| failure.description)?;
    let location = named(&options.state, harness).ok_or_else(|| {
        format!(
            "no location of the program of {harness} is named on this machine: name it with `factory harness program {harness} <path>`"
        )
    })?;
    holds(options, Path::new(&location), &names, program)
        .map_err(|missing| contracts::escaped(&format!("the program of {harness}: {missing}")))
}

// What the readiness check finds at each named location, first those of the built-in harnesses in their order, then the
// others by name.
pub fn checked(options: &Options) -> Vec<(String, Result<String, String>)> {
    let files = fs::read_dir(options.state.join("harness-programs"));
    let files = files.into_iter().flatten().flatten();
    let mut harnesses: Vec<String> = files
        .filter_map(|file| file.file_name().into_string().ok())
        .collect();
    harnesses.sort_by_cached_key(|harness| {
        let built_in = sessions::BUILT_IN.iter().position(|name| name == harness);
        (built_in.unwrap_or(usize::MAX), harness.clone())
    });
    let found = |harness: String| {
        // a draft that was left there has the name of no harness
        let names = names(&harness).ok()?;
        let location = named(&options.state, &harness)?;
        let program = holds(options, Path::new(&location), &names, None);
        let told = program.map(|_| match names {
            // shortcut: the directory alone is verified, as the configuration that names the program rests in the store
            // of the engine; have the CLI hand it over once a location without its program is met
            Names::Added => format!(
                "the directory {location} exists, and its program is tested when a session starts"
            ),
            _ => "version unknown".into(),
        });
        Some((harness, told))
    };
    harnesses.into_iter().filter_map(found).collect()
}

pub fn serve(options: &Options, stream: UnixStream) -> io::Result<()> {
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
        Request::NameHarnessProgram { harness, path } => match name(options, &harness, &path) {
            Ok(()) => Response::Ok(Reply::Done),
            Err(failure) => Response::Refused(failure),
        },
        Request::ShowHarnessProgram { harness } => Response::Ok(Reply::HarnessProgram {
            program: named(&options.state, &harness),
        }),
        Request::CheckReadiness => Response::Ok(readiness::check(options)),
        _ => Response::Refused(refused(
            "wrong-channel",
            "the control channel of the executor takes only the location of a harness program and the readiness check",
        )),
    };
    write_message(&mut writer, &response)
}

#[cfg(test)]
mod tests {
    use super::*;

    // an executor of a user whose home is `home/owner` of the directory, which also holds a `release`
    fn root(name: &str) -> (PathBuf, Options) {
        let root =
            std::env::temp_dir().join(format!("factory-programs-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("release")).unwrap();
        fs::create_dir_all(root.join("home/owner")).unwrap();
        let options = Options {
            state: root.join("state"),
            owner_home: Some(root.join("home/owner")),
            ..crate::tests::options(name)
        };
        (root, options)
    }

    #[test]
    fn a_location_is_kept_as_named_and_its_program_found_behind_a_link() {
        let (root, options) = root("kept");
        let path = root.join("current").display().to_string();
        std::os::unix::fs::symlink(root.join("release"), root.join("current")).unwrap();
        assert_eq!(
            name(&options, "codex", &path).unwrap_err().code,
            "program-missing"
        );
        fs::write(root.join("release/codex"), "").unwrap();
        name(&options, "codex", &path).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("state/harness-programs/codex")).unwrap(),
            format!("{path}\n")
        );
        assert_eq!(
            located(&options, "codex", None).unwrap(),
            root.join("release")
        );
        assert!(
            located(&options, "opencode", None)
                .unwrap_err()
                .contains("factory harness program opencode")
        );
        assert_eq!(
            name(&options, "claude-code", &path).unwrap_err().code,
            "program-missing"
        );
        assert_eq!(
            name(&options, "Kilo", &path).unwrap_err().code,
            "unknown-harness"
        );
        assert_eq!(
            name(&options, "kilo", "relative").unwrap_err().code,
            "program-missing"
        );
        name(&options, "kilo", &path).unwrap();
        assert!(
            located(&options, "kilo", Some("kilo"))
                .unwrap_err()
                .ends_with("holds no kilo")
        );
        assert_eq!(
            located(&options, "kilo", Some("codex")).unwrap(),
            root.join("release")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn two_commands_that_name_a_location_at_once_leave_one_of_the_two() {
        let (root, options) = root("at-once");
        let locations = [root.join("release"), root.join("release/other")];
        fs::create_dir(&locations[1]).unwrap();
        std::thread::scope(|scope| {
            for location in &locations {
                scope.spawn(|| {
                    for _ in 0..200 {
                        name(&options, "kilo", location.to_str().unwrap()).unwrap();
                    }
                });
            }
        });
        let left = named(&options.state, "kilo").unwrap();
        assert!(locations.contains(&PathBuf::from(&left)), "{left}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn no_location_is_the_home_directory_or_a_directory_above_it_also_behind_a_link() {
        let (root, mut options) = root("home");
        let home = root.join("home/owner");
        // the variable HOME may name a link too
        options.owner_home = Some(root.join("link"));
        // with its program inside, so the home is all that is wrong with the location
        fs::write(home.join("kilo"), "").unwrap();
        fs::write(root.join("home/kilo"), "").unwrap();
        std::os::unix::fs::symlink(&home, root.join("link")).unwrap();
        let locations = root.join("state/harness-programs");
        fs::create_dir_all(&locations).unwrap();
        for location in [&home, &root.join("home"), &root.join("link")] {
            let path = location.display().to_string();
            let said = format!("{path} is the home directory or a directory above it");
            let refused = name(&options, "kilo", &path).unwrap_err();
            assert_eq!(refused.code, "program-missing");
            assert_eq!(refused.description, said);
            assert!(!locations.join("kilo").exists());
            // a file written by hand, or named before the home was this one
            fs::write(locations.join("kilo"), format!("{path}\n")).unwrap();
            assert_eq!(
                located(&options, "kilo", Some("kilo")).unwrap_err(),
                format!("the program of kilo: {said}")
            );
            fs::remove_file(locations.join("kilo")).unwrap();
        }
        let inside = home.join("tools");
        fs::create_dir(&inside).unwrap();
        fs::write(inside.join("kilo"), "").unwrap();
        name(&options, "kilo", inside.to_str().unwrap()).unwrap();
        assert_eq!(located(&options, "kilo", Some("kilo")).unwrap(), inside);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_check_takes_the_named_harnesses_in_the_built_in_order_then_by_name_and_no_draft() {
        let (root, options) = root("checked");
        let release = root.join("release");
        for program in ["codex", "opencode", "agy"] {
            fs::write(release.join(program), "").unwrap();
        }
        assert_eq!(checked(&options), []);
        for harness in ["zeta", "antigravity", "kilo", "opencode", "codex"] {
            name(&options, harness, release.to_str().unwrap()).unwrap();
        }
        // what a naming that was cut off leaves
        fs::write(root.join("state/harness-programs/kilo.new"), "/opt").unwrap();
        fs::write(root.join("state/harness-programs/claude-code.new"), "/opt").unwrap();
        fs::remove_file(release.join("codex")).unwrap();
        let version = || Ok("version unknown".to_string());
        let shown = release.display();
        let directory = || {
            Ok(format!(
                "the directory {shown} exists, and its program is tested when a session starts"
            ))
        };
        let expected = [
            ("codex", Err(format!("{shown} holds no codex"))),
            ("opencode", version()),
            ("antigravity", version()),
            ("kilo", directory()),
            ("zeta", directory()),
        ];
        assert_eq!(
            checked(&options),
            expected.map(|(harness, found)| (harness.to_string(), found))
        );
        fs::remove_dir_all(root).unwrap();
    }
}
