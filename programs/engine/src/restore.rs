use std::fs::{self, DirBuilder, File};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use contracts::{Failure, Instance, escaped};
use domain::work_number;
use serde::{Deserialize, Serialize};
use workflow::Factory;
use workspace::Unfit;

use crate::core::{failure, now};
use crate::server::Options;
use crate::store::GitStore;

// What a restore leaves beside the store for the first start of the engine on it.
#[derive(Serialize, Deserialize)]
pub struct Marker {
    // when the backup was restored, in seconds since the Unix epoch
    at: u64,
    // the path of the backup
    file: String,
    // the commit of the last record in the restored store, which tells that store from every other one
    commit: String,
    // The highest number of a work that the store which the restore replaced knew, where it told one: that of the last
    // restore of that store counts, and that of a marker which this one takes the place of.
    last_work: Option<u64>,
}

fn place(workspace: &Path) -> PathBuf {
    workspace.with_file_name("restored")
}

// where that which is to stand at the place is made whole first
fn draft(place: &Path) -> PathBuf {
    place.with_added_extension("restoring")
}

// where a restore of that time puts what stood at the place
fn aside(place: &Path, at: u64) -> PathBuf {
    let time = contracts::utc(at).replace(['-', ':'], "");
    place.with_added_extension(format!("replaced-{time}"))
}

// Restores the backup, which is `factory-engine restore <file>`, and gives where the data is that it replaced. Whatever
// fails, that data is neither changed nor removed.
pub fn restore(file: &Path) -> Result<Vec<String>, Failure> {
    let local = |told| failed("client-failed", told);
    let instance = &Instance::from_env().map_err(local)?;
    let at = |path: &Path, error| local(format!("{}: {error}", path.display()));
    let shown = file.display();
    let unrestored = |why| local(format!("{shown} cannot be restored: {why}"));
    let workspace = instance.store().map_err(local)?;
    let configuration = instance.configuration().map_err(local)?;
    let data = instance.data().map_err(local)?;
    // the engine that reads it works in another directory
    let path = std::path::absolute(file).map_err(|error| at(file, error))?;
    let path = path.into_os_string().into_string();
    let path = path.map_err(|_| unrestored("its path is not UTF-8".to_string()))?;

    let mut private = DirBuilder::new();
    let made = private.recursive(true).mode(0o700).create(&data);
    made.map_err(|error| at(&data, error))?;
    // two restores would build in one place, so the second waits here, and `keep_out` finds this one
    let turn = File::open(&data).and_then(|turn| turn.lock().map(|()| turn));
    let _turn = turn.map_err(|error| at(&data, error))?;
    let programs = ["engine", "executor"];
    let idle = contracts::idle(instance, &programs)?;
    let ended = now();
    let drafts = [&workspace, &configuration].map(|place| draft(place));
    let clear = || {
        drafts
            .iter()
            .try_for_each(|draft| match fs::remove_dir_all(draft) {
                Err(error) if error.kind() != ErrorKind::NotFound => Err(at(draft, error)),
                _ => Ok(()),
            })
    };
    // what a restore left that was killed
    clear()?;
    let unpacked = workspace::unpack(file, instance.name(), &drafts[0], &drafts[1]);
    let unpacked = unpacked.map_err(|unfit| match unfit {
        Unfit::Invalid(why) => {
            let told = format!("`{shown}` is no whole backup: {why}");
            failed("backup-invalid", told)
        }
        Unfit::TooNew(why) => {
            let told = format!("`{shown}` is of a newer factory: {why}");
            failed("backup-too-new", told)
        }
        Unfit::OfInstance(other) => {
            let own = instance.name();
            let told = format!(
                "`{shown}` is a backup of the instance `{other}`, and this is the instance `{own}`"
            );
            failed("instance-mismatch", told)
        }
        Unfit::Failed(why) => unrestored(why),
    });
    let restored = unpacked.and_then(|store| {
        // an executor that never ran here had no lock to hold, and may have started meanwhile
        drop(idle);
        let _idle = contracts::idle(instance, &programs)?;
        let commit = store.head();
        // a command is known by its second, and the replaced store may have carried one out in the last of them
        while now() == ended {
            thread::sleep(Duration::from_millis(10));
        }
        commit
            .and_then(|commit| exchange(&workspace, &configuration, path, commit, now(), rename))
            .map_err(|error| unrestored(error.to_string()))
    });
    if restored.is_err() {
        // the refusal counts, and the next restore clears what stays
        let _ = clear();
    }
    restored
}

