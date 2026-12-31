// The backup file: one archive in the ustar form of POSIX with `manifest.json`, its checksum, the store as a bundle of Git
// and the files of the configuration, in this order.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::ops::Range;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::{OLDER_FORMAT, STORE_FORMAT, Sha256, Store, format_at, git, seen};

// the version of the form of the backup file
const FORMAT: u32 = 1;
const BLOCK: usize = 512;
const END: [u8; 2 * BLOCK] = [0; 2 * BLOCK];
const BUNDLE: &str = "workspace.bundle";

// A backup to be made.
pub struct Backup<'a> {
    pub path: &'a Path,
    pub store: &'a Path,
    // the last record of the store that it holds
    pub record: u64,
    // when that record was the last one, text of RFC 3339 in UTC to the second
    pub made: &'a str,
    pub instance: &'a str,
    pub configuration: &'a Path,
}

// Why no backup was made.
#[derive(Debug)]
pub enum Fault {
    // something stands at its path, or at the one where it is put together
    Taken(String),
    Misplaced(String),
    Failed(String),
}

impl From<io::Error> for Fault {
    fn from(error: io::Error) -> Fault {
        Fault::Failed(error.to_string())
    }
}

// Why a backup is not restored.
#[derive(Debug)]
pub enum Unfit {
    Invalid(String),
    TooNew(String),
    // that of this instance
    OfInstance(String),
    // this machine did not do its part
    Failed(String),
}

impl From<io::Error> for Unfit {
    fn from(error: io::Error) -> Unfit {
        match error.kind() {
            // what this file and Git tell of the content of a backup, and serde of a manifest
            ErrorKind::Other | ErrorKind::UnexpectedEof | ErrorKind::InvalidData => {
                Unfit::Invalid(error.to_string())
            }
            _ => Unfit::Failed(error.to_string()),
        }
    }
}

// what the manifest of any version tells
#[derive(Deserialize)]
struct Versions {
    format: u32,
    store_format: u32,
}

#[derive(Serialize, Deserialize)]
struct Manifest<'a> {
    format: u32,
    made: Cow<'a, str>,
    instance: Cow<'a, str>,
    store_format: u32,
    record: u64,
    files: Vec<Member<'a>>,
}

#[derive(Serialize, Deserialize)]
struct Member<'a> {
    path: Cow<'a, str>,
    bytes: u64,
    sha256: String,
}

