use std::cell::Cell;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use domain::Event;
use serde::{Deserialize, Serialize};

const EVENTS_FILE: &str = "events.jsonl";
const LOCK_FILE: &str = "factory.lock";

#[derive(Serialize, Deserialize)]
struct Record {
    record: u64,
    // seconds since the Unix epoch, by the engine's clock
    at: u64,
    events: Vec<Event>,
}

pub struct Store {
    root: PathBuf,
    lock: File,
    // the tree still holds what a refused record wrote
    torn: Cell<bool>,
}

// closing the lock file frees the store only once no copy of its descriptor is left, and a child that another
// thread starts holds one from its fork to its exec
impl Drop for Store {
    fn drop(&mut self) {
        let _ = self.lock.unlock();
    }
}

impl Store {
    pub fn open(root: &Path) -> io::Result<Store> {
        // no other user of the machine reads what the owner files; a directory that is there keeps its mode
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(root)?;
        if !root.join(".git").exists() {
            git(root, &["init", "--quiet", "--initial-branch=main"])?;
        }
        let lock_file = root.join(".git").join(LOCK_FILE);
        // not emptied: an engine that is refused here leaves what the owner of the store wrote
        let lock = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&lock_file)?;
        lock.try_lock().map_err(|_| {
            io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("another engine owns the store at {}", root.display()),
            )
        })?;
        let store = Store {
            root: root.to_path_buf(),
            lock,
            torn: Cell::new(false),
        };
        // The file tells in which start of the machine the last owner ran. After another start no Git of that time
        // lives, so the locks a power cut left go; one made since may have its Git yet, and refuses the store.
        let boot = fs::read("/proc/sys/kernel/random/boot_id")?;
        if fs::read(&lock_file)? != boot {
            remove_locks(&root.join(".git"))?;
            fs::write(lock_file, boot)?;
        }
        // an attributes file among the files of a work or a skill changes no byte the store keeps: this one outranks it
        fs::create_dir_all(root.join(".git/info"))?;
        fs::write(
            root.join(".git/info/attributes"),
            "* -text -ident -filter -working-tree-encoding\n",
        )?;
        let recorded = git_command(root, &["rev-parse", "--verify", "--quiet", "HEAD"])
            .output()?
            .status
            .success();
        if recorded {
            // a record cut off before its commit never happened: its line and its files leave the working tree
            restore(root)?;
        } else {
            // also for a store whose engine was killed between `git init` and this commit
            git(
                root,
                &[
                    "commit",
                    "--quiet",
                    "--allow-empty",
                    "--message",
                    "record 0: open the store",
                ],
            )?;
            // Git syncs no HEAD, and one before 2.36 no reference; with an empty one the store opens no more
            for path in [".git/HEAD", ".git/refs/heads/main"] {
                File::open(root.join(path))?.sync_all()?;
            }
        }
        Ok(store)
    }

    pub fn record(
        &self,
        files: &[(String, Vec<u8>)],
        removed: &[String],
        events: &[Event],
        message: &str,
    ) -> io::Result<Option<String>> {
        self.put_back()?;
        // opened ahead: once Git made the commit, only a disk that fails refuses the record
        let references = File::open(self.root.join(".git/refs/heads"))?;
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.join(EVENTS_FILE))?;
        let length = log.metadata()?.len();
        if let Err(error) = self.write_record(&log, files, removed, events, message) {
            // the line of a refused record leaves the log also where git cannot put the tree back
            let _ = log.set_len(length);
            self.torn.set(true);
            let _ = self.put_back();
            return Err(error);
        }
        // Git syncs no directory, so until this one is on the disk a power cut takes back the reference it renamed,
        // and with it a record the engine has answered for
        references.sync_all()?;
        // asked once the record is made: a failure here refuses nothing and leaves the revision untold
        let revision = git(&self.root, &["rev-parse", "HEAD"]).ok();
        Ok(revision.map(|revision| revision.trim().to_string()))
    }

    // Until Git can put the tree back after a refused record, the store takes no record and reads no file: the next
    // record would keep what the refused one wrote, and a session would get it.
    fn put_back(&self) -> io::Result<()> {
        if self.torn.get() {
            restore(&self.root)?;
            self.torn.set(false);
        }
        Ok(())
    }

    fn write_record(
        &self,
        mut log: &File,
        files: &[(String, Vec<u8>)],
        removed: &[String],
        events: &[Event],
        message: &str,
    ) -> io::Result<()> {
        for path in removed {
            let target = self.root.join(checked(path)?);
            match fs::remove_file(&target) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
            // Git keeps no empty directory, and one left here stands in the way of a file of its name
            for directory in target.ancestors().skip(1) {
                if directory == self.root || fs::remove_dir(directory).is_err() {
                    break;
                }
            }
        }
        for (path, content) in files {
            let target = self.root.join(checked(path)?);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(target, content)?;
        }
        let record = self.records()?.last().map_or(0, |(record, ..)| *record) + 1;
        let at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs();
        let line = serde_json::to_string(&Record {
            record,
            at,
            events: events.to_vec(),
        })?;
        writeln!(log, "{line}")?;
        // an ignore file among the files of a work hides none of them from the store
        git(&self.root, &["add", "--all", "--force"])?;
        let commit = git(
            &self.root,
            &[
                "commit",
                "--quiet",
                "--message",
                &format!("record {record}: {message}"),
            ],
        );
        // a Git killed once it has made the commit refused nothing: the record is made where HEAD holds the new line
        commit.or_else(|error| {
            git(&self.root, &["diff", "--quiet", "HEAD", "--", EVENTS_FILE]).map_err(|_| error)
        })?;
        Ok(())
    }

    // each event with the number and the time of its record
    pub fn records(&self) -> io::Result<Vec<(u64, u64, Event)>> {
        let file = match File::open(self.root.join(EVENTS_FILE)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut records = Vec::new();
        for line in BufReader::new(file).lines() {
            let record: Record = serde_json::from_str(&line?)?;
            records.extend(
                record
                    .events
                    .into_iter()
                    .map(|event| (record.record, record.at, event)),
            );
        }
        Ok(records)
    }

    // A path the store cannot hold, a directory and a path through a file name no file.
    pub fn read(&self, path: &str) -> io::Result<Option<Vec<u8>>> {
        let Ok(path) = checked(path) else {
            return Ok(None);
        };
        self.put_back()?;
        match fs::read(self.root.join(path)) {
            Ok(content) => Ok(Some(content)),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound
                        | io::ErrorKind::IsADirectory
                        | io::ErrorKind::NotADirectory
                ) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    pub fn read_at(&self, record: u64, path: &str) -> io::Result<Option<Vec<u8>>> {
        if checked(path).is_err() {
            return Ok(None);
        }
        let commits = git(&self.root, &["rev-list", "--reverse", "HEAD"])?;
        let Some(commit) = commits.lines().nth(record as usize) else {
            return Ok(None);
        };
        let output = git_command(
            &self.root,
            &["cat-file", "blob", &format!("{commit}:{path}")],
        )
        .output()?;
        Ok(output.status.success().then_some(output.stdout))
    }

    pub fn list(&self, directory: &str) -> io::Result<Vec<String>> {
        let prefix = format!("{}/", checked(directory)?.display());
        let listing = git(
            &self.root,
            &["ls-tree", "-r", "-z", "--name-only", "HEAD", "--", &prefix],
        )?;
        Ok(listing
            .split('\0')
            .filter_map(|path| path.strip_prefix(&prefix))
            .map(str::to_string)
            .collect())
    }
}

fn checked(path: &str) -> io::Result<&Path> {
    let candidate = Path::new(path);
    // Git takes a `.git` for a repository of its own: it keeps no file under one and works inside it
    // shortcut: the names NTFS reads as `.git` (`git~1`, `.git.`) are refused by `git add` alone, with Git's
    // sentence; name them here and in the executor's listing once a session leaves one
    let plain = !path.is_empty()
        && candidate.components().all(|component| {
            matches!(component, Component::Normal(name) if !name.eq_ignore_ascii_case(".git"))
        });
    if plain {
        Ok(candidate)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("`{path}` is not a plain relative path outside `.git`"),
        ))
    }
}

