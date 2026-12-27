// The locations of the harness programs the owner names on this machine, kept in
// `<state>/harness-programs/<harness>`, and the control channel, which names them, asks for the readiness check and
// stops, shows and resumes the executor.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read};
use std::net::Shutdown;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::drain::Drain;
use crate::session::{self, CLAUDE_CODE, CODEX, Failed, STAND_IN};
use crate::{Options, locks, readiness};
use contracts::{
    CLIENT, Failure, FieldProblem, Reply, Request, Response, harness_program, harness_program_file,
    receive_request, write_message,
};
use rustix::fs::{Mode, OFlags, ResolveFlags};
use rustix::io::Errno;
use sandbox::{Execution, Exit, Grant};

// where programs rest that every execution has from the machine, at the same paths
// shortcut: a link to a program by `/bin`, `/sbin` or `/lib`, which an execution has as links into /usr, is refused;
// follow those too once an installation of a harness leaves such a link
const SYSTEM: [&str; 2] = ["/usr", "/etc/alternatives"];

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
            Some("harness"),
            "the stand-in harness of the tests takes its program from FACTORY_STAND_IN_HARNESS",
        )),
        other if sessions::harness_name(other) => Ok(Names::Added),
        other => Err(refused(
            "unknown-harness",
            Some("harness"),
            &contracts::escaped(&format!("no harness `{other}`")),
        )),
    }
}

// a request with one problem, told in the form in which the engine tells it
fn refused(code: &str, field: Option<&str>, description: &str) -> Failure {
    Failure {
        code: code.into(),
        description: description.into(),
        retry_safe: false,
        problems: vec![FieldProblem {
            code: code.into(),
            field: field.map(str::to_string),
            description: description.into(),
        }],
    }
}

// Whether the directory holds the program also for an execution, which has the directory at another place and beside it
// only what `SYSTEM` names. A link in place of the program is followed here, since an absolute one may lead there; any
// other link on the way must stay in its directory.
fn has(directory: &Path, program: &str) -> io::Result<bool> {
    let (flags, mode) = (OFlags::PATH | OFlags::CLOEXEC, Mode::empty());
    let (mut root, mut path) = (directory.to_path_buf(), PathBuf::from(program));
    // the kernel follows as many links and no more
    for _ in 0..40 {
        let directory = rustix::fs::open(&root, flags, mode)?;
        let found = loop {
            let (flags, beneath) = (flags | OFlags::NOFOLLOW, ResolveFlags::BENEATH);
            match rustix::fs::openat2(&directory, &path, flags, mode, beneath) {
                // the kernel asks for another try where something on the machine was renamed or mounted meanwhile
                Err(Errno::AGAIN) => {}
                found => break fs::File::from(found?),
            }
        };
        let kind = found.metadata()?.file_type();
        if !kind.is_symlink() {
            return Ok(kind.is_file());
        }
        let leads = rustix::fs::readlinkat(&found, "", Vec::new())?;
        path = path
            .with_file_name("")
            .join(OsStr::from_bytes(leads.to_bytes()));
        if path.is_absolute() {
            let Some((system, rest)) = SYSTEM
                .iter()
                .find_map(|system| Some((system, path.strip_prefix(system).ok()?)))
            else {
                return Ok(false);
            };
            (root, path) = (system.into(), rest.into());
        }
    }
    Ok(false)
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
        (Names::Holding(file), _) => has(&resolved, file).unwrap_or(false),
        (Names::Added, Some(file)) => has(&resolved, file).unwrap_or(false),
        (Names::Added, None) => resolved.is_dir(),
    };
    // where a link leads out of the location, the owner still sees a file there
    let lacks = |file: &str| {
        let seen = resolved.join(file);
        match seen.is_symlink() && seen.is_file() {
            true => format!("{shown} holds {file} only as a link that a session cannot follow"),
            false => format!("{shown} holds no {file}"),
        }
    };
    match (held, names, program) {
        (true, ..) => Ok(resolved),
        (false, Names::File, _) => Err(format!("{shown} is no program file")),
        (false, Names::Holding(file), _) => Err(lacks(file)),
        (false, Names::Added, Some(file)) => Err(lacks(file)),
        (false, Names::Added, None) => Err(format!("{shown} is no directory")),
    }
}

pub fn name(options: &Options, harness: &str, path: &str) -> Result<(), Failure> {
    let names = names(harness)?;
    let location = Path::new(path);
    if !location.is_absolute() || path.contains(['\n', '\0']) {
        return Err(refused(
            "program-missing",
            Some("path"),
            &contracts::escaped(&format!("`{path}` is no absolute path")),
        ));
    }
    holds(options, location, &names, None).map_err(|missing| {
        refused(
            "program-missing",
            Some("path"),
            &contracts::escaped(&missing),
        )
    })?;
    let target = harness_program_file(&options.state, harness);
    // two commands at once would write one draft
    let _location = locks::lock(&target);
    let written = |error: io::Error| contracts::state_unwritable(&target, &error);
    fs::create_dir_all(target.with_file_name("")).map_err(written)?;
    let draft = target.with_extension("new");
    fs::write(&draft, format!("{path}\n")).map_err(written)?;
    fs::rename(&draft, &target).map_err(written)
}

