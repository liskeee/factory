// The programs of a local build on this machine, and their two user services.

use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};

use contracts::{Failure, FieldProblem, Instance};

use crate::client::local;

pub const COMPONENTS: [&str; 3] = ["cli", "engine", "executor"];

// a file of the installation, with all that is to stand in it
struct New {
    place: PathBuf,
    content: Box<dyn Read>,
    mode: u32,
}

// Every check comes before the first change, so a refused installation leaves the machine as it was.
pub fn install(instance: &Instance, build: &str) -> Result<(), Failure> {
    let components = instance.components().map_err(local)?;
    let configuration = instance.configuration().map_err(local)?;
    let state = instance.state().map_err(local)?;
    let units = instance.units().map_err(local)?;
    let mut files = programs(&components, &COMPONENTS, build)?;
    for component in ["engine", "executor"] {
        files.push(New {
            place: units.join(unit_name(instance, component)),
            content: Box::new(io::Cursor::new(unit(instance, component)?)),
            mode: 0o644,
        });
    }
    let mut turn = take_turn(&components)?;
    if let Some(taken) = files.iter().find(|file| file.place.is_dir()) {
        let taken = taken.place.display();
        return Err(refused(
            "path-exists",
            format!("{taken} is a directory: move it away and install again"),
        ));
    }
    let program = components.join("factory");
    let mut directories = vec![&components, &configuration, &state, &units];
    // the command is that of the default instance alone
    let commands = instance.home().map_err(local)?.join(".local/bin");
    let link = commands.join("factory");
    let links = instance.name() == "main" && !linked(&link, &program)?;
    if links {
        directories.push(&commands);
    }
    let idle = idle(instance, &["engine", "executor"])?;

    for directory in directories {
        // no other user of the machine reads what the factory keeps; a directory that is there keeps its mode
        let made = DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory);
        made.map_err(|error| failed(directory, &error))?;
    }
    if turn.is_none() {
        turn = take_turn(&components)?;
    }
    put(files, || {
        // the command before this one may have made it meanwhile
        if links && !linked(&link, &program)? {
            symlink(&program, &link).map_err(|error| failed(&link, &error))?;
        }
        Ok(())
    })?;
    drop((idle, turn));
    contracts::systemctl(&["daemon-reload"]).map_err(|said| {
        local(format!(
            "the programs and the units are in their places, but the service manager has not read the units: {said}; run `factory install` again"
        ))
    })
}

pub fn update(instance: &Instance, named: &[&str], build: &str) -> Result<(), Failure> {
    let components = instance.components().map_err(local)?;
    let files = programs(&components, named, build)?;
    let _turn = take_turn(&components)?;
    let missing = named
        .iter()
        .zip(&files)
        .find(|(_, file)| !file.place.is_file());
    if let Some((component, _)) = missing {
        return Err(not_installed(component));
    }
    let _idle = idle(instance, named)?;
    put(files, || Ok(()))
}

pub fn autostart(instance: &Instance, component: &str, on: bool) -> Result<(), Failure> {
    let unit = unit_name(instance, component);
    if !instance.units().map_err(local)?.join(&unit).exists() {
        return Err(not_installed(component));
    }
    let action = if on { "enable" } else { "disable" };
    contracts::systemctl(&[action, &unit]).map_err(local)
}

fn refused(code: &str, description: String) -> Failure {
    Failure {
        code: code.into(),
        ..local(description)
    }
}

fn failed(path: &Path, error: &io::Error) -> Failure {
    local(format!("{}: {error}", path.display()))
}

fn not_installed(component: &str) -> Failure {
    refused(
        "not-installed",
        format!(
            "the {component} is not installed: `factory install --from <directory>` installs the factory from a local build"
        ),
    )
}

fn program(component: &str) -> &'static str {
    match component {
        "engine" => "factory-engine",
        "executor" => "factory-executor",
        _ => "factory",
    }
}

fn unit_name(instance: &Instance, component: &str) -> String {
    match component {
        "engine" => instance.engine_unit(),
        _ => instance.executor_unit(),
    }
}

// The programs of the named components, opened in a build that has all three.
fn programs(components: &Path, named: &[&str], build: &str) -> Result<Vec<New>, Failure> {
    let of_build = |component: &str| Path::new(build).join(program(component));
    let missing: Vec<_> = COMPONENTS
        .iter()
        .filter(|component| !of_build(component).is_file())
        .map(|component| program(component))
        .collect();
    if !missing.is_empty() {
        return Err(refused(
            "build-incomplete",
            format!(
                "{build} is no finished build: it holds no {}, which `cargo build --release --locked` makes",
                missing.join(" and no ")
            ),
        ));
    }
    let opened = named.iter().map(|component| {
        let source = of_build(component);
        Ok(New {
            place: components.join(program(component)),
            content: Box::new(File::open(&source).map_err(|error| failed(&source, &error))?),
            mode: 0o755,
        })
    });
    opened.collect()
}

// Whether the link to the program stands already. Whatever else is in its place belongs to the owner.
fn linked(link: &Path, program: &Path) -> Result<bool, Failure> {
    match fs::symlink_metadata(link) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(failed(link, &error)),
        Ok(_) => {}
    }
    // also while there is no program yet, and by another path to it
    let leads = fs::read_link(link).is_ok_and(|target| target == program)
        || fs::canonicalize(link)
            .is_ok_and(|target| fs::canonicalize(program).is_ok_and(|program| program == target));
    if leads {
        return Ok(true);
    }
    Err(refused(
        "path-exists",
        format!(
            "{} stands there already and is no link to {}: move it away and install again",
            link.display(),
            program.display()
        ),
    ))
}