// Puts the working tree back to what the last record left; a repository and what an ignore file names go too.
// The hard reset comes last: it also takes back what a `git add` that outlived its engine staged meanwhile.
fn restore(root: &Path) -> io::Result<()> {
    // After a power cut the index may be cut short, or vouch for a file that kept its length and its time and lost its
    // content. One made anew vouches for none.
    let anew = git(root, &["read-tree", "HEAD"]);
    // The hard reset removes each file whose time or staged content changed and writes it anew, for which a full disk
    // has no room. The reset of the index before it compares contents, so a log whose line is gone already is left
    // alone; with `--quiet` a Git before 2.36 compares nothing.
    let index = anew.and_then(|_| git(root, &["reset", "HEAD", "--", "."]));
    let clean = git(root, &["clean", "--quiet", "-ffdx"]);
    let reset = index.and_then(|_| git(root, &["reset", "--quiet", "--hard", "HEAD"]));
    clean.and(reset).map(drop)
}

// Removes every lock of Git in the directory and below it: one left there refuses each record, or ends the packing of
// the objects for good and says nothing. The lock of the engine stays.
fn remove_locks(directory: &Path) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        if entry.file_type()?.is_dir() {
            remove_locks(&entry.path())?;
        } else if name.as_encoded_bytes().ends_with(b".lock") && name != LOCK_FILE {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn git_command(root: &Path, arguments: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        // in the locale of the engine Git may speak in a charset other than UTF-8, which `git` below refuses
        .env("LC_ALL", "C")
        // the identity as variables: `-c user.name` gives way to the ones that the environment of the engine holds
        .env("GIT_AUTHOR_NAME", "factory")
        .env("GIT_AUTHOR_EMAIL", "factory@localhost")
        .env("GIT_COMMITTER_NAME", "factory")
        .env("GIT_COMMITTER_EMAIL", "factory@localhost")
        // the store syncs the files of its references, which the other format does not have
        .env("GIT_DEFAULT_REF_FORMAT", "files")
        .args(["-c", "commit.gpgsign=false"])
        // By itself Git syncs neither a loose object nor a reference, and a power cut left HEAD at an empty object. The
        // index stays out: `restore` makes it anew.
        .args(["-c", "core.fsync=loose-object,reference"])
        // shortcut: a Git before 2.36 knows this setting alone and syncs no reference. ext4 writes a file out where it
        // takes the place of another, so the maintenance leaves the reference there; sync the file in `record` once
        // such a Git keeps a store on a file system that does not
        .args(["-c", "core.fsyncObjectFiles=true"])
        .args(["-c", "gc.packRefs=false"])
        .args(arguments);
    // the repository is the one at the root or none: Git never works in that of a directory above
    let real = fs::canonicalize(root).ok();
    if let Some(above) = real.as_deref().and_then(Path::parent) {
        command.env("GIT_CEILING_DIRECTORIES", above);
    }
    // nor in one that the environment of the engine names: Git sets these for a hook and for `rebase --exec`,
    // and the host Git of the executor and of the scenarios leaves the same out
    for variable in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_COMMON_DIR",
    ] {
        command.env_remove(variable);
    }
    command
}