fn failed(code: &str, told: String) -> Failure {
    Failure {
        code: code.into(),
        // a backup and Git may tell anything
        description: escaped(&told),
        retry_safe: false,
        problems: Vec::new(),
    }
}

// Keeps every restore out until the lock is let go. A start looks for the marker and opens the store behind it: one that
// came to the store as a restore had just put it aside would begin an empty one, on which that restore fails. The lock
// is a shared one, so that two starts do not refuse each other here.
pub fn keep_out(workspace: &Path) -> io::Result<File> {
    let data = workspace.parent().unwrap_or(workspace);
    let made = DirBuilder::new().recursive(true).mode(0o700).create(data);
    let kept = made.and_then(|()| {
        let turn = File::open(data)?;
        turn.try_lock_shared()?;
        Ok(turn)
    });
    kept.map_err(|error| {
        let why = match error.kind() {
            ErrorKind::WouldBlock => {
                "a restore runs; start the engine again once it has ended".to_string()
            }
            _ => error.to_string(),
        };
        let place = workspace.display();
        io::Error::other(format!("cannot open the store at {place}: {why}"))
    })
}

// Puts the drafts of the store and of the configuration in place and gives where the replaced ones are, with those of a
// restore that no engine has taken over: it may have been cut short before it told them. Until the last rename the
// marker has no store beside it, or one that it does not name, and no engine starts.
fn exchange(
    workspace: &Path,
    configuration: &Path,
    file: String,
    commit: String,
    at: u64,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<Vec<String>> {
    let place = place(workspace);
    // that of a restore which no engine has taken over
    let before = match fs::read(&place) {
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        read => Some(read?),
    };
    let earlier = before.as_deref().map(serde_json::from_slice::<Marker>);
    let earlier = earlier.and_then(Result::ok);
    let known = earlier.as_ref().and_then(|marker| marker.last_work);
    // a store that this engine does not read still names its works by their files, or tells no number
    let replaced = workspace::look(workspace).ok().flatten();
    let replaced = replaced.map(|state| state.last_work);
    let named = highest_work(&workspace.join("works")).ok().flatten();
    let marker = Marker {
        at,
        file,
        commit,
        last_work: known.max(replaced).max(named),
    };
    let steps = steps(workspace, configuration, at)?;
    put_marker(&place, &serde_json::to_vec(&marker)?, &rename)?;
    for (done, (from, to)) in steps.iter().enumerate() {
        let Err(error) = rename(from, to) else {
            continue;
        };
        let mut made = steps[..done].iter().rev();
        let back = made.try_for_each(|(from, to)| rename(to, from));
        // while a step is not taken back the marker keeps every engine out
        let back = back.and_then(|()| match &before {
            Some(before) => put_marker(&place, before, &rename),
            None => fs::remove_file(&place),
        });
        return Err(io::Error::other(match back {
            Ok(()) => format!("{error}; nothing was replaced"),
            Err(back) => format!(
                "{error}, and then {back}; what was renamed stays there, and no engine starts until a backup is restored"
            ),
        }));
    }
    let earlier = earlier.map(|marker| marker.at).filter(|time| *time != at);
    let times = earlier.into_iter().chain([at]);
    let replaced = times.flat_map(|at| [workspace, configuration].map(|place| aside(place, at)));
    let replaced = replaced.filter(|place| fs::symlink_metadata(place).is_ok());
    Ok(replaced.map(|place| place.display().to_string()).collect())
}

// The renames after the marker: what stands there aside, and then the drafts into the places, the store last.
fn steps(workspace: &Path, configuration: &Path, at: u64) -> io::Result<Vec<(PathBuf, PathBuf)>> {
    let mut steps = Vec::new();
    for place in [workspace, configuration] {
        // an empty directory is no data, and a rename takes its place: an installation makes that of the configuration
        let stands = match fs::symlink_metadata(place) {
            Err(error) if error.kind() == ErrorKind::NotFound => false,
            stands => !stands?.is_dir() || fs::read_dir(place)?.next().is_some(),
        };
        if stands {
            steps.push((place.to_path_buf(), aside(place, at)));
        }
    }
    steps.extend([configuration, workspace].map(|place| (draft(place), place.to_path_buf())));
    Ok(steps)
}

fn put_marker(
    place: &Path,
    marker: &[u8],
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let draft = draft(place);
    let mut new = File::options();
    let new = new.write(true).create(true).truncate(true).mode(0o600);
    let put = new.open(&draft).and_then(|mut new| {
        new.write_all(marker)?;
        new.sync_all()?;
        rename(&draft, place)
    });
    put.inspect_err(|_| {
        let _ = fs::remove_file(&draft);
    })
}

// Renames within one directory, on the disk before the next step.
fn rename(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to).map_err(|error| {
        let (from, to) = (from.display(), to.display());
        io::Error::new(
            error.kind(),
            format!("cannot rename {from} to {to}: {error}"),
        )
    })?;
    // a share may refuse this for a directory, and the rename is made
    let _ = to.parent().map(|parent| File::open(parent)?.sync_all());
    Ok(())
}