// The program of a session, resolved at every start so that a harness that updates itself
// behind a link is found at its new place.
pub fn located(options: &Options, harness: &str, program: Option<&str>) -> Result<PathBuf, String> {
    let names = names(harness).map_err(|failure| failure.description)?;
    let location = harness_program(&options.state, harness).ok_or_else(|| {
        format!(
            "no location of the program of {harness} is named on this machine: name it with `factory harness program {harness} <path>`"
        )
    })?;
    holds(options, Path::new(&location), &names, program)
        .map_err(|missing| contracts::escaped(&format!("the program of {harness}: {missing}")))
}

// What the readiness check finds at each named location, first those of the built-in harnesses in their order, then the
// others by name.
pub fn checked(options: &Options) -> Vec<(String, (&'static str, String))> {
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
        let location = harness_program(&options.state, &harness)?;
        let told = match (holds(options, Path::new(&location), &names, None), &names) {
            (Err(fault), _) => ("failed", fault),
            // shortcut: the directory alone is verified, with no login and no version, as the configuration that names the program
            // and the versions rests in the store of the engine; have the CLI hand it over once a location without its
            // program is met
            (Ok(_), Names::Added) => (
                "ok",
                format!(
                    "the directory {location} exists, and its program is tested when a session starts"
                ),
            ),
            (Ok(program), _) => match session::harness(options, &harness, None) {
                // a session would be told the same, and would not start
                Err(Failed::Cut(fault, _) | Failed::Other(fault)) => ("failed", fault),
                _ => versioned(&harness, &names, program),
            },
        };
        Some((harness, told))
    };
    harnesses.into_iter().filter_map(found).collect()
}

fn versioned(harness: &str, names: &Names, program: PathBuf) -> (&'static str, String) {
    match version(harness, names, program) {
        // an end that cannot be confirmed is only told here too
        Err(error) if sandbox::unresolved(&error).is_some() => {
            ("ok", format!("version unknown: {error}"))
        }
        Err(_) | Ok(None) => ("ok", "version unknown".into()),
        Ok(Some(installed)) => sessions::built_in()
            .iter()
            .find(|built_in| built_in.name == harness)
            .and_then(|built_in| built_in.another_version(&installed))
            .map_or(("ok", installed), |warning| ("warning", warning)),
    }
}

// What a harness answers to `--version`, in an isolated execution of its own with an empty home, no login and no
// network. One that has not ended after the time a harness has to stop is ended by force and has no version.
// shortcut: the answer is read after the end, so a harness that writes more than a pipe holds has no version either;
// read it while the harness runs once one is met that does
fn version(harness: &str, names: &Names, location: PathBuf) -> io::Result<Option<String>> {
    // the place at which a session has it
    let inside = format!("/factory/harness/{harness}");
    let program = match names {
        Names::Holding(file) => format!("{inside}/{file}"),
        _ => inside.clone(),
    };
    let limit = Duration::from_secs(10);
    // An executor that was started by hand and dies as it launches an execution can leave it running, so this one also
    // ends by itself, a second after the executor would have ended it.
    let own_limit = (limit.as_secs() + 1).to_string();
    let mut asked = sandbox::start_piped(&Execution {
        program: "/usr/bin/timeout".into(),
        arguments: vec![
            "--signal=KILL".into(),
            own_limit,
            program,
            "--version".into(),
        ],
        grants: vec![Grant::read_only(location, inside)],
        ..Execution::default()
    })?;
    // the end of its input, for which a harness may wait
    drop(asked.take_stdin());
    let deadline = Instant::now() + limit;
    let ended = loop {
        match asked.try_wait()? {
            Some(ended) => break ended,
            None if Instant::now() >= deadline => {
                asked.kill()?;
                break asked.wait()?;
            }
            None => thread::sleep(Duration::from_millis(20)),
        }
    };
    let mut answer = String::new();
    if let Some(mut output) = asked.take_stdout() {
        output.read_to_string(&mut answer)?;
    }
    let version = readiness::version_word(&answer)
        .filter(|version| ended.exit == Exit::Code(0) && sessions::plain_version(version));
    Ok(version.map(str::to_string))
}