impl Backup<'_> {
    // Makes the file and gives its length. It stands at its path from the first moment, so nothing that comes there
    // meanwhile is written over, and it is removed where the making fails. What took its place meanwhile is another's.
    pub fn make(&self) -> Result<u64, Fault> {
        self.check_place()?;
        // only the owner reads what he filed
        let mut new = OpenOptions::new();
        let file = new.write(true).create_new(true).mode(0o600).open(self.path);
        let file = claimed(self.path, file)?;
        let made = self.put_together(&file);
        let stands = leads_to(self.path, &file);
        if made.is_ok() && !stands {
            let told = "the file was removed or replaced meanwhile";
            return Err(Fault::Failed(told.into()));
        }
        if made.is_err() && stands {
            let _ = fs::remove_file(self.path);
        }
        made
    }

    fn check_place(&self) -> Result<(), Fault> {
        let path = self.path.display();
        // a slash or a dot behind the name asks for a directory
        let text = self.path.as_os_str().as_bytes();
        let name = self.path.file_name().map(OsStrExt::as_bytes);
        if !self.path.is_absolute() || !name.is_some_and(|name| text.ends_with(name)) {
            return Err(Fault::Misplaced(format!(
                "`{path}` is no absolute path of a file"
            )));
        }
        let target = resolved(self.path)?;
        let marker = self.store.with_file_name("restored");
        for (place, stands) in [
            // the next record would take the file into the store
            (self.store, "lies in the store of the factory"),
            // and the next backup into itself
            (
                self.configuration,
                "lies in the configuration of the factory",
            ),
            (&marker, "is the place where a restore leaves its marker"),
        ] {
            if resolved(place).is_ok_and(|place| target.starts_with(place)) {
                return Err(Fault::Misplaced(format!("`{path}` {stands}")));
            }
        }
        Ok(())
    }

    // Works in a directory beside the file, where the owner chose a place with room.
    // shortcut: the store stands there and in the file at once, so a backup needs room for two; leave a gap for the
    // manifest and have Git write the bundle behind it once an owner meets it
    fn put_together(&self, file: &File) -> Result<u64, Fault> {
        let mut partial = self.path.as_os_str().to_owned();
        partial.push(".partial");
        let partial = Path::new(&partial);
        claimed(partial, DirBuilder::new().mode(0o700).create(partial))?;
        let directory = File::open(partial).inspect_err(|_| {
            let _ = fs::remove_dir(partial);
        })?;
        // the way to this directory also where another one takes its name
        let open = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
        let place = open.canonicalize();
        let written = self.write(file, &open);
        if leads_to(partial, &directory) {
            let _ = fs::remove_dir_all(partial);
        }
        written.map_err(|fault| match (fault, place) {
            // Git tells the whole path of its files, which only the words around its error may repeat
            (Fault::Failed(error), Ok(place)) => {
                Fault::Failed(error.replace(&*place.to_string_lossy(), "."))
            }
            (fault, _) => fault,
        })
    }

    fn write(&self, mut file: &File, partial: &Path) -> Result<u64, Fault> {
        // before Git, which may take minutes for the store
        let settings = self.settings()?;
        if settings.iter().any(|(_, path)| leads_to(path, file)) {
            let path = self.path.display();
            return Err(Fault::Misplaced(format!(
                "`{path}` lies in the configuration of the factory, behind a link of it"
            )));
        }
        let mut members = vec![(BUNDLE.to_string(), partial.join(BUNDLE))];
        for (at, (name, path)) in settings.into_iter().enumerate() {
            // a copy, since the owner may write a file between its checksum and its way into the archive
            let copy = partial.join(at.to_string());
            let copied = File::open(&path)
                .and_then(|mut file| io::copy(&mut file, &mut File::create(&copy)?));
            copied.map_err(|error| {
                let place = path.display();
                io::Error::other(format!("cannot copy the file {place}: {error}"))
            })?;
            members.push((name, copy));
        }
        let store = self.store.to_str();
        let store = store.ok_or_else(|| io::Error::other("the path of the store is not UTF-8"))?;
        // A bundle takes a branch and no bare commit, so the branch of a clone goes back to the last record of the
        // backup. The clone borrows the objects of the store, which only gains commits, while the engine records on.
        git(
            partial,
            &["clone", "--quiet", "--bare", "--shared", store, "store.git"],
        )?;
        // named to Git, which else refuses a clone on a share that shows its files under another owner
        let clone = "--git-dir=store.git";
        let commits = git(partial, &[clone, "rev-list", "--reverse", "main"])?;
        let commit = commits.lines().nth(self.record as usize);
        let commit = commit
            .ok_or_else(|| io::Error::other(format!("the store has no record {}", self.record)))?;
        git(partial, &[clone, "update-ref", "refs/heads/main", commit])?;
        git(partial, &[clone, "bundle", "create", BUNDLE, "main"])?;

        let mut files = Vec::new();
        for (path, content) in &members {
            let (bytes, sha256) = summed(&mut File::open(content)?)?;
            files.push(Member {
                path: path.into(),
                bytes,
                sha256,
            });
        }
        let manifest = Manifest {
            format: FORMAT,
            made: self.made.into(),
            instance: self.instance.into(),
            // record 0 holds none, and every format begins with it
            store_format: format_at(self.store, commit)?.unwrap_or(STORE_FORMAT),
            record: self.record,
            files,
        };
        let told = serde_json::to_vec_pretty(&manifest).map_err(io::Error::from)?;
        let sum = checksum(&told)?;
        append(
            &mut file,
            "manifest.json",
            told.len() as u64,
            &mut &told[..],
        )?;
        append(
            &mut file,
            "manifest.sha256",
            sum.len() as u64,
            &mut sum.as_bytes(),
        )?;
        for (member, (_, content)) in manifest.files.iter().zip(&members) {
            let mut content = File::open(content)?;
            append(&mut file, &member.path, member.bytes, &mut content)?;
        }
        file.write_all(&END)?;
        file.sync_all()?;
        // a share may refuse this for a directory, and the file is whole
        let _ = self
            .path
            .parent()
            .map(|parent| File::open(parent)?.sync_all());
        Ok(file.metadata()?.len())
    }

    // every file of the configuration with its name in the archive, in the order of the names
    fn settings(&self) -> io::Result<Vec<(String, PathBuf)>> {
        let mut found = Vec::new();
        regular_files(self.configuration, &mut found).map_err(|error| {
            let place = self.configuration.display();
            io::Error::other(format!("cannot read the configuration at {place}: {error}"))
        })?;
        found.sort();
        let named = found.into_iter().map(|path| {
            let below = path.strip_prefix(self.configuration);
            let below = below.map_err(io::Error::other)?.to_str().ok_or_else(|| {
                io::Error::other(format!("the name of {} is not UTF-8", path.display()))
            })?;
            Ok((format!("configuration/{below}"), path))
        });
        named.collect()
    }
}