fn refused(workspace: &Path, what: &str, file: &str) -> io::Error {
    let place = place(workspace);
    let place = place.display();
    io::Error::other(format!(
        "the marker of a restore at {place} {what}; restore the backup again with `factory restore {file}`"
    ))
}

// The marker of a restore that no engine has taken over. An engine that passed over one it cannot read would start the
// steps of the backup by itself, and beside one with no store it would begin with an empty one.
pub fn marker(workspace: &Path) -> io::Result<Option<Marker>> {
    let marker: Marker = match fs::read(place(workspace)) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        read => read
            .and_then(|marker| Ok(serde_json::from_slice(&marker)?))
            .map_err(|error| refused(workspace, &format!("cannot be read: {error}"), "<file>"))?,
    };
    match workspace::Store::stands(workspace) {
        true => Ok(Some(marker)),
        false => Err(refused(workspace, "has no store beside it", &marker.file)),
    }
}

// Takes the restored store, whose last commit is `head`, as the truth: records the restore with the stops of the steps
// that were in progress, and only then removes the marker, which an engine that ends in between finds again. A restore
// that was cut short may have left the store it replaces.
pub fn take_over(
    marker: Marker,
    head: &str,
    options: &Options,
    factory: &Factory<GitStore>,
) -> io::Result<()> {
    let unrecorded = |refusal| {
        let reason = failure(refusal).description;
        io::Error::other(format!("cannot record the restore of the store: {reason}"))
    };
    let Marker {
        at,
        file,
        commit,
        last_work,
    } = marker;
    if factory.state().map_err(unrecorded)?.restored != Some((at, file.clone())) {
        if commit != head {
            let other = "has another store beside it";
            return Err(refused(&options.workspace, other, &file));
        }
        let last_work = last_work.max(highest_work(&options.works)?).unwrap_or(0);
        let recorded = factory.record_restore(at, &file, last_work);
        recorded.map_err(unrecorded)?;
    }
    let place = place(&options.workspace);
    fs::remove_file(&place).map_err(|error| {
        let place = place.display();
        io::Error::other(format!(
            "cannot remove the marker of the restore at {place}: {error}"
        ))
    })
}

