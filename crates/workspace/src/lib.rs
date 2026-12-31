mod backup;
mod sha256;

use std::cell::Cell;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use domain::{Event, State};
use serde::{Deserialize, Serialize};

pub use backup::{Backup, Fault, Unfit, read as read_backup, unpack};
pub use sha256::Sha256;

const EVENTS_FILE: &str = "events.jsonl";
const FORMAT_FILE: &str = "format";
// The format of the store that this engine writes. Once it is on `main`, every change after which this engine, or the
// one before it, would read a log otherwise raises it: a new or another event, field or value, a stricter parser,
// another transition of the fold, and a stricter reading of a flow or of a harness configuration. The samples in
// `tests/format_1` and `tests/format_2` hold what this one reads, and what its fold makes of it.
pub(crate) const STORE_FORMAT: u32 = 2;
// The one before it, which this engine reads too. The first record of this engine raises such a store, and the commit
// before that record is the copy of the old form.
pub(crate) const OLDER_FORMAT: u32 = 1;
const LOCK_FILE: &str = "factory.lock";
// the message of the commit that begins a store and holds no log
const OPENING: &str = "record 0: open the store";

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
        Store::opened(root).map_err(|error| {
            let place = root.display();
            let told = format!("cannot open the store at {place}: {error}");
            io::Error::new(error.kind(), told)
        })
    }

    // Whether a store stands at the place, where `open` would make none. One that `open` refuses is there too.
    pub fn stands(root: &Path) -> bool {
        root.exists() && !matches!(look(root), Ok(None))
    }

    // The store is locked, read, and then refused or mended: one that is refused keeps every byte.
    fn opened(root: &Path) -> io::Result<Store> {
        let repository = root.join(".git");
        let lock_file = repository.join(LOCK_FILE);
        // no engine has owned a directory without the lock file, and the file itself would change one that is refused
        if root.exists() && !lock_file.exists() {
            look(root)?;
        }
        // no other user of the machine reads what the owner files; a directory that is there keeps its mode
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&repository)?;
        let lock = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&lock_file)?;
        take(&lock)?;
        // another directory may have taken the place of this one meanwhile, and the lock that left with it keeps no
        // engine out of that one
        let taken = lock.metadata()?;
        let stands = fs::metadata(&lock_file);
        if !stands.is_ok_and(|file| (file.dev(), file.ino()) == (taken.dev(), taken.ino())) {
            drop(lock);
            return Store::opened(root);
        }
        let store = Store {
            root: root.to_path_buf(),
            lock,
            torn: Cell::new(false),
        };
        let recorded = look(root)?.is_some();
        if !recorded {
            // also over what a first start left that was killed; a HEAD that a power cut left empty would stay so
            remove_locks(&repository)?;
            let _ = fs::remove_file(repository.join("HEAD"));
            store.git(&["init", "--quiet", "--initial-branch=main"])?;
        }
        // an attributes file among the files of a work or a skill changes no byte the store keeps: this one outranks it
        fs::create_dir_all(repository.join("info"))?;
        fs::write(
            repository.join("info/attributes"),
            "* -text -ident -filter -working-tree-encoding\n",
        )?;
        if recorded {
            // a record cut off before its commit never happened: its line and its files leave the working tree
            store.restore()?;
        } else {
            store.git(&["commit", "--quiet", "--allow-empty", "--message", OPENING])?;
            // Git syncs no HEAD, and one before 2.36 no reference; with an empty one the store opens no more
            for path in ["HEAD", "refs/heads/main"] {
                File::open(repository.join(path))?.sync_all()?;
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
        let format = fs::read(self.root.join(FORMAT_FILE));
        if let Err(error) = self.write_record(&log, files, removed, events, message) {
            // the line of a refused record leaves the log also where git cannot put the tree back
            let _ = log.set_len(length);
            // and so does the number of a raise
            let _ = format.and_then(|format| self.write_format(&format));
            self.torn.set(true);
            let _ = self.put_back();
            return Err(error);
        }
        // Git syncs no directory, so until this one is on the disk a power cut takes back the reference it renamed,
        // and with it a record the engine has answered for
        references.sync_all()?;
        // asked once the record is made: a failure here refuses nothing and leaves the revision untold
        Ok(self.head().ok())
    }

    // the commit of the last record
    pub fn head(&self) -> io::Result<String> {
        Ok(self.git(&["rev-parse", "HEAD"])?.trim().to_string())
    }

    // Until Git can put the tree back after a refused record, the store takes no record and reads no file: the next
    // record would keep what the refused one wrote, and a session would get it.
    fn put_back(&self) -> io::Result<()> {
        if self.torn.get() {
            self.restore()?;
            self.torn.set(false);
        }
        Ok(())
    }

    // Puts the working tree back to what the last record left; a repository and what an ignore file names go too.
    fn restore(&self) -> io::Result<()> {
        // No Git works in the store now: this engine has waited for each of its own, and one that an earlier engine
        // left would hold the lock of the store. So one that was killed left what stands here.
        remove_locks(&self.root.join(".git"))?;
        // After a power cut the index may be cut short, or vouch for a file that kept its length and its time and lost its
        // content. One made anew vouches for none.
        let anew = self.git(&["read-tree", "HEAD"]);
        // The hard reset removes each file whose time or staged content changed and writes it anew, for which a full disk
        // has no room. The reset of the index before it compares contents, so a log whose line is gone already is left
        // alone; with `--quiet` a Git before 2.36 compares nothing.
        let index = anew.and_then(|_| self.git(&["reset", "HEAD", "--", "."]));
        let clean = self.git(&["clean", "--quiet", "-ffdx"]);
        let reset = index.and_then(|_| self.git(&["reset", "--quiet", "--hard", "HEAD"]));
        clean.and(reset).map(drop)
    }

    // Each Git gets the lock as its input, of which it reads nothing: the lock falls as its last holder ends, so a Git
    // that outlives this engine keeps the next one out until it writes no more.
    fn git(&self, arguments: &[&str]) -> io::Result<String> {
        let output = git_output(&self.root, self.lock.try_clone()?.into(), arguments)?;
        String::from_utf8(output).map_err(io::Error::other)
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
        // once, with the first record or the raise
        let format = format!("{STORE_FORMAT}\n").into_bytes();
        if !fs::read(self.root.join(FORMAT_FILE)).is_ok_and(|held| held == format) {
            self.write_format(&format)?;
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
        self.git(&["add", "--all", "--force"])?;
        let message = format!("record {record}: {message}");
        let commit = self.git(&["commit", "--quiet", "--message", &message]);
        // a Git killed once it has made the commit refused nothing: the record is made where HEAD holds the new line
        commit.or_else(|error| {
            let unchanged = self.git(&["diff", "--quiet", "HEAD", "--", EVENTS_FILE]);
            unchanged.map_err(|_| error)
        })?;
        Ok(())
    }

    // Over the bytes that stand there: on a full disk a file written anew would stay cut, and no file be read until
    // there is room.
    fn write_format(&self, format: &[u8]) -> io::Result<()> {
        let mut file = OpenOptions::new();
        let file = file.create(true).write(true).truncate(false);
        file.open(self.root.join(FORMAT_FILE))?.write_all(format)
    }

    // each event with the number and the time of its record
    pub fn records(&self) -> io::Result<Vec<(u64, u64, Event)>> {
        match fs::read(self.root.join(EVENTS_FILE)) {
            Ok(log) => parsed(&log),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error),
        }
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
        let commits = self.git(&["rev-list", "--reverse", "HEAD"])?;
        let Some(commit) = commits.lines().nth(record as usize) else {
            return Ok(None);
        };
        // Git ends in one way for a file that is not there and for one that it cannot read, so the list tells which it is
        let listed = self.git(&["ls-tree", "-r", "-z", "--name-only", commit, "--", path])?;
        if listed.trim_end_matches('\0') != path {
            return Ok(None);
        }
        let blob = format!("{commit}:{path}");
        git_output(&self.root, Stdio::null(), &["cat-file", "blob", &blob]).map(Some)
    }

    pub fn list(&self, directory: &str) -> io::Result<Vec<String>> {
        let prefix = format!("{}/", checked(directory)?.display());
        let listing = self.git(&["ls-tree", "-r", "-z", "--name-only", "HEAD", "--", &prefix])?;
        Ok(listing
            .split('\0')
            .filter_map(|path| path.strip_prefix(&prefix))
            .map(str::to_string)
            .collect())
    }
}