// Checks the whole backup and builds the store and the configuration it holds in the two directories, where nothing may
// stand. The store stays locked until the caller lets it go. Where the backup is refused, what was built is the caller's
// to remove.
pub fn unpack(
    file: &Path,
    instance: &str,
    store: &Path,
    configuration: &Path,
) -> Result<Store, Unfit> {
    let mut archive = BufReader::new(File::open(file)?);
    // no other user of the machine reads what the owner filed
    let mut private = DirBuilder::new();
    private.recursive(true).mode(0o700);
    for directory in [store, configuration] {
        let made = private.create(directory);
        made.map_err(|error| Unfit::Failed(format!("{}: {error}", directory.display())))?;
    }
    let mut manifest = Vec::new();
    // the members that are still to come, once the manifest is read
    let mut listed: Option<BTreeMap<String, Member>> = None;
    let mut unfit = None;
    let whole = read(&mut archive, |name, bytes, content| {
        let refused = |told: String| Err(io::Error::other(told));
        let Some(listed) = &mut listed else {
            match name {
                "manifest.json" => {
                    content.read_to_end(&mut manifest)?;
                }
                "manifest.sha256" => {
                    let mut told = Vec::new();
                    content.read_to_end(&mut told)?;
                    if told != checksum(&manifest)?.as_bytes() {
                        return refused("the checksum of `manifest.json` does not hold".into());
                    }
                    match listing(&manifest, instance) {
                        Ok(members) => listed = Some(members),
                        Err(told) => {
                            unfit = Some(told);
                            // ends the reading, and `unfit` is what counts
                            return refused(String::new());
                        }
                    }
                }
                _ => return refused(format!("`{name}` stands before the manifest")),
            }
            return Ok(());
        };
        let Some(member) = listed.remove(name) else {
            return refused(format!("the manifest lists no member `{name}`"));
        };
        let place = match name.strip_prefix("configuration/") {
            Some(below) => configuration.join(below),
            None if name == BUNDLE => store.join(BUNDLE),
            None => return refused(format!("`{name}` is no member of a backup")),
        };
        private.create(place.parent().unwrap_or(store))?;
        let mut new = OpenOptions::new();
        let mut new = new.write(true).create_new(true).mode(0o600).open(&place)?;
        // `read` tells of one that is cut short
        if io::copy(content, &mut new)? == bytes
            && summed(&mut File::open(&place)?)? != (member.bytes, member.sha256)
        {
            return refused(format!(
                "the length or the checksum of `{name}` does not hold"
            ));
        }
        Ok(())
    });
    if let Some(unfit) = unfit {
        return Err(unfit);
    }
    whole?;
    let missing = match listed {
        None => Some("manifest.sha256".into()),
        Some(listed) => listed.into_keys().next(),
    };
    let missing = missing.or_else(|| (!store.join(BUNDLE).exists()).then(|| BUNDLE.into()));
    if let Some(missing) = missing {
        return Err(Unfit::Invalid(format!("the member `{missing}` is missing")));
    }

    // the checksum of the bundle holds, so what fails but for the reading of it is not the fault of the backup
    let failed = |error: io::Error| Unfit::Failed(error.to_string());
    git(store, &["init", "--quiet", "--initial-branch=main"]).map_err(failed)?;
    // within the repository, as Git 2.46.0 crashes outside of one
    git(store, &["bundle", "list-heads", BUNDLE])?;
    let fetch = ["fetch", "--quiet", "--update-head-ok", BUNDLE, "main:main"];
    git(store, &fetch).map_err(failed)?;
    fs::remove_file(store.join(BUNDLE))?;
    // but for a log that this engine cannot read, on which it would not start
    seen(store).map_err(|error| match error.into() {
        Unfit::Invalid(told) => Unfit::Invalid(format!("its store cannot be read: {told}")),
        unfit => unfit,
    })?;
    let opened = Store::open(store).map_err(failed)?;
    // Git syncs no HEAD, and the working tree is made anew from the commits
    sync(&store.join(".git"))?;
    sync(configuration)?;
    Ok(opened)
}