pub fn serve(options: &Options, drain: &Drain, stream: UnixStream) -> io::Result<()> {
    let own = CLIENT.hello(crate::COMPONENT, crate::VERSION);
    let opened = contracts::greet(stream, "factory", &CLIENT, &own)?;
    let Some((mut reader, writer)) = opened else {
        return Ok(());
    };
    let request = receive_request(&mut reader).map(|sent| sent.request);
    // the end of the executor waits for the answer
    let in_hand = drain.take();
    let stop = matches!(request, Ok(Request::StopExecutor));
    let connection = Arc::new(writer);
    let done = |done: Result<(), Failure>| match done {
        Ok(()) => Response::Ok(Reply::Done),
        Err(failure) => Response::Refused(failure.into()),
    };
    let response = match request {
        Ok(Request::NameHarnessProgram { harness, path }) => done(name(options, &harness, &path)),
        Ok(Request::CheckReadiness) => Response::Ok(readiness::check(options, readiness::ANSWER)),
        Ok(Request::StopExecutor) => match drain.stop(&connection) {
            Ok(sessions) => Response::Ok(Reply::Stopping { sessions }),
            Err(failure) => Response::Refused(failure.into()),
        },
        Ok(Request::ShowExecutor) => Response::Ok(Reply::Executor {
            executor: drain.view(),
        }),
        Ok(Request::ResumeExecutor) => done(drain.resume()),
        Err(failure) => {
            // the sender may still write, and would then not read a refusal that the socket cannot hold
            let _ = connection.shutdown(Shutdown::Read);
            Response::Refused(failure.into())
        }
        Ok(_) => Response::Refused(refused(
            "wrong-channel",
            None,
            "the control channel of the executor takes only the location of a harness program, the readiness check, and the stop, the state and the resume of the executor",
        ).into()),
    };
    let written = write_message(&mut &*connection, &response);
    drop(in_hand);
    if stop {
        // the connection of a stop tells its client of the end of this program, so it stays until one of the two goes
        let _ = io::copy(&mut reader, &mut io::sink());
        drain.forget(&connection);
    }
    written
}

#[cfg(test)]
mod tests {
    use std::io::{BufReader, Write};