// The highest number of a work whose files lie here, where the executor of this machine or a store keeps them, also of
// one that the executor set aside as `w5.replaced-<time>`.
// shortcut: a work that was filed after the backup, and of which neither these files nor the marker tell, is not known:
// on a new machine none is. A new work gets its number and may take over its branch and its pull request; skip a
// thousand numbers after a restore once the owner lets the count leave some out
fn highest_work(works: &Path) -> io::Result<Option<u64>> {
    let told = |error: io::Error| {
        let place = works.display();
        io::Error::other(format!(
            "cannot read the works of the executor at {place}: {error}"
        ))
    };
    let entries = match fs::read_dir(works) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        entries => entries.map_err(told)?,
    };
    let mut highest = None;
    for entry in entries {
        let name = entry.map_err(told)?.file_name();
        let work = name.to_str().and_then(|name| name.split('.').next());
        highest = highest.max(work.and_then(work_number));
    }
    Ok(highest)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

    use domain::Event;
    use workspace::{Backup, Store};

    use super::*;
    use crate::LocalExecutor;
    use crate::server::start;

    const LOG: &str = "events.jsonl";
    const SETTING: &str = "engine.env";
    const AT: u64 = 1798365300;

    struct Places {
        root: PathBuf,
        workspace: PathBuf,
        configuration: PathBuf,
        file: String,
        // that of the last record in the backup
        commit: String,
        // the log and the setting of the store that is to be replaced, and those of the backup
        old: [String; 2],
        new: [String; 2],
    }

    impl Places {
        // A store of two records, and the backup of the first one, unpacked.
        fn unpacked(name: &str) -> Places {
            let root = std::env::temp_dir().join(format!("factory-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let (workspace, configuration) = (root.join("data/workspace"), root.join("config"));
            let store = Store::open(&workspace).unwrap();
            fs::create_dir(&configuration).unwrap();
            let filed = |id: u32, setting: &str| {
                let event = Event::StandingAnswerRemoved { id };
                store.record(&[], &[], &[event], "a record").unwrap();
                fs::write(configuration.join(SETTING), setting).unwrap();
                [
                    fs::read_to_string(workspace.join(LOG)).unwrap(),
                    setting.to_string(),
                ]
            };
            let new = filed(1, "new");
            let commit = store.head().unwrap();
            let file = root.join("copy.tar");
            let backup = Backup {
                path: &file,
                store: &workspace,
                record: 1,
                made: "2026-12-01T10:15:00Z",
                instance: "main",
                configuration: &configuration,
            };
            backup.make().unwrap();
            let old = filed(2, "old");
            drop(store);
            let places = Places {
                file: file.display().to_string(),
                root,
                workspace,
                configuration,
                commit,
                old,
                new,
            };
            places.unpack();
            places
        }

        fn unpack(&self) {
            let drafts = [&self.workspace, &self.configuration].map(|place| draft(place));
            let file = Path::new(&self.file);
            workspace::unpack(file, "main", &drafts[0], &drafts[1]).unwrap();
        }

        fn exchange(&self, at: u64) -> io::Result<Vec<String>> {
            self.exchange_by(at, rename)
        }

        fn exchange_by(
            &self,
            at: u64,
            rename: impl Fn(&Path, &Path) -> io::Result<()>,
        ) -> io::Result<Vec<String>> {
            let (file, commit) = (self.file.clone(), self.commit.clone());
            exchange(
                &self.workspace,
                &self.configuration,
                file,
                commit,
                at,
                rename,
            )
        }

        // what an exchange of that time set aside
        fn aside(&self, at: u64) -> [PathBuf; 2] {
            [&self.workspace, &self.configuration].map(|place| aside(place, at))
        }

        fn held(&self) -> [String; 2] {
            [
                fs::read_to_string(self.workspace.join(LOG)).unwrap(),
                fs::read_to_string(self.configuration.join(SETTING)).unwrap(),
            ]
        }

        // whether an engine starts here
        fn starts(&self) -> io::Result<()> {
            let options = Options {
                instance: "main".into(),
                workspace: self.workspace.clone(),
                works: self.root.join("works"),
                configuration: self.configuration.clone(),
                channel: self.root.join("run/engine.sock"),
            };
            let executor = self.root.join("run/executor.sock");
            let service = contracts::Service::new("executor", PathBuf::from("/nonexistent"));
            let state = self.root.join("state");
            let machine = LocalExecutor::from_env(executor, state, service, "main".into());
            let engine = start(options, machine.unwrap())?;
            engine.stop();
            engine.wait().map_err(io::Error::other)
        }
    }

    #[test]
    fn every_moment_of_a_restore_leaves_a_whole_store_or_an_engine_that_does_not_start() {
        // the marker, two directories aside and two into their places
        for done in 0..=5 {
            let places = Places::unpacked(&format!("restore-cut-{done}"));
            let made = Cell::new(0);
            let killed = catch_unwind(AssertUnwindSafe(|| {
                places.exchange_by(AT, |from, to| {
                    if made.get() == done {
                        // nothing comes after it, as no step is taken back either
                        resume_unwind(Box::new("killed"));
                    }
                    made.set(made.get() + 1);
                    rename(from, to)
                })
            }));
            assert_eq!((made.get(), killed.is_err()), (done, done < 5));
            let restored = |[log, setting]: [String; 2]| {
                let lines: Vec<_> = log.split_inclusive('\n').collect();
                assert!(lines[1].contains("\"event\":\"restored\""), "{log}");
                assert_eq!([lines[0], &setting], places.new);
            };
            match (done, places.starts()) {
                (0, Ok(())) => assert_eq!(places.held(), places.old),
                (5, Ok(())) => restored(places.held()),
                (1..5, Err(refused)) => {
                    let again = format!(
                        "; restore the backup again with `factory restore {}`",
                        places.file
                    );
                    assert!(refused.to_string().ends_with(&again), "{done}: {refused}");
                    // which ends it, and what the first one set aside stays as it was
                    if fs::exists(draft(&places.configuration)).unwrap() {
                        fs::remove_dir_all(draft(&places.configuration)).unwrap();
                    }
                    fs::remove_dir_all(draft(&places.workspace)).unwrap();
                    places.unpack();
                    let told = places.exchange(AT + 1).unwrap();
                    places.starts().unwrap();
                    restored(places.held());
                    let ([store, configuration], later) = (places.aside(AT), places.aside(AT + 1));
                    // the last one is the configuration of the backup, which the first exchange had put in place
                    let aside = match done {
                        1 => later.to_vec(),
                        2 => vec![store, later[1].clone()],
                        3 => vec![store, configuration],
                        _ => vec![store, configuration, later[1].clone()],
                    };
                    assert_eq!(
                        told,
                        aside
                            .iter()
                            .map(|path| path.display().to_string())
                            .collect::<Vec<_>>()
                    );
                    let log = fs::read_to_string(aside[0].join(LOG)).unwrap();
                    let setting = fs::read_to_string(aside[1].join(SETTING)).unwrap();
                    assert_eq!([log, setting], places.old);
                }
                (_, started) => panic!("after {done} steps: {started:?}"),
            }
            fs::remove_dir_all(places.root).unwrap();
        }
    }

    #[test]
    fn a_restore_that_cannot_make_every_rename_takes_back_the_ones_it_made() {
        let mut places = Places::unpacked("restore-back");
        let marker = place(&places.workspace);
        fs::remove_dir_all(draft(&places.workspace)).unwrap();
        // the second time one that no engine has taken over stands there
        for before in [None, Some("{\"last_work\":7}")] {
            if let Some(before) = before {
                fs::write(&marker, before).unwrap();
            }
            let refused = places.exchange(AT).unwrap_err().to_string();
            let told = format!(
                "cannot rename {0}.restoring to {0}: No such file or directory (os error 2); nothing was replaced",
                places.workspace.display()
            );
            assert_eq!(refused, told);
            assert_eq!(places.held(), places.old);
            assert_eq!(fs::read_to_string(&marker).ok().as_deref(), before);
            assert!(!draft(&marker).exists());
        }
        fs::remove_file(&marker).unwrap();
        places.starts().unwrap();

        // the disk fails from the third rename on, also for the step back
        fs::remove_dir_all(draft(&places.configuration)).unwrap();
        places.unpack();
        let made = Cell::new(0);
        let refused = places.exchange_by(AT, |from, to| {
            made.set(made.get() + 1);
            match made.get() {
                ..3 => rename(from, to),
                _ => Err(io::Error::other("the disk fails")),
            }
        });
        let told = "the disk fails, and then the disk fails; what was renamed stays there, and no engine starts until a backup is restored";
        assert_eq!(refused.unwrap_err().to_string(), told);
        let refused = places.starts().unwrap_err().to_string();
        assert!(refused.contains(" has no store beside it; "), "{refused}");
        let [store, _] = places.aside(AT);
        rename(&store, &places.workspace).unwrap();
        fs::remove_file(&marker).unwrap();

        // the owner gave the data and the configuration one directory, so the second rename takes the drafts along
        let data = places.workspace.parent().unwrap().to_path_buf();
        fs::write(data.join(SETTING), "old").unwrap();
        places.configuration = data;
        let _ = fs::remove_dir_all(draft(&places.workspace));
        places.unpack();
        let refused = places.exchange(AT).unwrap_err().to_string();
        assert!(refused.ends_with("; nothing was replaced"), "{refused}");
        assert_eq!(places.held(), places.old);
        assert!(!marker.exists());
        fs::remove_dir_all(places.root).unwrap();
    }
}
