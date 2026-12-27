// The backup file: one archive in the ustar form of POSIX with `manifest.json`, its checksum, the store as a bundle of Git
// and the files of the configuration, in this order.

use std::collections::BTreeSet;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::ops::Range;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::{Sha256, git};

// the version of the form of the backup file
const FORMAT: u32 = 1;
// shortcut: the store holds no format of its own yet; read it from the backed-up commit once it does
const STORE_FORMAT: u32 = 1;
const BLOCK: usize = 512;
const END: [u8; 2 * BLOCK] = [0; 2 * BLOCK];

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

#[derive(Serialize)]
struct Manifest<'a> {
    format: u32,
    made: &'a str,
    instance: &'a str,
    store_format: u32,
    record: u64,
    files: Vec<Member<'a>>,
}

#[derive(Serialize)]
struct Member<'a> {
    path: &'a str,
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
        let bundle = "workspace.bundle";
        let mut members = vec![(bundle.to_string(), partial.join(bundle))];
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
        git(partial, &[clone, "bundle", "create", bundle, "main"])?;

        let mut files = Vec::new();
        for (path, content) in &members {
            let mut sum = Sha256::default();
            let bytes = io::copy(&mut File::open(content)?, &mut sum)?;
            let sha256 = sum.hex();
            files.push(Member {
                path,
                bytes,
                sha256,
            });
        }
        let manifest = Manifest {
            format: FORMAT,
            made: self.made,
            instance: self.instance,
            store_format: STORE_FORMAT,
            record: self.record,
            files,
        };
        let told = serde_json::to_vec_pretty(&manifest).map_err(io::Error::from)?;
        let mut sum = Sha256::default();
        sum.write_all(&told)?;
        let sum = format!("{}\n", sum.hex());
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
            append(&mut file, member.path, member.bytes, &mut content)?;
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