// Takes the lock of the store, for which a start waits up to a second: the last Git of an engine that was killed holds
// it a moment longer.
fn take(lock: &File) -> io::Result<()> {
    let start = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) if start.elapsed() < Duration::from_secs(1) => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(TryLockError::WouldBlock) => {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "another engine owns it, or a Git that one left still writes in it",
                ));
            }
            Err(TryLockError::Error(error)) => {
                let told = format!("its lock cannot be taken: {error}");
                return Err(io::Error::new(error.kind(), told));
            }
        }
    }
}

// What the store in the directory tells, where one with a commit stands there and this engine may take it. Nothing here
// changes a byte.
pub fn look(root: &Path) -> io::Result<Option<State>> {
    seen(root).map_err(|error| match error.kind() {
        // of a fault of the store alone: a system or a Git that did not do its part has another kind
        io::ErrorKind::Other => {
            // A free place: `mv` would put the store into a directory that is there, and the engine that opens this one
            // again would remove it. With `-T` the command also moves nothing when it is given once more.
            let mut kept = root.with_added_extension("old");
            let mut next = 2;
            while fs::symlink_metadata(&kept).is_ok() {
                kept = root.with_added_extension(format!("old-{next}"));
                next += 1;
            }
            let (place, kept) = (root.display(), kept.display());
            io::Error::other(format!(
                "{error}; nothing in it was changed, and after `mv -T '{place}' '{kept}'` the engine starts with a new store"
            ))
        }
        _ => error,
    })
}

fn seen(root: &Path) -> io::Result<Option<State>> {
    // Read before Git looks for the commit: another first start may make the store meanwhile, and its commit comes
    // before its files. A reference of any name leads to a history, whatever HEAD names.
    let references = root.join(".git/refs");
    let mut empty = !root.join(".git/packed-refs").exists();
    if references.exists() {
        empty &= files(&references)?.iter().all(|path| is_lock(path));
    }
    for entry in fs::read_dir(root)? {
        empty &= entry?.file_name() == ".git";
    }
    let message = match git(root, &["log", "-1", "--format=%s"]) {
        // at most what a first start left that was killed before its record 0
        Err(error) if empty && error.kind() == io::ErrorKind::Other => return Ok(None),
        told => told?,
    };
    // the log of the last commit, since the file beside it may hold the line of a cut record; record 0 has none
    let events = match message.trim_end() {
        OPENING => Vec::new(),
        _ => {
            // before the log, whose form it tells
            let format = format_at(root, "HEAD")?;
            if !matches!(format, Some(OLDER_FORMAT | STORE_FORMAT)) {
                return Err(io::Error::other(match format {
                    Some(format) => format!(
                        "its format is {format}, and this engine reads {OLDER_FORMAT} and {STORE_FORMAT}: update the engine, or restore a backup of format {OLDER_FORMAT} or {STORE_FORMAT} with `factory restore <file>`"
                    ),
                    None => format!(
                        "it has no format version, so an early build or another program made it, and this engine reads formats {OLDER_FORMAT} and {STORE_FORMAT} alone"
                    ),
                }));
            }
            let log = format!("HEAD:{EVENTS_FILE}");
            let log = git_output(root, Stdio::null(), &["cat-file", "blob", &log])?;
            parsed(&log)?
        }
    };
    let events = events
        .iter()
        .map(|(record, at, event)| (*record, *at, event));
    let state = State::fold(events);
    match state.fault {
        Some((record, fault)) => Err(io::Error::other(format!("record {record}: {fault}"))),
        None => Ok(Some(state)),
    }
}