// The members that the manifest lists behind its checksum, where the backup is one for this instance and in a form that
// this engine reads.
fn listing(manifest: &[u8], instance: &str) -> Result<BTreeMap<String, Member<'static>>, Unfit> {
    let unread = |error| Unfit::Invalid(format!("its manifest cannot be read: {error}"));
    let versions: Versions = serde_json::from_slice(manifest).map_err(unread)?;
    if versions.format > FORMAT || versions.store_format > STORE_FORMAT {
        return Err(Unfit::TooNew(format!(
            "its format is {} and that of its store {}, and this one reads format {FORMAT} with a store of format {OLDER_FORMAT} or {STORE_FORMAT}: update the engine first",
            versions.format, versions.store_format
        )));
    }
    let manifest: Manifest = serde_json::from_slice(manifest).map_err(unread)?;
    if manifest.instance != instance {
        return Err(Unfit::OfInstance(manifest.instance.into_owned()));
    }
    let files = manifest.files.into_iter();
    Ok(files
        .map(|member| (member.path.to_string(), member))
        .collect())
}

// the length of the content and its checksum
fn summed(content: &mut impl Read) -> io::Result<(u64, String)> {
    let mut sum = Sha256::default();
    let bytes = io::copy(content, &mut sum)?;
    Ok((bytes, sum.hex()))
}

// what `manifest.sha256` holds for the manifest
fn checksum(mut manifest: &[u8]) -> io::Result<String> {
    Ok(format!("{}\n", summed(&mut manifest)?.1))
}

// brings the directory with all that is below it to the disk
fn sync(directory: &Path) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        match entry.file_type()?.is_dir() {
            true => sync(&entry.path())?,
            false => File::open(entry.path())?.sync_all()?,
        }
    }
    File::open(directory)?.sync_all()
}

fn claimed<T>(path: &Path, made: io::Result<T>) -> Result<T, Fault> {
    made.map_err(|error| match error.kind() {
        ErrorKind::AlreadyExists => {
            Fault::Taken(format!("something stands at `{}` already", path.display()))
        }
        _ => error.into(),
    })
}

// Whether this file or directory, which is open, still stands at the path. While it is open no other gets its number.
fn leads_to(path: &Path, file: &File) -> bool {
    let (Ok(there), Ok(own)) = (fs::metadata(path), file.metadata()) else {
        return false;
    };
    (there.dev(), there.ino()) == (own.dev(), own.ino())
}

// The path with no link in it, also of a file that is not there yet.
fn resolved(path: &Path) -> io::Result<PathBuf> {
    path.canonicalize().or_else(|error| {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(error);
        };
        Ok(parent.canonicalize()?.join(name))
    })
}

// The regular files in the directory and below it. A link counts as what it leads to: an owner may keep his settings
// elsewhere. A directory that a link puts into itself ends in the refusal of the system.
fn regular_files(directory: &Path, found: &mut Vec<PathBuf>) -> io::Result<()> {
    let entries = match fs::read_dir(directory) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    for entry in entries {
        let path = entry?.path();
        match fs::metadata(&path) {
            Ok(entry) if entry.is_dir() => regular_files(&path, found)?,
            Ok(entry) if entry.is_file() => found.push(path),
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            // a socket and its like, and a link that leads nowhere, as an editor leaves one beside an open file
            _ => {}
        }
    }
    Ok(())
}