// Two commands at once would write one draft, and the second would take the locks that the first one holds for programs
// that run. So each waits here before it tries a lock. None while there is no directory of the programs yet.
// shortcut: the second of two first installations at once tries the locks before it waits here, and may be told that a
// program runs which only ran before, take the turn in a directory that is always there once anybody meets that.
fn take_turn(components: &Path) -> Result<Option<File>, Failure> {
    let turn = match File::open(components) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        opened => opened.and_then(|turn| turn.lock().map(|()| turn)),
    };
    turn.map(Some).map_err(|error| failed(components, &error))
}

// The locks that the engine and the executor hold for as long as they run, of the named ones. While they are held here
// neither runs, and one that starts meanwhile ends once its file was replaced.
// shortcut: a program that never ran here has no lock file, so its very first start is not kept out, make the file once
// a start and an installation come by themselves.
fn idle(instance: &Instance, named: &[&str]) -> Result<Vec<File>, Failure> {
    let mut held = Vec::new();
    let mut running = Vec::new();
    for component in named {
        let path = match *component {
            "engine" => instance.store_lock(),
            "executor" => instance.executor_lock(),
            _ => continue,
        };
        let path = path.map_err(local)?;
        let lock = match OpenOptions::new().append(true).open(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            opened => opened.map_err(|error| failed(&path, &error))?,
        };
        match contracts::take_lock(&lock).map_err(|error| failed(&path, &error))? {
            true => held.push(lock),
            false => running.push(FieldProblem {
                code: format!("{component}-running"),
                field: None,
                description: format!(
                    "the {component} runs: stop it with `factory {component} stop --wait`"
                ),
            }),
        }
    }
    let code = match running.as_slice() {
        [] => return Ok(held),
        [one] => one.code.clone(),
        _ => "refused".into(),
    };
    let told: Vec<_> = running
        .iter()
        .map(|problem| problem.description.as_str())
        .collect();
    let mut failure = refused(&code, told.join("; "));
    failure.problems = running;
    Err(failure)
}

// Each file is whole beside its place, and on the disk, before the first one takes it: a disk that is full leaves every
// old one, and so does a link that cannot be made.
fn put(mut files: Vec<New>, link: impl FnOnce() -> Result<(), Failure>) -> Result<(), Failure> {
    let draft = |file: &New| file.place.with_extension("new");
    let written = files.iter_mut().try_for_each(|file| {
        let draft = draft(file);
        write(file, &draft).map_err(|error| failed(&file.place, &error))
    });
    let put = written.and_then(|()| link()).and_then(|()| {
        files.iter().try_for_each(|file| {
            fs::rename(draft(file), &file.place).map_err(|error| failed(&file.place, &error))
        })
    });
    if put.is_err() {
        for file in &files {
            let _ = fs::remove_file(draft(file));
        }
    }
    put
}

fn write(file: &mut New, draft: &Path) -> io::Result<()> {
    // left by a command that was killed
    if let Err(error) = fs::remove_file(draft)
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error);
    }
    let mut new = File::create_new(draft)?;
    io::copy(&mut file.content, &mut new)?;
    new.set_permissions(Permissions::from_mode(file.mode))?;
    new.sync_all()
}

// The unit of the engine or of the executor.
fn unit(instance: &Instance, component: &str) -> Result<String, Failure> {
    let components = instance.components().map_err(local)?;
    let program = components.join(program(component));
    let program = path_in_unit(&program)?;
    let (settings, status) = if component == "engine" {
        let settings = instance.configuration().map_err(local)?.join("engine.env");
        let settings = format!("EnvironmentFile=-{}\n", path_in_unit(&settings)?);
        (settings, "")
    } else {
        // it could not confirm the end of a session, and the owner alone starts it again
        (String::new(), "RestartPreventExitStatus=10\n")
    };
    let mut environment = String::new();
    for variable in [
        "PATH",
        "FACTORY_INSTANCE",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CONFIG_HOME",
    ] {
        let Some(value) = instance.variable(variable) else {
            if variable == "PATH" {
                return Err(local(
                    "PATH is not set, so the services would find no program of this machine".into(),
                ));
            }
            continue;
        };
        let carried = value
            .to_str()
            .filter(|value| !value.contains(char::is_control));
        let carried = carried.ok_or_else(|| {
            local(format!(
                "the unit of a service cannot carry {variable}, which is `{}`: it is not UTF-8 or holds a control character",
                contracts::escaped(&value.to_string_lossy())
            ))
        })?;
        let carried = carried
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%");
        environment.push_str(&format!("Environment=\"{variable}={carried}\"\n"));
    }
    Ok(format!(
        "[Unit]
Description=Software Factory {component}
StartLimitIntervalSec=600
StartLimitBurst=4

[Service]
Type=exec
ExecStart={program}
{settings}{environment}Restart=on-failure
RestartSec=1
{status}KillMode=mixed
TimeoutStopSec=infinity

[Install]
WantedBy=default.target
"
    ))
}

// systemd takes some of these characters in no path of a program, however they are written, and gives others a meaning.
// It passes over a file of variables whose path goes through `..`.
fn path_in_unit(path: &Path) -> Result<&str, Failure> {
    let refused = |character: char| {
        character.is_whitespace() || character.is_control() || "'\"\\%$*?[".contains(character)
    };
    let carried = path.to_str().filter(|text| !text.contains(refused));
    let up = path.components().any(|part| part == Component::ParentDir);
    carried.filter(|_| !up).ok_or_else(|| {
        local(format!(
            "the unit of a service cannot carry the path `{}`: it is not UTF-8, goes through `..`, or holds white space, a control character, a quote, a backslash or one of `%$*?[`",
            contracts::escaped(&path.to_string_lossy())
        ))
    })
}