// The format of the store that the commit holds. Record 0 holds none, and no build before the first format wrote one.
fn format_at(root: &Path, commit: &str) -> io::Result<Option<u32>> {
    let listed = git(root, &["ls-tree", commit, "--", FORMAT_FILE])?;
    if listed.is_empty() {
        return Ok(None);
    }
    let format = format!("{commit}:{FORMAT_FILE}");
    let told = git(root, &["cat-file", "blob", &format])?;
    let told = told.trim_end();
    let unread = |_| {
        io::Error::other(format!(
            "its format is `{told}`, which this engine cannot read"
        ))
    };
    told.parse().map(Some).map_err(unread)
}

// The events of a log, each with the number and the time of its record.
fn parsed(log: &[u8]) -> io::Result<Vec<(u64, u64, Event)>> {
    let mut events = Vec::new();
    let records = serde_json::Deserializer::from_slice(log).into_iter::<Record>();
    for (record, number) in records.zip(1..) {
        let fault = |told: String| io::Error::other(format!("record {number}: {told}"));
        let record = record.map_err(|error| fault(error.to_string()))?;
        if record.record != number {
            let stands = record.record;
            return Err(fault(format!("record {stands} stands in its place")));
        }
        // the next record would take the number of this one, since it counts on from the last event
        if record.events.is_empty() {
            return Err(fault("it holds no event".into()));
        }
        let recorded = record.events.into_iter();
        events.extend(recorded.map(|event| (number, record.at, event)));
    }
    Ok(events)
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

// Removes every lock of Git in the directory and below it: one left there refuses each record, or ends the packing of
// the objects for good and says nothing. The lock of the engine stays.
fn remove_locks(directory: &Path) -> io::Result<()> {
    for path in files(directory)? {
        if is_lock(&path) && !path.ends_with(LOCK_FILE) {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

fn is_lock(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == "lock")
}

// The sum of the lengths of the regular files of the store, whose directory alone may be a link.
pub fn size(store: &Path) -> io::Result<u64> {
    length(&fs::canonicalize(store)?)
}

// What goes away meanwhile counts nothing: Git writes, packs and removes files as this reads.
fn length(path: &Path) -> io::Result<u64> {
    let measured = || {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_dir() {
            return Ok(if metadata.is_file() {
                metadata.len()
            } else {
                0
            });
        }
        fs::read_dir(path)?
            .map(|entry| length(&entry?.path()))
            .sum()
    };
    match measured() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
        measured => measured,
    }
}

// every file in the directory and below it
fn files(directory: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            found.extend(files(&entry.path())?);
        } else {
            found.push(entry.path());
        }
    }
    Ok(found)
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
        // a backup is read only into a repository with the hash of its store, which Git 3.0 would choose otherwise
        .env("GIT_DEFAULT_HASH", "sha1")
        .args(["-c", "commit.gpgsign=false"])
        // By itself Git syncs neither a loose object nor a reference, and a power cut left HEAD at an empty object. The
        // index stays out: `restore` makes it anew.
        .args(["-c", "core.fsync=loose-object,reference"])
        // shortcut: a Git before 2.36 knows this setting alone and syncs no reference. ext4 writes a file out where it
        // takes the place of another, so the maintenance leaves the reference there; sync the file in `record` once
        // such a Git keeps a store on a file system that does not
        .args(["-c", "core.fsyncObjectFiles=true"])
        .args(["-c", "gc.packRefs=false"])
        // the maintenance that a commit starts by itself would leave it, and the lock of the store, and write on
        // shortcut: the record that meets it, and every command with it, waits until Git has packed, about 4 s with a
        // log of 1 MB and 16 to 19 s with one of 5 to 6 MB; pack beside the records once an owner meets the pause
        .args(["-c", "gc.autoDetach=false"])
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
    let output = git_output(root, Stdio::null(), arguments)?;
    String::from_utf8(output).map_err(io::Error::other)
}