fn append(
    archive: &mut impl Write,
    name: &str,
    bytes: u64,
    content: &mut impl Read,
) -> io::Result<()> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.map_err(io::Error::other)?.as_secs();
    // shortcut: ustar holds a member of less than 8 GiB, so a larger store has no backup; write the length into an
    // extended header of POSIX once a store comes near that
    let header = header(name, bytes, now).ok_or_else(|| {
        io::Error::other(format!(
            "the archive cannot hold `{name}` with {bytes} bytes: the name or the length is past its form"
        ))
    })?;
    archive.write_all(&header)?;
    io::copy(content, archive)?;
    archive.write_all(&END[..padding(bytes)])
}

// what fills the last block of a member
fn padding(bytes: u64) -> usize {
    (bytes as usize).wrapping_neg() % BLOCK
}

// The header of a regular file that its owner alone reads, or none where the form does not hold the name or a number.
fn header(name: &str, bytes: u64, at: u64) -> Option<[u8; BLOCK]> {
    // a longer name is parted at a slash
    let (before, last) = match name.len() {
        ..=100 => ("", name),
        _ => name
            .match_indices('/')
            .map(|(slash, _)| (&name[..slash], &name[slash + 1..]))
            .find(|(before, last)| before.len() <= 155 && last.len() <= 100)?,
    };
    let octal = |number| Some(format!("{number:011o}\0")).filter(|digits| digits.len() == 12);
    let (bytes, at) = (octal(bytes)?, octal(at)?);
    let mut header = [0; BLOCK];
    for (place, field) in [
        (0, last),
        // the mode, the user and the group
        (100, "0000600\0"),
        (108, "0000000\0"),
        (116, "0000000\0"),
        (124, &bytes),
        (136, &at),
        // the checksum counts its own field as spaces
        (148, "        "),
        (156, "0"),
        (257, "ustar\0"),
        (263, "00"),
        (345, before),
    ] {
        header[place..place + field.len()].copy_from_slice(field.as_bytes());
    }
    let sum: u32 = header.iter().map(|byte| u32::from(*byte)).sum();
    header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    Some(header)
}

// Reads the archive of a backup and gives each member to `each` with its name, its length and its content as it goes
// by. It refuses an archive that is cut short, maybe only once `each` has had the part that is there, and one with
// anything but regular files as `append` writes them, each once and at a path that stays inside. What the members hold is
// for the manifest to tell.
pub fn read(
    archive: &mut impl Read,
    mut each: impl FnMut(&str, u64, &mut dyn Read) -> io::Result<()>,
) -> io::Result<()> {
    let mut names = BTreeSet::new();
    let mut block = [0; BLOCK];
    loop {
        fill(archive, &mut block)?;
        if block == [0; BLOCK] {
            // two empty blocks end an archive
            fill(archive, &mut block)?;
            return match block == [0; BLOCK] {
                true => Ok(()),
                false => Err(io::Error::other("the archive goes on behind its end")),
            };
        }
        let text = |field: Range<usize>| {
            let field = block[field].split(|byte| *byte == 0).next();
            str::from_utf8(field.unwrap_or_default()).unwrap_or_default()
        };
        // no header holds a number as high as the one that stands for none here
        let number = |field| u64::from_str_radix(text(field), 8).unwrap_or(u64::MAX);
        let (before, last) = (text(345..500), text(0..100));
        let name = match before {
            "" => last.to_string(),
            _ => format!("{before}/{last}"),
        };
        let bytes = number(124..136);
        // a file has one header here, so this holds the checksum, the kind and every other field at once
        if header(&name, bytes, number(136..148)) != Some(block) {
            let member = names.len() + 1;
            let told = format!("the header of member {member} is not one of a backup");
            return Err(io::Error::other(told));
        }
        if name.split('/').any(|part| ["", ".", ".."].contains(&part)) {
            let told = format!("the path `{name}` leaves the archive");
            return Err(io::Error::other(told));
        }
        if !names.insert(name.clone()) {
            let told = format!("the member `{name}` stands twice");
            return Err(io::Error::other(told));
        }
        let mut content = archive.by_ref().take(bytes);
        each(&name, bytes, &mut content)?;
        io::copy(&mut content, &mut io::sink())?;
        if content.limit() > 0 {
            return Err(cut());
        }
        fill(archive, &mut block[..padding(bytes)])?;
    }
}