fn git(root: &Path, arguments: &[&str]) -> io::Result<String> {
    let output = git_command(root, arguments).output()?;
    if !output.status.success() {
        // since 2.36 Git says this of the older setting at every call
        let deprecated = "warning: core.fsyncObjectFiles is deprecated; use core.fsync instead\n";
        return Err(io::Error::other(format!(
            "git {} failed: {}",
            arguments.join(" "),
            String::from_utf8_lossy(&output.stderr)
                .replace(deprecated, "")
                .trim()
        )));
    }
    String::from_utf8(output.stdout).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    use super::*;

    fn temporary(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("factory-store-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        path
    }

    fn removed(id: u32) -> Event {
        Event::StandingAnswerRemoved { id }
    }

    // the number of each record the log holds, one event a record
    fn numbers(store: &Store) -> Vec<u64> {
        let records = store.records().unwrap();
        records.iter().map(|(record, ..)| *record).collect()
    }

    // What Git runs around the commit of each record from now on. A shell writes it: had this process written it,
    // one that another test starts meanwhile would hold it open, and Git could not run it.
    fn hook(root: &Path, name: &str, script: &str) {
        let write = r##"mkdir -p .git/hooks && cd .git/hooks &&
            printf '#!/bin/sh\n%s\n' "$2" > "$1" && chmod +x "$1""##;
        let mut shell = Command::new("sh");
        shell.args(["-c", write, "sh", name, script]);
        assert!(shell.current_dir(root).status().unwrap().success());
    }

    #[test]
    fn records_files_and_events_and_reads_every_version() {
        let root = temporary("versions");
        let store = Store::open(&root).unwrap();
        store
            .record(
                &[("works/w1/steps/plan.md".into(), b"one".to_vec())],
                &[],
                &[removed(1)],
                "first",
            )
            .unwrap();
        store
            .record(
                &[("works/w1/steps/plan.md".into(), b"two".to_vec())],
                &[],
                &[removed(2)],
                "second",
            )
            .unwrap();
        let records: Vec<(u64, Event)> = store
            .records()
            .unwrap()
            .into_iter()
            .map(|(record, _, event)| (record, event))
            .collect();
        assert_eq!(records, vec![(1, removed(1)), (2, removed(2))]);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let at = store.records().unwrap()[1].1;
        assert!(now - 5 <= at && at <= now, "{at} is no time of now");
        assert_eq!(
            store.read("works/w1/steps/plan.md").unwrap().unwrap(),
            b"two"
        );
        assert_eq!(
            store.read_at(1, "works/w1/steps/plan.md").unwrap().unwrap(),
            b"one"
        );
        assert_eq!(
            store.list("works/w1").unwrap(),
            vec!["steps/plan.md".to_string()]
        );
        store
            .record(
                &[],
                &["works/w1/steps/plan.md".into()],
                &[removed(3)],
                "third",
            )
            .unwrap();
        assert!(store.list("works/w1").unwrap().is_empty());
        assert_eq!(store.read("works/w1/steps/plan.md").unwrap(), None);
        assert_eq!(
            store.read_at(2, "works/w1/steps/plan.md").unwrap().unwrap(),
            b"two",
            "a removed file keeps its earlier versions"
        );
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn keeps_a_file_of_any_name_and_one_that_an_ignore_file_beside_it_names() {
        let root = temporary("names");
        let store = Store::open(&root).unwrap();
        let names = [".gitignore", "a \"b\".txt", "zażółć.png"];
        let files: Vec<(String, Vec<u8>)> = names
            .iter()
            .map(|name| (format!("works/w1/{name}"), b"*\n".to_vec()))
            .collect();
        store.record(&files, &[], &[removed(1)], "names").unwrap();
        assert_eq!(store.list("works/w1").unwrap(), names);
        assert_eq!(
            store.read_at(1, "works/w1/zażółć.png").unwrap().unwrap(),
            b"*\n"
        );
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_attributes_file_among_the_files_of_a_work_changes_no_byte_the_store_keeps() {
        let root = temporary("attributes");
        let store = Store::open(&root).unwrap();
        // a filter driver, as the environment of the engine may configure one
        git(&root, &["config", "filter.upper.clean", "tr a-z A-Z"]).unwrap();
        let attributes =
            b"* text eol=crlf ident filter=upper working-tree-encoding=UTF-16\n".to_vec();
        let notes = b"one\r\ntwo\n$Id: mine $\n".to_vec();
        store
            .record(
                &[
                    ("works/w1/steps/.gitattributes".into(), attributes),
                    ("works/w1/steps/notes.md".into(), notes.clone()),
                ],
                &[],
                &[removed(1)],
                "first",
            )
            .unwrap();
        assert_eq!(
            store
                .read_at(1, "works/w1/steps/notes.md")
                .unwrap()
                .unwrap(),
            notes
        );
        let refused = store.record(
            &[
                ("works/w1/steps/notes.md".into(), b"changed".to_vec()),
                ("works/../x".into(), Vec::new()),
            ],
            &[],
            &[removed(2)],
            "refused",
        );
        assert!(refused.is_err());
        assert_eq!(
            store.read("works/w1/steps/notes.md").unwrap().unwrap(),
            notes,
            "the rollback put other bytes back"
        );
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn refuses_a_path_that_leaves_the_store_and_records_nothing() {
        let root = temporary("escape");
        let store = Store::open(&root).unwrap();
        let outcome = store.record(
            &[("works/../../x".into(), Vec::new())],
            &[],
            &[removed(1)],
            "escape",
        );
        assert!(outcome.is_err());
        assert!(store.records().unwrap().is_empty());
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn refuses_a_path_through_a_git_directory_and_leaves_nothing_of_the_record() {
        let root = temporary("repository");
        let store = Store::open(&root).unwrap();
        for name in [".git", ".GIT"] {
            let outcome = store.record(
                &[
                    ("works/w1/steps/.gitignore".into(), b"*\n".to_vec()),
                    ("works/w1/steps/mock/index.html".into(), b"mock".to_vec()),
                    (
                        format!("works/w1/steps/mock/{name}/HEAD"),
                        b"ref: refs/heads/main\n".to_vec(),
                    ),
                ],
                &[],
                &[removed(1)],
                "a repository",
            );
            assert_eq!(
                outcome.map_err(|refusal| refusal.kind()),
                Err(io::ErrorKind::InvalidInput),
                "the store refuses {name} itself, before Git meets it"
            );
            assert!(store.records().unwrap().is_empty());
            let left: Vec<_> = fs::read_dir(&root)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert_eq!(left, [".git"], "the refused record left files, {name}");
        }
        store.record(&[], &[], &[removed(1)], "next").unwrap();
        assert_eq!(numbers(&store), [1], "the store records on");
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_directory_a_path_through_a_file_and_a_path_the_store_cannot_hold_are_no_file() {
        let root = temporary("no-file");
        let store = Store::open(&root).unwrap();
        store
            .record(
                &[("works/w1/steps/notes/a.md".into(), b"a".to_vec())],
                &[],
                &[removed(1)],
                "first",
            )
            .unwrap();
        for path in [
            "works/w1/steps/notes",
            "works/w1/steps/notes/a.md/x",
            "works/w1/../w1/steps/notes/a.md",
            "works/w1/steps/.git/HEAD",
        ] {
            assert_eq!(store.read(path).unwrap(), None, "{path}");
            assert_eq!(store.read_at(1, path).unwrap(), None, "{path}");
        }
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_file_takes_the_place_of_a_directory_whose_files_the_record_removes() {
        let root = temporary("replaced");
        let store = Store::open(&root).unwrap();
        store
            .record(
                &[
                    ("works/w1/steps/notes/a.md".into(), b"a".to_vec()),
                    ("works/w1/steps/deep/sub/b.md".into(), b"b".to_vec()),
                ],
                &[],
                &[removed(1)],
                "first",
            )
            .unwrap();
        store
            .record(
                &[
                    ("works/w1/steps/notes".into(), b"now a file".to_vec()),
                    ("works/w1/steps/deep".into(), b"this one too".to_vec()),
                ],
                &[
                    "works/w1/steps/notes/a.md".into(),
                    "works/w1/steps/deep/sub/b.md".into(),
                ],
                &[removed(2)],
                "second",
            )
            .unwrap();
        assert_eq!(
            store.list("works/w1").unwrap(),
            ["steps/deep", "steps/notes"]
        );
        assert_eq!(
            store.read("works/w1/steps/notes").unwrap().unwrap(),
            b"now a file"
        );
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_record_cut_before_its_commit_never_happened_once_the_store_opens_again() {
        let root = temporary("cut");
        let store = Store::open(&root).unwrap();
        store
            .record(
                &[("works/w1/steps/plan.md".into(), b"one".to_vec())],
                &[],
                &[removed(1)],
                "first",
            )
            .unwrap();
        drop(store);
        // what an engine killed between the line of the log and the commit leaves behind
        let cut = Record {
            record: 2,
            at: 0,
            events: vec![removed(2)],
        };
        let mut log = OpenOptions::new()
            .append(true)
            .open(root.join(EVENTS_FILE))
            .unwrap();
        writeln!(log, "{}", serde_json::to_string(&cut).unwrap()).unwrap();
        fs::write(root.join("works/w1/steps/plan.md"), "two").unwrap();
        fs::write(root.join("works/w1/steps/build.md"), "built").unwrap();
        git(&root, &["add", "--all", "--force"]).unwrap();
        // and a repository that an earlier store took into its working tree
        fs::create_dir_all(root.join("works/w1/steps/mock")).unwrap();
        git(&root.join("works/w1/steps/mock"), &["init", "--quiet"]).unwrap();

        let store = Store::open(&root).unwrap();
        assert_eq!(numbers(&store), [1]);
        assert_eq!(
            store.read("works/w1/steps/plan.md").unwrap().unwrap(),
            b"one"
        );
        assert_eq!(store.read("works/w1/steps/build.md").unwrap(), None);
        assert!(!root.join("works/w1/steps/mock").exists());
        store
            .record(
                &[("works/w1/steps/build.md".into(), b"built".to_vec())],
                &[],
                &[removed(2)],
                "second",
            )
            .unwrap();
        assert_eq!(
            store
                .read_at(2, "works/w1/steps/build.md")
                .unwrap()
                .unwrap(),
            b"built",
            "the commit of record 2 is commit 2"
        );
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_store_that_cannot_put_its_tree_back_does_not_open() {
        let root = temporary("stale");
        drop(Store::open(&root).unwrap());
        // the lock a git killed in the store left
        fs::write(root.join(".git/index.lock"), "").unwrap();
        assert!(Store::open(&root).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_store_cut_before_its_record_0_gets_it_when_it_opens_again() {
        let root = temporary("unborn");
        fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "--quiet", "--initial-branch=main"]).unwrap();
        let store = Store::open(&root).unwrap();
        store
            .record(
                &[("works/w1/steps/plan.md".into(), b"one".to_vec())],
                &[],
                &[removed(1)],
                "first",
            )
            .unwrap();
        assert_eq!(
            store.read_at(1, "works/w1/steps/plan.md").unwrap().unwrap(),
            b"one",
            "the commit of record 1 is commit 1"
        );
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_store_whose_repository_is_broken_never_works_in_a_repository_above_it() {
        let above = temporary("above");
        fs::create_dir_all(&above).unwrap();
        git(&above, &["init", "--quiet", "--initial-branch=main"]).unwrap();
        fs::write(above.join("kept.txt"), "committed").unwrap();
        git(&above, &["add", "--all"]).unwrap();
        git(&above, &["commit", "--quiet", "--message", "above"]).unwrap();
        fs::write(above.join("kept.txt"), "not yet committed").unwrap();
        let root = above.join("workspace");
        fs::create_dir_all(root.join(".git")).unwrap();
        assert!(Store::open(&root).is_err());
        assert_eq!(
            fs::read_to_string(above.join("kept.txt")).unwrap(),
            "not yet committed"
        );
        let log = git(&above, &["log", "--format=%s"]).unwrap();
        assert_eq!(log, "above\n");
        fs::remove_dir_all(above).unwrap();
    }

    #[test]
    fn the_git_of_the_store_works_in_no_repository_that_the_environment_names() {
        // the child this test starts below: an engine that opens its store and records
        if let Some(root) = std::env::var_os("FACTORY_TEST_STORE") {
            let store = Store::open(Path::new(&root)).unwrap();
            // the bytes of a file of the named repository, whose object could stand in for the store's own
            let files = [("works/w1/kept.txt".to_string(), b"committed".to_vec())];
            store.record(&files, &[], &[removed(1)], "first").unwrap();
            return;
        }
        let named = temporary("named");
        fs::create_dir_all(&named).unwrap();
        git(&named, &["init", "--quiet", "--initial-branch=main"]).unwrap();
        fs::write(named.join("kept.txt"), "committed").unwrap();
        git(&named, &["add", "--all"]).unwrap();
        git(&named, &["commit", "--quiet", "--message", "named"]).unwrap();
        fs::write(named.join("kept.txt"), "not yet committed").unwrap();
        // a store that was open before: the child puts its working tree back as it opens
        let root = temporary("naming");
        drop(Store::open(&root).unwrap());
        // its Git takes no language from the environment either
        let speaks = r#"echo "Git speaks $LC_ALL" >&2; [ "$LC_ALL" = C ]"#;
        hook(&root, "pre-commit", speaks);
        // what Git exports to a hook and to `rebase --exec`, and what a shell for dotfiles holds
        let name = "tests::the_git_of_the_store_works_in_no_repository_that_the_environment_names";
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name])
            .env("FACTORY_TEST_STORE", &root)
            .env("GIT_DIR", named.join(".git"))
            .env("GIT_WORK_TREE", &named)
            .env("GIT_INDEX_FILE", named.join(".git/index"))
            .env("GIT_OBJECT_DIRECTORY", named.join(".git/objects"))
            .env(
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                named.join(".git/objects"),
            )
            .env("GIT_COMMON_DIR", named.join(".git"))
            // and an identity: Git exports the author to a hook of `commit`, and a shell may hold all four
            .env("GIT_AUTHOR_NAME", "owner")
            .env("GIT_AUTHOR_EMAIL", "owner@localhost")
            .env("GIT_COMMITTER_NAME", "owner")
            .env("GIT_COMMITTER_EMAIL", "owner@localhost")
            .env("LC_ALL", "de_DE")
            .output()
            .unwrap();
        // the named repository is as it was: its file, its branch and its index
        assert_eq!(
            fs::read_to_string(named.join("kept.txt")).unwrap(),
            "not yet committed"
        );
        assert_eq!(git(&named, &["log", "--format=%s"]).unwrap(), "named\n");
        let status = git(&named, &["status", "--porcelain"]).unwrap();
        assert_eq!(status, " M kept.txt\n");
        // and the store recorded in its own, where every object of the record rests
        let told = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success(), "{told}");
        let log = git(&root, &["log", "--format=%s"]).unwrap();
        assert_eq!(log, "record 1: first\nrecord 0: open the store\n");
        // as the factory, whoever the environment names
        let signed = git(&root, &["log", "-1", "--format=%an <%ae> %cn <%ce>"]).unwrap();
        assert_eq!(
            signed,
            "factory <factory@localhost> factory <factory@localhost>\n"
        );
        let kept = git(&root, &["show", "HEAD:works/w1/kept.txt"]).unwrap();
        assert_eq!(kept, "committed");
        fs::remove_dir_all(named).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn git_syncs_every_object_of_a_record_and_the_reference_that_names_it() {
        // the child this test starts below: an engine that opens its store and records
        if let Some(root) = std::env::var_os("FACTORY_TEST_SYNCED") {
            let store = Store::open(Path::new(&root)).unwrap();
            let files = [("works/w1/steps/plan.md".to_string(), b"plan".to_vec())];
            store.record(&files, &[], &[removed(1)], "first").unwrap();
            return;
        }
        let root = temporary("synced");
        let trace = temporary("synced-trace");
        let name = "tests::git_syncs_every_object_of_a_record_and_the_reference_that_names_it";
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name])
            .env("FACTORY_TEST_SYNCED", &root)
            // the format whose files the store does not sync
            .env("GIT_DEFAULT_REF_FORMAT", "reftable")
            // where each Git tells how many files it synced; 2.43 does so and 2.36 does not
            .env("GIT_TRACE2_EVENT", &trace)
            .output()
            .unwrap();
        let told = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success(), "{told}");
        let synced: u64 = fs::read_to_string(&trace)
            .unwrap()
            .lines()
            .map(|event| serde_json::from_str::<serde_json::Value>(event).unwrap())
            .filter(|event| event["event"] == "counter" && event["name"] == "hardware-flush")
            .map(|event| event["count"].as_u64().unwrap())
            .sum();
        // `9 objects, 36 kilobytes`
        let counted = git(&root, &["count-objects"]).unwrap();
        let objects: u64 = counted.split(' ').next().unwrap().parse().unwrap();
        assert!(
            synced >= objects + 2,
            "{synced} syncs for {objects} objects and the two moves of the reference"
        );
        fs::remove_file(trace).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    // what the store itself synced on this thread: the path, and what the file, or `main` in a directory, held then
    thread_local!(static SYNCED: RefCell<Vec<(PathBuf, String)>> = const { RefCell::new(Vec::new()) });

    // takes the place of the `fsync` of the C library in this program; Git is another program and keeps the real one
    #[unsafe(no_mangle)]
    extern "C" fn fsync(descriptor: i32) -> i32 {
        let path = fs::read_link(format!("/proc/self/fd/{descriptor}")).unwrap();
        let held = fs::read_to_string(&path).or_else(|_| fs::read_to_string(path.join("main")));
        SYNCED.with_borrow_mut(|synced| synced.push((path, held.unwrap_or_default())));
        0
    }

    #[test]
    fn the_store_syncs_what_git_does_not_once_its_branch_names_the_record() {
        let root = temporary("answered");
        let store = Store::open(&root).unwrap();
        let place = |path| fs::canonicalize(root.join(".git").join(path)).unwrap();
        let head = (place("HEAD"), "ref: refs/heads/main\n".to_string());
        let opened = git(&root, &["rev-parse", "HEAD"]).unwrap();
        assert_eq!(SYNCED.take(), [head, (place("refs/heads/main"), opened)]);
        let revision = store.record(&[], &[], &[removed(1)], "first").unwrap();
        let recorded = revision.unwrap() + "\n";
        assert_eq!(SYNCED.take(), [(place("refs/heads"), recorded)]);
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_file_that_a_power_cut_left_with_its_length_and_its_time_alone_gets_its_content_back() {
        let root = temporary("power");
        let store = Store::open(&root).unwrap();
        store.record(&[], &[], &[removed(1)], "first").unwrap();
        drop(store);
        // Git compares the time of the last change as well, which a power cut keeps and no test can set
        git(&root, &["config", "core.trustctime", "false"]).unwrap();
        let mut log = OpenOptions::new()
            .write(true)
            .open(root.join(EVENTS_FILE))
            .unwrap();
        log.set_modified(UNIX_EPOCH).unwrap();
        git(&root, &["update-index", "--refresh"]).unwrap();
        // what ext4 keeps of a line whose bytes it had not yet written: its length, as zeros
        let length = log.metadata().unwrap().len();
        log.write_all(&vec![0; length as usize]).unwrap();
        log.set_modified(UNIX_EPOCH).unwrap();
        let store = Store::open(&root).unwrap();
        assert_eq!(numbers(&store), [1]);
        // and the index itself, cut short
        drop(store);
        fs::write(root.join(".git/index"), "").unwrap();
        let store = Store::open(&root).unwrap();
        store.record(&[], &[], &[removed(2)], "second").unwrap();
        assert_eq!(numbers(&store), [1, 2]);
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_locks_that_a_power_cut_left_go_as_the_store_opens() {
        let root = temporary("locks");
        drop(Store::open(&root).unwrap());
        let locks = [
            "index.lock",
            "HEAD.lock",
            "refs/heads/main.lock",
            "logs/HEAD.lock",
            "objects/maintenance.lock",
        ]
        .map(|lock| root.join(".git").join(lock));
        for lock in &locks {
            fs::write(lock, "").unwrap();
        }
        // the machine has started again since the store was open
        fs::write(root.join(".git").join(LOCK_FILE), "another start").unwrap();
        let store = Store::open(&root).unwrap();
        for lock in &locks {
            assert!(!lock.exists(), "{}", lock.display());
        }
        store.record(&[], &[], &[removed(1)], "first").unwrap();
        // the lock of the engine stays, and with it which start of the machine this is
        assert!(Store::open(&root).is_err());
        let told = fs::read(root.join(".git").join(LOCK_FILE)).unwrap();
        assert_eq!(told, fs::read("/proc/sys/kernel/random/boot_id").unwrap());
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    // a Git before 2.36 syncs no reference, and ext4 writes a new file out only where it takes the place of another
    #[test]
    fn the_maintenance_of_git_leaves_the_reference_whose_place_the_next_one_takes() {
        let root = temporary("maintenance");
        let store = Store::open(&root).unwrap();
        store.record(&[], &[], &[removed(1)], "first").unwrap();
        git(&root, &["gc", "--quiet"]).unwrap();
        assert!(root.join(".git/refs/heads/main").exists());
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_refused_record_leaves_no_line_in_the_log_where_git_cannot_put_the_tree_back() {
        let root = temporary("locked");
        let store = Store::open(&root).unwrap();
        store.record(&[], &[], &[removed(1)], "first").unwrap();
        // the lock a git killed in the store left
        fs::write(root.join(".git/index.lock"), "").unwrap();
        let refused = store.record(
            &[("works/w1/a.md".into(), b"a".to_vec())],
            &[],
            &[removed(2)],
            "second",
        );
        // the fault that Git names comes first
        let told = refused.unwrap_err().to_string();
        let fault = "git add --all --force failed: fatal: Unable to create ";
        assert!(told.starts_with(fault), "{told}");
        assert_eq!(numbers(&store), [1]);
        fs::remove_file(root.join(".git/index.lock")).unwrap();
        store.record(&[], &[], &[removed(2)], "second").unwrap();
        assert_eq!(numbers(&store), [1, 2]);
        assert!(
            store.list("works/w1").unwrap().is_empty(),
            "the file of the refused record entered a later one"
        );
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_refused_record_never_has_the_log_written_anew() {
        let root = temporary("refused");
        let store = Store::open(&root).unwrap();
        store.record(&[], &[], &[removed(1)], "first").unwrap();
        let place = || fs::metadata(root.join(EVENTS_FILE)).unwrap().ino();
        let before = place();
        // the index of Git holds the line as the commit is refused
        hook(&root, "pre-commit", "exit 1");
        assert!(store.record(&[], &[], &[removed(2)], "second").is_err());
        assert_eq!(numbers(&store), [1]);
        assert_eq!(
            place(),
            before,
            "Git removed the log and wrote another, for which a full disk has no room"
        );
        // With no room for the index either, the reset of it fails. Here every Git but the hard reset dies as it
        // writes the index, and the log gets another time, for which a hard reset writes it anew.
        let no_room = "[ $1 = 1 ] || { touch -d @0 events.jsonl; kill -KILL $PPID; }";
        hook(&root, "post-index-change", no_room);
        assert!(store.record(&[], &[], &[removed(2)], "second").is_err());
        assert_eq!((numbers(&store), place()), (vec![1], before));
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn what_a_refused_record_wrote_enters_no_later_record_and_reaches_no_reader() {
        let root = temporary("torn");
        let store = Store::open(&root).unwrap();
        let path = "works/w1/steps/plan.md";
        let plan = |content: &str| [(path.to_string(), content.as_bytes().to_vec())];
        store
            .record(&plan("one"), &[], &[removed(1)], "first")
            .unwrap();
        // while the lock that a killed Git left stands, Git cannot put the tree back either
        let lock = root.join(".git/index.lock");
        let refused = || {
            fs::write(&lock, "").unwrap();
            let refused = store.record(&plan("two"), &[], &[removed(2)], "refused");
            assert!(refused.is_err());
            let read = store.read(path);
            assert!(read.is_err(), "the refused plan was read: {read:?}");
            fs::remove_file(&lock).unwrap();
        };
        refused();
        store.record(&[], &[], &[removed(2)], "second").unwrap();
        assert_eq!(store.read_at(2, path).unwrap().unwrap(), b"one");
        refused();
        assert_eq!(store.read(path).unwrap().unwrap(), b"one");
        // a file of it that Git cannot remove enters none either
        hook(&root, "pre-commit", "chmod a-w works/w1; exit 1");
        let note = [("works/w1/note.md".to_string(), b"refused".to_vec())];
        assert!(store.record(&note, &[], &[removed(3)], "refused").is_err());
        hook(&root, "pre-commit", "exit 0");
        // refused, but for root, whose Git removes the file whatever the mode of its directory
        let _ = store.record(&[], &[], &[removed(3)], "third");
        let kept = store.list("works/w1").unwrap();
        fs::set_permissions(root.join("works/w1"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(kept, ["steps/plan.md"]);
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_record_whose_commit_git_made_is_made_whatever_fails_after_it() {
        let root = temporary("untold");
        let store = Store::open(&root).unwrap();
        // Git finds no repository after the commit and cannot tell its revision
        hook(&root, "post-commit", "mv .git/HEAD .git/kept");
        let made = store.record(&[], &[], &[removed(1)], "first");
        fs::rename(root.join(".git/kept"), root.join(".git/HEAD")).unwrap();
        assert!(made.is_ok(), "{made:?}");
        // the Git of the commit itself is killed after it
        hook(&root, "post-commit", "kill -KILL $PPID");
        let made = store.record(&[], &[], &[removed(2)], "second");
        assert!(made.is_ok(), "{made:?}");
        assert_eq!(numbers(&store), [1, 2]);
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_second_owner_of_the_store_is_refused() {
        let root = temporary("owner");
        let store = Store::open(&root).unwrap();
        assert!(Store::open(&root).is_err());
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_dropped_store_is_free_while_another_descriptor_of_its_lock_file_is_open() {
        let root = temporary("dropped");
        let store = Store::open(&root).unwrap();
        // what a child that another thread starts holds from its fork to its exec
        let copy = store.lock.try_clone().unwrap();
        drop(store);
        let store = Store::open(&root).unwrap();
        drop((store, copy));
        fs::remove_dir_all(root).unwrap();
    }
}