    use contracts::{Greeting, receive_message};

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
    fn a_program_behind_a_link_that_a_session_cannot_follow_is_refused_and_told() {
        let (root, options) = root("links");
        let release = root.join("release");
        let path = release.to_str().unwrap();
        for directory in [&root, &release] {
            fs::create_dir(directory.join("bin")).unwrap();
            fs::write(directory.join("bin/codex"), "").unwrap();
        }
        // as a release of Codex has it
        std::os::unix::fs::symlink("bin/codex", release.join("codex")).unwrap();
        for harness in ["codex", "kilo"] {
            name(&options, harness, path).unwrap();
            assert_eq!(located(&options, harness, Some("codex")).unwrap(), release);
        }
        let said = format!("{path} holds codex only as a link that a session cannot follow");
        for leads in [
            "../bin/codex".into(),
            root.join("bin/codex"),
            release.join("bin/codex"),
        ] {
            fs::remove_file(release.join("codex")).unwrap();
            std::os::unix::fs::symlink(&leads, release.join("codex")).unwrap();
            let refused = name(&options, "codex", path).unwrap_err();
            assert_eq!(refused.description, said, "{leads:?}");
            for harness in ["codex", "kilo"] {
                assert_eq!(
                    located(&options, harness, Some("codex")).unwrap_err(),
                    format!("the program of {harness}: {said}")
                );
            }
            assert_eq!(checked(&options)[0].1, ("failed", said.clone()));
        }
        // a link that can be followed, but to a directory, and a path outside that a configuration names with no link
        fs::remove_file(release.join("codex")).unwrap();
        std::os::unix::fs::symlink("bin", release.join("codex")).unwrap();
        for program in ["codex", root.join("bin/codex").to_str().unwrap()] {
            assert_eq!(
                located(&options, "kilo", Some(program)).unwrap_err(),
                format!("the program of kilo: {path} holds no {program}")
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_program_is_there_where_an_execution_finds_it_behind_its_links() {
        if !sandbox::available() {
            eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
            return;
        }
        let (root, _) = root("execution");
        let release = root.join("release");
        fs::create_dir(release.join("bin")).unwrap();
        let link = |leads: &Path, place: &str| {
            let _ = fs::remove_file(root.join(place));
            std::os::unix::fs::symlink(leads, root.join(place)).unwrap();
        };
        let finds = || {
            let asked = Execution {
                program: "/usr/bin/test".into(),
                arguments: vec!["-f".into(), "/factory/harness/codex/codex".into()],
                grants: vec![Grant::read_only(&release, "/factory/harness/codex")],
                ..Execution::default()
            };
            let ran = sandbox::run(&asked, Duration::from_secs(60)).unwrap();
            ran.ended.exit == Exit::Code(0)
        };
        // a program that the alternatives of this machine name, where it has them
        let alternatives = fs::read_dir("/etc/alternatives")
            .into_iter()
            .flatten()
            .flatten();
        let alternative = alternatives.map(|entry| entry.path()).find(|path| {
            path.is_file() && fs::canonicalize(path).is_ok_and(|real| real.starts_with("/usr"))
        });
        let out = PathBuf::from("/usr/..").join(root.strip_prefix("/").unwrap());
        fs::write(root.join("codex"), "").unwrap();
        link(Path::new("/usr/bin/true"), "outside");
        link(Path::new("/usr/bin/true"), "release/bin/codex");
        let expected = [
            ("/usr/bin/true".into(), true),
            ("bin/codex".into(), true),
            (alternative.unwrap_or("/usr/bin/true".into()), true),
            // to one that an execution has only by a link at a place it has not
            (root.join("outside"), false),
            ("../outside".into(), false),
            (out.join("codex"), false),
            ("/usr/bin".into(), false),
            ("/usr/bin/no-such-program".into(), false),
            ("codex".into(), false),
        ];
        for (leads, there) in expected {
            link(&leads, "release/codex");
            assert_eq!(finds(), there, "an execution at {leads:?}");
            assert_eq!(has(&release, "codex").unwrap_or(false), there, "{leads:?}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_program_behind_a_link_is_there_also_while_files_are_renamed_elsewhere() {
        let (root, _) = root("renames");
        let release = root.join("release");
        fs::create_dir(release.join("bin")).unwrap();
        fs::write(release.join("bin/codex"), "").unwrap();
        // only at a `..` does the kernel ask for another try
        std::os::unix::fs::symlink("bin/../bin/codex", release.join("codex")).unwrap();
        let [one, other] = ["one", "other"].map(|name| root.join(name));
        fs::write(&one, "").unwrap();
        thread::scope(|scope| {
            let looks = scope.spawn(|| (0..20_000).all(|_| has(&release, "codex").unwrap()));
            while !looks.is_finished() {
                fs::rename(&one, &other).unwrap();
                fs::rename(&other, &one).unwrap();
            }
            assert!(looks.join().unwrap());
        });
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_client_of_another_protocol_may_ask_again_as_on_the_other_channels() {
        let (mut client, stream) = UnixStream::pair().unwrap();
        let mut hello = CLIENT.hello("factory", crate::VERSION);
        hello.protocol.major = 900;
        write_message(&mut client, &hello).unwrap();
        let options = crate::tests::options("control-protocol");
        serve(&options, &Drain::new(&options.state), stream).unwrap();
        let answer = receive_message(&CLIENT, &mut BufReader::new(client)).unwrap();
        let Greeting::Refused(refusal) = answer else {
            panic!("{answer:?}");
        };
        assert_eq!(refusal.code, "protocol-incompatible");
        assert!(refusal.retry_safe && refusal.problems.is_empty());
    }

    #[test]
    fn a_client_whose_request_cannot_be_read_gets_all_its_faults() {
        let (mut client, stream) = UnixStream::pair().unwrap();
        write_message(&mut client, &CLIENT.hello("factory", crate::VERSION)).unwrap();
        let request =
            r#"{"request":{"command":"name-harness-program","path":"/opt/codex","force":true}}"#;
        writeln!(client, "{request}").unwrap();
        let options = crate::tests::options("control-request");
        serve(&options, &Drain::new(&options.state), stream).unwrap();
        let mut reader = BufReader::new(client);
        let _: Greeting = receive_message(&CLIENT, &mut reader).unwrap();
        let answer = receive_message(&CLIENT, &mut reader).unwrap();
        let Response::Refused(failure) = answer else {
            panic!("{answer:?}");
        };
        assert_eq!(failure.code, "invalid-request");
        let problems = failure.problems.iter();
        let mut places: Vec<_> = problems
            .map(|problem| (problem.code.as_str(), problem.field.as_deref()))
            .collect();
        places.sort();
        assert_eq!(
            places,
            [
                ("missing-field", Some("request/harness")),
                ("unknown-field", Some("request/force"))
            ]
        );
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
        let left = harness_program(&options.state, "kilo").unwrap();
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
        for harness in [sessions::opencode(), sessions::antigravity()] {
            let home = options.owner_home.as_ref().unwrap();
            fs::create_dir_all(home.join(&harness.login[0])).unwrap();
        }
        // no file of the release can be started
        let version = || ("ok", "version unknown".to_string());
        let shown = release.display();
        let directory = || {
            let told = format!(
                "the directory {shown} exists, and its program is tested when a session starts"
            );
            ("ok", told)
        };
        let expected = [
            ("codex", ("failed", format!("{shown} holds no codex"))),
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