fn fill(archive: &mut impl Read, block: &mut [u8]) -> io::Result<()> {
    archive
        .read_exact(block)
        .map_err(|error| match error.kind() {
            ErrorKind::UnexpectedEof => cut(),
            _ => error,
        })
}

fn cut() -> io::Error {
    io::Error::new(ErrorKind::UnexpectedEof, "the archive is cut short")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::{Command, Stdio};

    use super::*;

    // the members of an archive in their order
    fn members(mut archive: &[u8]) -> io::Result<Vec<(String, Vec<u8>)>> {
        let mut found = Vec::new();
        read(&mut archive, |name, bytes, content| {
            let mut whole = Vec::new();
            content.read_to_end(&mut whole)?;
            // a cut one is refused once this returns
            assert!(whole.len() as u64 <= bytes);
            found.push((name.to_string(), whole));
            Ok(())
        })?;
        Ok(found)
    }

    fn archive(members: &[(String, Vec<u8>)]) -> Vec<u8> {
        let mut archive = Vec::new();
        for (name, content) in members {
            append(&mut archive, name, content.len() as u64, &mut &content[..]).unwrap();
        }
        archive.extend([0; 2 * BLOCK]);
        archive
    }

    // with a name in each part of the form and contents around the length of a block
    fn usual() -> Vec<(String, Vec<u8>)> {
        let long = format!("configuration/{}/{}", "d".repeat(100), "f".repeat(100));
        [
            ("manifest.json", vec![b'{'; 700]),
            ("empty", Vec::new()),
            ("block", vec![0; BLOCK]),
            ("a/\u{17c}/b", vec![7; BLOCK + 1]),
            (&long, b"one\n".to_vec()),
        ]
        .map(|(name, content)| (name.to_string(), content))
        .to_vec()
    }

    #[test]
    fn an_archive_is_read_as_it_was_written_here_and_by_the_tar_of_the_machine() {
        let archive = archive(&usual());
        assert_eq!(archive.len() % BLOCK, 0);
        assert_eq!(members(&archive).unwrap(), usual());

        let root = std::env::temp_dir().join(format!("factory-archive-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let tar = Command::new("tar")
            .args(["-x", "-f", "-"])
            .current_dir(&root)
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let Ok(mut tar) = tar else {
            eprintln!("skipped: the machine has no tar");
            return;
        };
        tar.stdin.take().unwrap().write_all(&archive).unwrap();
        let ended = tar.wait_with_output().unwrap();
        let told = String::from_utf8_lossy(&ended.stderr).into_owned();
        // a warning too would worry an owner who looks into a backup
        assert_eq!((ended.status.success(), told.as_str()), (true, ""));
        for (name, content) in usual() {
            assert_eq!(fs::read(root.join(name)).unwrap(), content);
        }
        fs::remove_dir_all(root).unwrap();
    }

    // the same header with another field and the checksum that is right for it
    fn with(mut header: [u8; BLOCK], at: usize, field: &[u8]) -> [u8; BLOCK] {
        header[at..at + field.len()].copy_from_slice(field);
        header[148..156].copy_from_slice(b"        ");
        let sum: u32 = header.iter().map(|byte| u32::from(*byte)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        header
    }

    #[test]
    fn an_archive_that_is_cut_or_holds_anything_but_plain_files_is_refused() {
        let whole = archive(&usual());
        // at each block, also between two members and before the last empty one, and within one
        for length in (0..whole.len())
            .step_by(BLOCK)
            .chain([1, 700, whole.len() - 1])
        {
            let refused = members(&whole[..length]).unwrap_err();
            assert_eq!(refused.to_string(), "the archive is cut short", "{length}");
        }

        let plain = header("a", 3, 7).unwrap();
        let foreign = "the header of member 1 is not one of a backup";
        let mut wrong_sum = plain;
        wrong_sum[0] = b'b';
        let mut long = [0x80; 12];
        long[11] = 3;
        let (up, above) = ("the path `../a` leaves", "the path `/a` leaves");
        for (name, header, told) in [
            ("a wrong checksum", wrong_sum, foreign),
            (
                "a length in the form of GNU",
                with(plain, 124, &long),
                foreign,
            ),
            ("a link", with(plain, 156, b"2"), foreign),
            ("a directory", with(plain, 156, b"5"), foreign),
            ("another form", with(plain, 257, b"ustar  \0"), foreign),
            ("a name that is not UTF-8", with(plain, 0, b"\xff"), foreign),
            ("a path upwards", header("../a", 3, 7).unwrap(), up),
            ("an absolute path", header("/a", 3, 7).unwrap(), above),
            ("no name", header("", 3, 7).unwrap(), "the path `` leaves"),
        ] {
            let mut archive = header.to_vec();
            archive.extend([1; BLOCK]);
            archive.extend([0; 2 * BLOCK]);
            let refused = members(&archive).unwrap_err().to_string();
            assert!(refused.starts_with(told), "{name}: {refused}");
        }

        let twice = [usual(), usual()].concat();
        let refused = members(&archive(&twice)).unwrap_err().to_string();
        assert_eq!(refused, "the member `manifest.json` stands twice");
        let mut half_end = whole.clone();
        *half_end.last_mut().unwrap() = 1;
        assert!(members(&half_end).is_err(), "one empty block ends it");
    }

    // the members of a backup with this manifest
    fn behind(manifest: Vec<u8>, files: &[(&str, &[u8])]) -> Vec<(String, Vec<u8>)> {
        let sum = checksum(&manifest).unwrap().into_bytes();
        let head = [("manifest.json", manifest), ("manifest.sha256", sum)];
        let head = head.map(|(name, content)| (name.to_string(), content));
        let files = files.iter();
        let files = files.map(|(name, content)| (name.to_string(), content.to_vec()));
        head.into_iter().chain(files).collect()
    }

    // the same with the manifest that lists these files truly
    fn listed(files: &[(&str, &[u8])]) -> Vec<(String, Vec<u8>)> {
        let members = files.iter().map(|(path, content)| {
            let (bytes, sha256) = summed(&mut &content[..]).unwrap();
            let path = (*path).into();
            Member {
                path,
                bytes,
                sha256,
            }
        });
        let manifest = Manifest {
            format: FORMAT,
            made: "2026-12-01T10:15:00Z".into(),
            instance: "main".into(),
            store_format: STORE_FORMAT,
            record: 1,
            files: members.collect(),
        };
        behind(serde_json::to_vec(&manifest).unwrap(), files)
    }

    #[test]
    fn a_backup_is_refused_for_what_it_holds_although_every_checksum_holds() {
        let root = std::env::temp_dir().join(format!("factory-unpack-{}", std::process::id()));
        let unfit = |members: &[(String, Vec<u8>)]| {
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            let file = root.join("copy.tar");
            fs::write(&file, archive(members)).unwrap();
            let (store, settings) = (root.join("store"), root.join("settings"));
            unpack(&file, "main", &store, &settings).err().unwrap()
        };
        let refused = |members: &[(String, Vec<u8>)]| match unfit(members) {
            Unfit::Invalid(told) => told,
            unfit => panic!("{unfit:?}"),
        };
        let bundle: (&str, &[u8]) = (BUNDLE, b"# v2 git bundle\n");
        let credential: (&str, &[u8]) = ("credentials/github", b"");
        let early = "`workspace.bundle` stands before the manifest";
        let unread = "its manifest cannot be read: missing field `format` at line 1 column 2";
        for (members, told) in [
            (listed(&[]), "the member `workspace.bundle` is missing"),
            (
                listed(&[bundle])[..1].to_vec(),
                "the member `manifest.sha256` is missing",
            ),
            (listed(&[bundle])[2..].to_vec(), early),
            (
                listed(&[bundle, credential]),
                "`credentials/github` is no member of a backup",
            ),
            (behind(b"{}".to_vec(), &[bundle]), unread),
        ] {
            assert_eq!(refused(&members), told);
        }

        // a newer manifest may hold anything but the two versions, and is told by them all the same
        for (format, store) in [(2, 1), (1, 3)] {
            let newer = format!("{{\"format\":{format},\"store_format\":{store}}}");
            let Unfit::TooNew(told) = unfit(&behind(newer.into_bytes(), &[bundle])) else {
                panic!("format {format} and {store}");
            };
            assert_eq!(
                told,
                format!(
                    "its format is {format} and that of its store {store}, and this one reads format 1 with a store of format 1 or 2: update the engine first"
                )
            );
        }

        // a bundle of a store on whose log no engine starts
        let store = root.join("old");
        fs::create_dir_all(&store).unwrap();
        fs::write(store.join("format"), "1\n").unwrap();
        fs::write(store.join("events.jsonl"), "{\"event\":\"old\"}\n").unwrap();
        for arguments in [
            &["init", "--quiet", "--initial-branch=main"][..],
            &["add", "."],
            &["commit", "--quiet", "--message", "record 1: old"],
            &["bundle", "create", "--quiet", BUNDLE, "main"],
        ] {
            git(&store, arguments).unwrap();
        }
        let bundle = fs::read(store.join(BUNDLE)).unwrap();
        let told = refused(&listed(&[(BUNDLE, &bundle)]));
        let start = "its store cannot be read: record 1: ";
        assert!(told.starts_with(start), "{told}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_manifest_tells_the_format_that_the_store_had_at_the_record_of_the_backup() {
        let root = std::env::temp_dir().join(format!("factory-formats-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let workspace = root.join("workspace");
        let store = Store::open(&workspace).unwrap();
        let event = domain::Event::FactorySuspended;
        store.record(&[], &[], &[event], "suspend").unwrap();
        // as if the engine before this one had made it, and a later one the record after this one's
        let number = |format: &str, how: &[&str]| {
            fs::write(workspace.join("format"), format).unwrap();
            git(&workspace, &[&["commit", "--quiet", "--all"], how].concat()).unwrap();
        };
        number("1\n", &["--amend", "--no-edit"]);
        let event = domain::Event::FactoryResumed;
        store.record(&[], &[], &[event], "resume").unwrap();
        number("3\n", &["--message", "3"]);
        // the empty record 0 holds none, and is the same in every format
        for (record, format) in [(0, 2), (1, 1), (2, 2), (3, 3)] {
            let file = root.join(format!("{record}.tar"));
            let backup = Backup {
                path: &file,
                store: &workspace,
                record,
                made: "2026-12-01T10:15:00Z",
                instance: "main",
                configuration: &root.join("config"),
            };
            backup.make().unwrap();
            let mut told = Vec::new();
            let read = read(&mut File::open(&file).unwrap(), |name, _, content| {
                if name == "manifest.json" {
                    content.read_to_end(&mut told)?;
                }
                Ok(())
            });
            read.unwrap();
            let manifest: Manifest = serde_json::from_slice(&told).unwrap();
            assert_eq!(manifest.store_format, format, "record {record}");
            let drafts = ["store", "settings"].map(|name| root.join(format!("{record}-{name}")));
            match unpack(&file, "main", &drafts[0], &drafts[1]) {
                // it stays in the format of the backup until its first record
                Ok(store) => {
                    let held = store.read("format").unwrap();
                    let number = (record > 0).then(|| format!("{format}\n").into_bytes());
                    assert_eq!((held, format < 3), (number, true));
                }
                Err(Unfit::TooNew(_)) => assert_eq!(format, 3),
                Err(unfit) => panic!("{unfit:?}"),
            }
        }
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_member_past_the_form_is_refused_by_its_name() {
        let refused = |name: &str, bytes| {
            let mut archive = Vec::new();
            let refused = append(&mut archive, name, bytes, &mut io::empty()).unwrap_err();
            assert_eq!(archive, b"", "nothing of it is written");
            refused.to_string()
        };
        // 100 bytes behind the last slash, and 155 before one
        let longest = format!("{}/{}", "d".repeat(155), "f".repeat(100));
        assert!(header(&longest, 0, 0).is_some());
        for name in [
            "f".repeat(101),
            format!("d/{}", "f".repeat(101)),
            format!("d{longest}"),
        ] {
            let told = format!("the archive cannot hold `{name}`");
            assert!(refused(&name, 0).starts_with(&told));
        }
        assert!(header("workspace.bundle", (8 << 30) - 1, 0).is_some());
        let told = "the archive cannot hold `workspace.bundle` with 8589934592 bytes";
        assert!(refused("workspace.bundle", 8 << 30).starts_with(told));
    }
}