// A Git that read the store and refused is an error of the kind `Other`; one that did not come to it has another.
fn git_output(root: &Path, input: Stdio, arguments: &[&str]) -> io::Result<Vec<u8>> {
    let ran = git_command(root, arguments).stdin(input).output();
    let output = ran.map_err(|error| {
        let told = format!("git does not start: {error}");
        io::Error::new(error.kind(), told)
    })?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    // since 2.36 Git says this of the older setting at every call
    let deprecated = "warning: core.fsyncObjectFiles is deprecated; use core.fsync instead\n";
    let told = String::from_utf8_lossy(&output.stderr).replace(deprecated, "");
    let (kind, reason) = match output.status.code() {
        // what a loader or a shell ends with that could not run it
        Some(126 | 127) => (io::ErrorKind::NotFound, told),
        // Git reads no repository of another user. The lines below the first offer an exception, in a configuration
        // that this Git does not read.
        Some(_) if told.contains("safe.directory") => {
            let refusal = told.lines().next().unwrap_or_default();
            (io::ErrorKind::PermissionDenied, refusal.to_string())
        }
        Some(_) => (io::ErrorKind::Other, told),
        None => (io::ErrorKind::Interrupted, output.status.to_string()),
    };
    let (arguments, reason) = (arguments.join(" "), reason.trim());
    Err(io::Error::new(
        kind,
        format!("git {arguments} failed: {reason}"),
    ))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
    use std::sync::Barrier;

    use super::*;

    fn temporary(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("factory-store-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        path
    }

    const UNNUMBERED: &str = "it has no format version, so an early build or another program made it, and this engine reads formats 1 and 2 alone;";

    fn removed(id: u32) -> Event {
        Event::StandingAnswerRemoved { id }
    }

    // the number of each record the log holds, one event a record
    fn numbers(store: &Store) -> Vec<u64> {
        let records = store.records().unwrap();
        records.iter().map(|(record, ..)| *record).collect()
    }

    // the root and every path below it with its mode, the time of its last change and its content
    fn everything(root: &Path) -> BTreeMap<PathBuf, (u32, SystemTime, Vec<u8>)> {
        let mut found = BTreeMap::new();
        let mut paths = vec![root.to_path_buf()];
        while let Some(path) = paths.pop() {
            let metadata = fs::metadata(&path).unwrap();
            let mut content = Vec::new();
            if metadata.is_dir() {
                let entries = fs::read_dir(&path).unwrap();
                paths.extend(entries.map(|entry| entry.unwrap().path()));
            } else {
                content = fs::read(&path).unwrap();
            }
            found.insert(
                path,
                (metadata.mode(), metadata.modified().unwrap(), content),
            );
        }
        found
    }

    fn refusal(root: &Path) -> String {
        Store::open(root).err().unwrap().to_string()
    }

    // what a start tells that another owner keeps out
    fn held(root: &Path) -> String {
        format!(
            "cannot open the store at {}: another engine owns it, or a Git that one left still writes in it",
            root.display()
        )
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
    fn the_size_of_a_store_counts_its_files_alone_and_nothing_that_is_gone() {
        let root =
            std::env::temp_dir().join(format!("factory-workspace-size-{}", std::process::id()));
        fs::create_dir_all(root.join(".git/objects")).unwrap();
        fs::write(root.join("events.jsonl"), "12345").unwrap();
        fs::write(root.join(".git/objects/pack"), "123").unwrap();
        symlink(root.join("events.jsonl"), root.join("link")).unwrap();
        symlink(&root, root.join("loop")).unwrap();
        assert_eq!(size(&root).unwrap(), 8);
        // a store that the owner moved away and left a link to
        assert_eq!(size(&root.join("loop")).unwrap(), 8);
        assert_eq!(length(&root.join("gone")).unwrap(), 0);
        fs::remove_dir_all(root).unwrap();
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
    fn an_older_version_that_git_cannot_read_is_told_as_that_and_not_as_no_file() {
        let root = temporary("unreadable");
        let store = Store::open(&root).unwrap();
        let path = "works/w1/steps/plan.md";
        for (id, content) in [(1, "one"), (2, "two")] {
            let plan = [(path.to_string(), content.as_bytes().to_vec())];
            store.record(&plan, &[], &[removed(id)], "a plan").unwrap();
        }
        let object = |what: &str| {
            let object = git(&root, &["rev-parse", what]).unwrap();
            let (directory, name) = object.trim().split_at(2);
            root.join(".git/objects").join(directory).join(name)
        };
        // the content of the file, and the directory that lists it
        for (lost, reader) in [(path, "cat-file"), ("works/w1/steps", "ls-tree")] {
            let object = object(&format!("HEAD~1:{lost}"));
            let kept = fs::read(&object).unwrap();
            fs::remove_file(&object).unwrap();
            let told = store.read_at(1, path).unwrap_err().to_string();
            assert!(told.starts_with(&format!("git {reader} ")), "{told}");
            assert_eq!(store.read_at(2, path).unwrap().unwrap(), b"two");
            fs::write(&object, kept).unwrap();
            assert_eq!(store.read_at(1, path).unwrap().unwrap(), b"one");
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
    fn a_store_that_no_engine_takes_is_told_with_its_fault_and_stays_as_it_is() {
        let commit = |root: &Path, message: &str| {
            git(root, &["add", "--all"]).unwrap();
            let options = ["commit", "--quiet", "--allow-empty", "--message", message];
            git(root, &options).unwrap();
        };
        let made = |name: &str, repository: bool| {
            let root = temporary(name);
            fs::create_dir_all(&root).unwrap();
            if repository {
                git(&root, &["init", "--quiet", "--initial-branch=main"]).unwrap();
            }
            root
        };
        let mut cases = Vec::new();

        // the fault in the log of a store
        let line = |record: u64, event: &str| {
            format!("{{\"record\":{record},\"at\":5,\"events\":[{event}]}}\n")
        };
        let known = r#"{"event":"standing-answer-removed","id":1}"#;
        let first = line(1, known);
        for (name, format, log, fault) in [
            (
                "unknown-event",
                Some("1"),
                first.clone() + &line(2, r#"{"event":"work-paused","work":"w1"}"#),
                "record 2: unknown variant `work-paused`, expected one of `project-set`, ",
            ),
            (
                "proof",
                None,
                r#"{"record":1,"events":[{"event":"project-added","project":"shop"}]}"#.to_string()
                    + "\n",
                UNNUMBERED,
            ),
            ("unnumbered", None, first.clone(), UNNUMBERED),
            (
                "newer",
                Some("3"),
                "a log of another form\n".into(),
                "its format is 3, and this engine reads 1 and 2: update the engine, or restore a backup of format 1 or 2 with `factory restore <file>`;",
            ),
            (
                "word",
                Some("one"),
                first.clone(),
                "its format is `one`, which this engine cannot read;",
            ),
            (
                "no-time",
                Some("1"),
                format!("{{\"record\":1,\"events\":[{known}]}}\n"),
                "record 1: missing field `at` at line 1 column ",
            ),
            (
                "gap",
                Some("1"),
                first.clone() + &line(3, known),
                "record 2: record 3 stands in its place;",
            ),
            (
                "no-event",
                Some("1"),
                first.clone() + &line(2, ""),
                "record 2: it holds no event;",
            ),
            (
                "cut-line",
                Some("1"),
                first.clone() + &line(2, known)[..20],
                "record 2: EOF while parsing ",
            ),
            (
                "no-work",
                Some("1"),
                first.clone() + &line(2, r#"{"event":"work-ended","work":"w9"}"#),
                "record 2: no work `w9`;",
            ),
        ] {
            let root = made(name, true);
            commit(&root, OPENING);
            if let Some(format) = format {
                fs::write(root.join("format"), format!("{format}\n")).unwrap();
            }
            fs::write(root.join(EVENTS_FILE), log).unwrap();
            commit(&root, "record 1: by hand");
            // what the engine that wrote it had not recorded yet
            fs::write(root.join("notes.md"), "kept").unwrap();
            cases.push((root, fault));
        }

        // no store at all, or one that lost its commits
        let root = made("files", false);
        fs::write(root.join("notes.md"), "kept").unwrap();
        let no_store = "git log -1 --format=%s failed: fatal: not a git repository ";
        cases.push((root, no_store));
        let root = made("unborn-files", true);
        fs::write(root.join("notes.md"), "kept").unwrap();
        let no_commit = "git log -1 --format=%s failed: fatal: your current branch 'main' ";
        cases.push((root, no_commit));
        let root = made("foreign", true);
        fs::write(root.join("notes.md"), "kept").unwrap();
        commit(&root, "notes of the owner");
        fs::write(root.join("notes.md"), "not yet committed").unwrap();
        cases.push((root, UNNUMBERED));
        let root = made("no-branch", true);
        commit(&root, OPENING);
        fs::write(root.join(".git/refs/heads/main"), "").unwrap();
        let broken =
            "git log -1 --format=%s failed: fatal: your current branch appears to be broken;";
        cases.push((root, broken));
        // a history that HEAD does not lead to, with nothing beside the repository
        let root = made("elsewhere", true);
        commit(&root, OPENING);
        git(&root, &["branch", "--move", "trunk"]).unwrap();
        git(&root, &["symbolic-ref", "HEAD", "refs/heads/next"]).unwrap();
        let unborn = "git log -1 --format=%s failed: fatal: your current branch 'next' ";
        cases.push((root, unborn));
        let root = made("fetched", true);
        commit(&root, OPENING);
        git(&root, &["update-ref", "refs/remotes/origin/main", "HEAD"]).unwrap();
        git(&root, &["update-ref", "-d", "refs/heads/main"]).unwrap();
        cases.push((root, no_commit));
        let root = made("packed", true);
        commit(&root, OPENING);
        git(&root, &["pack-refs", "--all"]).unwrap();
        fs::remove_file(root.join(".git/HEAD")).unwrap();
        cases.push((root, no_store));

        for (root, fault) in cases {
            // a store that an engine owned holds its lock file, and the other directories have none
            for owned in [false, root.join(".git").exists()] {
                if owned {
                    // and one of a Git that was killed in it
                    for lock in [LOCK_FILE, "index.lock"] {
                        fs::write(root.join(".git").join(lock), "").unwrap();
                    }
                }
                let before = everything(&root);
                let told = refusal(&root);
                let place = format!("cannot open the store at {}: ", root.display());
                assert!(told.starts_with(&(place + fault)), "{told}");
                let may = format!(
                    "; nothing in it was changed, and after `mv -T '{0}' '{0}.old'` the engine starts with a new store",
                    root.display()
                );
                assert!(told.ends_with(&may), "{told}");
                assert!(everything(&root) == before, "{told}");
            }
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn a_store_holds_its_format_from_its_first_record_on() {
        let root = temporary("format");
        drop(Store::open(&root).unwrap());
        assert_eq!(git(&root, &["ls-tree", "-r", "HEAD"]).unwrap(), "");
        let store = Store::open(&root).unwrap();
        // the file is written once, with the first record
        let written = [1, 2].map(|id| {
            store.record(&[], &[], &[removed(id)], "a record").unwrap();
            let format = fs::metadata(root.join("format")).unwrap();
            format.modified().unwrap()
        });
        assert_eq!(written[0], written[1]);
        assert_eq!(store.read_at(0, "format").unwrap(), None);
        for record in [1, 2] {
            let format = store.read_at(record, "format").unwrap();
            assert_eq!(format.unwrap(), b"2\n", "record {record}");
        }
        drop(store);
        assert_eq!(numbers(&Store::open(&root).unwrap()), [1, 2]);
        fs::remove_dir_all(root).unwrap();
    }

    // A store of format 1 with the record 1, as the engine before this one left it.
    fn of_format_1(name: &str) -> PathBuf {
        let root = temporary(name);
        let store = Store::open(&root).unwrap();
        store.record(&[], &[], &[removed(1)], "first").unwrap();
        drop(store);
        fs::write(root.join("format"), "1\n").unwrap();
        let amend = ["commit", "--quiet", "--all", "--amend", "--no-edit"];
        git(&root, &amend).unwrap();
        root
    }

    #[test]
    fn the_first_record_raises_a_store_of_format_1_and_no_opening_does() {
        let root = of_format_1("raise");
        let read = |name: &str| fs::read_to_string(root.join(name)).unwrap();
        let first = git(&root, &["rev-parse", "HEAD"]).unwrap();
        let log = read(EVENTS_FILE);
        for _ in 0..2 {
            drop(Store::open(&root).unwrap());
            assert_eq!(git(&root, &["rev-parse", "HEAD"]).unwrap(), first);
            assert_eq!(
                (read("format"), read(EVENTS_FILE)),
                ("1\n".into(), log.clone())
            );
        }

        let store = Store::open(&root).unwrap();
        let written = [2, 3].map(|id| {
            store.record(&[], &[], &[removed(id)], "a record").unwrap();
            assert_eq!(read("format"), "2\n");
            let format = fs::metadata(root.join("format")).unwrap();
            format.modified().unwrap()
        });
        assert_eq!(written[0], written[1], "the second record wrote it again");
        assert!(read(EVENTS_FILE).starts_with(&log));
        // the commit before the raise is the copy of the old form
        assert_eq!(git(&root, &["rev-parse", "HEAD~2"]).unwrap(), first);
        for (record, format) in [(1, b"1\n"), (2, b"2\n"), (3, b"2\n")] {
            let held = store.read_at(record, "format").unwrap();
            assert_eq!(held.unwrap(), format, "record {record}");
        }
        drop(store);
        assert_eq!(numbers(&Store::open(&root).unwrap()), [1, 2, 3]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_raise_that_is_cut_off_leaves_a_store_of_format_1_which_the_next_record_raises() {
        let root = of_format_1("raise-cut");
        let format = || fs::read_to_string(root.join("format")).unwrap();
        let stands = |store: &Store, after: &str| {
            assert_eq!(numbers(store), [1], "{after}");
            assert_eq!(format(), "1\n", "{after}");
            assert_eq!(format_at(&root, "HEAD").unwrap(), Some(1), "{after}");
        };
        let store = Store::open(&root).unwrap();
        // ext4 may give a file made anew the inode of the one before it
        let place = || {
            let file = fs::metadata(root.join("format")).unwrap();
            (file.ino(), file.created().unwrap())
        };
        let before = place();
        let refused = |after: &str| {
            assert!(store.record(&[], &[], &[removed(2)], "raise").is_err());
            stands(&store, after);
            // on a full disk there is no room for another file in its place
            assert_eq!(place(), before, "{after}: Git wrote it anew");
        };
        // Git holds the number of the record in its index as the commit is refused
        hook(&root, "pre-commit", "exit 1");
        refused("a refused commit");
        // with no room for the index either, as in the test of the log below
        let no_room = "[ $1 = 1 ] || { touch -d @0 format; kill -KILL $PPID; }";
        hook(&root, "post-index-change", no_room);
        refused("a disk with no room");
        fs::remove_dir_all(root.join(".git/hooks")).unwrap();
        // it dies as it holds the locks of the branch
        let kill = "[ $1 != prepared ] || kill -KILL $PPID";
        hook(&root, "reference-transaction", kill);
        refused("a killed Git");
        fs::remove_dir_all(root.join(".git/hooks")).unwrap();
        drop(store);
        stands(&Store::open(&root).unwrap(), "a start after them");

        // what an engine leaves that is killed before the commit
        fs::write(root.join("format"), "2\n").unwrap();
        git(&root, &["add", "--all"]).unwrap();
        let store = Store::open(&root).unwrap();
        stands(&store, "a killed engine");
        store.record(&[], &[], &[removed(2)], "raise").unwrap();
        assert_eq!(format_at(&root, "HEAD").unwrap(), Some(2));
        // a file cut before it is written loses its room to another program
        fs::write(root.join("format"), "1\nrest").unwrap();
        store.write_format(b"2\n").unwrap();
        assert_eq!(format(), "2\nrest");
        drop(store);
        assert_eq!(numbers(&Store::open(&root).unwrap()), [1, 2]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_git_that_cannot_do_its_part_is_no_fault_of_the_store() {
        // the child this test starts below: an engine with another PATH
        if let Some(root) = std::env::var_os("FACTORY_TEST_PATH") {
            let reason = std::env::var("FACTORY_TEST_REASON").unwrap();
            let root = Path::new(&root);
            let place = format!("cannot open the store at {}: ", root.display());
            assert_eq!(refusal(root), place + &reason);
            return;
        }
        let root = temporary("no-git");
        let store = Store::open(&root).unwrap();
        store.record(&[], &[], &[removed(1)], "first").unwrap();
        drop(store);
        let path = std::env::var("PATH").unwrap();
        // the Git of the machine in a directory of another user
        let another =
            format!("export GIT_TEST_ASSUME_DIFFERENT_OWNER=1 PATH='{path}'; exec git \"$@\"");
        let foreign = format!(
            "git log -1 --format=%s failed: fatal: detected dubious ownership in repository at '{}'",
            fs::canonicalize(&root).unwrap().display()
        );
        for (git, reason) in [
            (
                None,
                "git does not start: No such file or directory (os error 2)",
            ),
            (
                Some("kill -KILL $$"),
                "git log -1 --format=%s failed: signal: 9 (SIGKILL)",
            ),
            (
                Some("echo 'git: error while loading shared libraries' >&2; exit 127"),
                "git log -1 --format=%s failed: git: error while loading shared libraries",
            ),
            (Some(&another), &foreign),
        ] {
            if let Some(git) = git {
                hook(&root, "git", git);
            }
            let before = everything(&root);
            let name = "tests::a_git_that_cannot_do_its_part_is_no_fault_of_the_store";
            let child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env("FACTORY_TEST_PATH", &root)
                .env("FACTORY_TEST_REASON", reason)
                .env("PATH", root.join(".git/hooks"))
                .output()
                .unwrap();
            let told = String::from_utf8_lossy(&child.stdout);
            assert!(child.status.success(), "{told}");
            assert!(everything(&root) == before);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_store_cut_before_its_record_0_gets_it_when_it_opens_again() {
        for (name, repository, left, gone) in [
            ("no-lock", false, &[][..], &[][..]),
            ("lock-alone", false, &[LOCK_FILE][..], &[]),
            // `git init` was killed on its way
            (
                "no-head",
                true,
                &[LOCK_FILE, "HEAD.lock", "config.lock"],
                &["HEAD", "config"],
            ),
            ("unborn", true, &[LOCK_FILE], &[]),
            // a power cut left it empty
            ("empty-head", true, &[LOCK_FILE, "HEAD"], &[]),
            // and here the commit of record 0
            (
                "uncommitted",
                true,
                &[LOCK_FILE, "HEAD.lock", "refs/heads/main.lock", "index.lock"],
                &[],
            ),
        ] {
            let root = temporary(name);
            fs::create_dir_all(root.join(".git")).unwrap();
            if repository {
                git(&root, &["init", "--quiet", "--initial-branch=main"]).unwrap();
            }
            for path in gone {
                fs::remove_file(root.join(".git").join(path)).unwrap();
            }
            for path in left {
                fs::write(root.join(".git").join(path), "").unwrap();
            }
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
        // a first start that was killed left no repository yet, and it is made here
        fs::create_dir_all(root.join(".git")).unwrap();
        let store = Store::open(&root).unwrap();
        store.record(&[], &[], &[removed(1)], "first").unwrap();
        drop(store);
        fs::remove_file(root.join(".git/HEAD")).unwrap();
        let told = refusal(&root);
        assert!(told.contains("fatal: not a git repository"), "{told}");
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
    fn a_lock_that_a_killed_git_left_refuses_no_open() {
        let root = temporary("locks");
        let store = Store::open(&root).unwrap();
        store.record(&[], &[], &[removed(1)], "first").unwrap();
        drop(store);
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
        let store = Store::open(&root).unwrap();
        for lock in &locks {
            assert!(!lock.exists(), "{}", lock.display());
        }
        store.record(&[], &[], &[removed(2)], "second").unwrap();
        assert_eq!(numbers(&store), [1, 2]);
        // the lock of the engine stays
        assert_eq!(refusal(&root), held(&root));
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_git_that_outlives_its_engine_keeps_the_next_one_out_until_it_ends() {
        // the child this test starts below: an engine that is killed inside a record
        if let Some(root) = std::env::var_os("FACTORY_TEST_OUTLIVED") {
            let store = Store::open(Path::new(&root)).unwrap();
            let _ = store.record(&[], &[], &[removed(1)], "first");
            return;
        }
        // for ten seconds at most, so that nothing runs on where this test fails
        let waits =
            "touch .git/runs; for turn in $(seq 200); do [ -e .git/go ] && exit; sleep 0.05; done";
        // `git init` takes the hook from here, so that it runs at record 0 as well
        let template = temporary("outlived-template");
        fs::create_dir_all(&template).unwrap();
        hook(&template, "pre-commit", waits);
        for (opened, log) in [
            (false, "record 0: open the store\n"),
            (true, "record 1: first\nrecord 0: open the store\n"),
        ] {
            let root = temporary("outlived");
            if opened {
                drop(Store::open(&root).unwrap());
                hook(&root, "pre-commit", waits);
            }
            let name = "tests::a_git_that_outlives_its_engine_keeps_the_next_one_out_until_it_ends";
            let mut engine = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env("FACTORY_TEST_OUTLIVED", &root)
                .env("GIT_TEMPLATE_DIR", template.join(".git"))
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            while !root.join(".git/runs").exists() {
                assert_eq!(engine.try_wait().unwrap(), None);
                thread::sleep(Duration::from_millis(10));
            }
            engine.kill().unwrap();
            engine.wait().unwrap();
            let before = everything(&root);
            assert_eq!(refusal(&root), held(&root));
            assert!(everything(&root) == before);
            // the next one waits already as the Git ends, and reads only then what it left
            let waiting = thread::scope(|scope| {
                let next = scope.spawn(|| Store::open(&root).ok());
                thread::sleep(Duration::from_millis(300));
                fs::write(root.join(".git/go"), "").unwrap();
                next.join().unwrap()
            });
            // a machine under load may need more than the second that one start waits
            let store = waiting.or_else(|| (0..10).find_map(|_| Store::open(&root).ok()));
            let told = git(&root, &["log", "--format=%s"]).unwrap();
            assert_eq!(told, log, "the Git made the record it was at, once");
            drop(store.unwrap());
            fs::remove_dir_all(root).unwrap();
        }
        fs::remove_dir_all(template).unwrap();
    }

    #[test]
    fn a_start_waits_a_moment_for_the_lock_of_an_engine_that_ends() {
        let root = temporary("ending");
        let store = Store::open(&root).unwrap();
        let ending = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            drop(store);
        });
        drop(Store::open(&root).unwrap());
        ending.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_start_that_waited_owns_the_store_that_took_the_place_of_the_one_it_waited_for() {
        let names = ["exchanged", "exchanged-aside", "exchanged-new"];
        let [root, aside, new] = names.map(temporary);
        for opened in [true, false] {
            let store = Store::open(&new).unwrap();
            store.record(&[], &[], &[removed(1)], "first").unwrap();
            drop(store);
            // a store that no engine has opened yet holds no lock file
            if !opened {
                fs::remove_file(new.join(".git").join(LOCK_FILE)).unwrap();
            }
            let old = Store::open(&root).unwrap();
            thread::scope(|scope| {
                let waiting = scope.spawn(|| Store::open(&root));
                thread::sleep(Duration::from_millis(100));
                fs::rename(&root, &aside).unwrap();
                fs::rename(&new, &root).unwrap();
                drop(old);
                let store = waiting.join().unwrap();
                // a machine under load may need more than the second that one start waits
                let store = store.or_else(|_| Store::open(&root)).unwrap();
                assert_eq!(numbers(&store), [1]);
                assert_eq!(refusal(&root), held(&root));
            });
            // and the one set aside is free
            drop(Store::open(&aside).unwrap());
            fs::remove_dir_all(&aside).unwrap();
            fs::remove_dir_all(&root).unwrap();
        }
    }

    #[test]
    fn a_lock_that_the_system_refuses_is_told_as_what_it_is() {
        let path = temporary("refused-lock");
        fs::write(&path, "").unwrap();
        // the descriptor of a path alone (`O_PATH`) takes no lock
        let mut options = OpenOptions::new();
        let file = options.read(true).custom_flags(0o10000000).open(&path);
        assert_eq!(
            take(&file.unwrap()).unwrap_err().to_string(),
            "its lock cannot be taken: Bad file descriptor (os error 9)"
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn of_two_first_starts_at_once_one_gets_the_store() {
        let roots = [1, 2, 3, 4].map(|turn| temporary(&format!("first-{turn}")));
        thread::scope(|scope| {
            for root in &roots {
                scope.spawn(move || {
                    let both = Barrier::new(2);
                    let open = || {
                        both.wait();
                        Store::open(root)
                    };
                    let (one, other) = thread::scope(|scope| {
                        let (one, other) = (scope.spawn(open), scope.spawn(open));
                        (one.join().unwrap(), other.join().unwrap())
                    });
                    let (store, refused) = match (one, other) {
                        (Ok(store), Err(refused)) | (Err(refused), Ok(store)) => (store, refused),
                        (Ok(_), Ok(_)) => panic!("two engines own the store"),
                        (Err(one), Err(other)) => {
                            panic!("no engine owns the store: {one}, {other}")
                        }
                    };
                    assert_eq!(refused.to_string(), held(root));
                    store.record(&[], &[], &[removed(1)], "first").unwrap();
                    assert_eq!(numbers(&store), [1]);
                });
            }
        });
        for root in roots {
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn the_maintenance_that_a_record_starts_has_ended_once_the_record_is_made() {
        let root = temporary("maintained");
        let store = Store::open(&root).unwrap();
        // Two packs of one size make it due: a Git before 2.54 goes by their number, a later one by their sizes. How many
        // loose objects do depends on the version and on the hash. The first pack holds the format too, and is larger.
        for id in [1, 2, 3] {
            store.record(&[], &[], &[removed(id)], "packed").unwrap();
            git(&root, &["repack", "--quiet", "-d"]).unwrap();
        }
        git(&root, &["config", "gc.autoPackLimit", "1"]).unwrap();
        hook(&root, "pre-auto-gc", "sleep 0.5; touch .git/slept");
        store.record(&[], &[], &[removed(4)], "fourth").unwrap();
        assert!(root.join(".git/slept").exists(), "the maintenance runs on");
        let counted = git(&root, &["count-objects"]).unwrap();
        assert!(counted.starts_with("0 objects"), "{counted}");
        store.record(&[], &[], &[removed(5)], "fifth").unwrap();
        assert_eq!(numbers(&store), [1, 2, 3, 4, 5]);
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
    fn a_git_killed_inside_a_record_refuses_that_record_alone() {
        let root = temporary("killed");
        let store = Store::open(&root).unwrap();
        // it dies once, as it holds the locks of the branch
        let kill =
            "[ $1 != prepared ] || { rm .git/hooks/reference-transaction; kill -KILL $PPID; }";
        hook(&root, "reference-transaction", kill);
        let refused = store.record(&[], &[], &[removed(1)], "first");
        let told = refused.unwrap_err().to_string();
        assert!(told.ends_with("failed: signal: 9 (SIGKILL)"), "{told}");
        assert!(numbers(&store).is_empty());
        store.record(&[], &[], &[removed(1)], "first").unwrap();
        assert_eq!(numbers(&store), [1]);
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_refused_record_leaves_no_line_in_the_log_where_git_cannot_put_the_tree_back() {
        let root = temporary("locked");
        let store = Store::open(&root).unwrap();
        store.record(&[], &[], &[removed(1)], "first").unwrap();
        // a directory in the place of its lock keeps Git from the index, as a disk with no room does
        fs::create_dir(root.join(".git/index.lock")).unwrap();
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
        fs::remove_dir(root.join(".git/index.lock")).unwrap();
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
        // ext4 may give a file made anew the inode of the one before it
        let place = || {
            let file = fs::metadata(root.join(EVENTS_FILE)).unwrap();
            (file.ino(), file.created().unwrap())
        };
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
        // while a directory stands in the place of its lock, Git cannot put the tree back either
        let lock = root.join(".git/index.lock");
        let refused = || {
            fs::create_dir(&lock).unwrap();
            let refused = store.record(&plan("two"), &[], &[removed(2)], "refused");
            assert!(refused.is_err());
            let read = store.read(path);
            assert!(read.is_err(), "the refused plan was read: {read:?}");
            fs::remove_dir(&lock).unwrap();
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
    fn a_second_owner_of_the_store_is_refused_and_changes_nothing() {
        let (root, link) = (temporary("owner"), temporary("owner-link"));
        let _ = fs::remove_file(&link);
        symlink(&root, &link).unwrap();
        let store = Store::open(&root).unwrap();
        store.record(&[], &[], &[removed(1)], "first").unwrap();
        // what the Git of the owner holds for a moment
        let lock = root.join(".git/index.lock");
        fs::write(&lock, "").unwrap();
        let before = everything(&root);
        for path in [&root, &link] {
            let start = Instant::now();
            assert_eq!(refusal(path), held(path));
            assert!(start.elapsed() >= Duration::from_secs(1));
        }
        assert!(everything(&root) == before);
        fs::remove_file(lock).unwrap();
        store.record(&[], &[], &[removed(2)], "second").unwrap();
        assert_eq!(numbers(&store), [1, 2]);
        drop(store);
        fs::remove_file(link).unwrap();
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
