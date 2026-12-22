use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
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
    _lock: File,
}

impl Store {
    pub fn open(root: &Path) -> io::Result<Store> {
        fs::create_dir_all(root)?;
        let fresh = !root.join(".git").exists();
        if fresh {
            git(root, &["init", "--quiet", "--initial-branch=main"])?;
        }
        let lock = File::create(root.join(".git").join(LOCK_FILE))?;
        lock.try_lock().map_err(|_| {
            io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("another engine owns the store at {}", root.display()),
            )
        })?;
        let store = Store {
            root: root.to_path_buf(),
            _lock: lock,
        };
        if fresh {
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
        }
        Ok(store)
    }

    pub fn record(
        &self,
        files: &[(String, Vec<u8>)],
        removed: &[String],
        events: &[Event],
        message: &str,
    ) -> io::Result<String> {
        let result = self.write_record(files, removed, events, message);
        if result.is_err() {
            let _ = git(&self.root, &["reset", "--quiet", "--hard", "HEAD"]);
            let _ = git(&self.root, &["clean", "--quiet", "-fd"]);
        }
        result
    }

    fn write_record(
        &self,
        files: &[(String, Vec<u8>)],
        removed: &[String],
        events: &[Event],
        message: &str,
    ) -> io::Result<String> {
        for path in removed {
            match fs::remove_file(self.root.join(checked(path)?)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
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
        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.join(EVENTS_FILE))?;
        writeln!(log, "{line}")?;
        // an ignore file among the files of a work hides none of them from the store
        git(&self.root, &["add", "--all", "--force"])?;
        git(
            &self.root,
            &[
                "commit",
                "--quiet",
                "--message",
                &format!("record {record}: {message}"),
            ],
        )?;
        Ok(git(&self.root, &["rev-parse", "HEAD"])?.trim().to_string())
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

    pub fn read(&self, path: &str) -> io::Result<Option<Vec<u8>>> {
        match fs::read(self.root.join(checked(path)?)) {
            Ok(content) => Ok(Some(content)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn read_at(&self, record: u64, path: &str) -> io::Result<Option<Vec<u8>>> {
        checked(path)?;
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
    let plain = !path.is_empty()
        && candidate
            .components()
            .all(|component| matches!(component, Component::Normal(_)));
    if plain {
        Ok(candidate)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("`{path}` is not a plain relative path"),
        ))
    }
}

fn git_command(root: &Path, arguments: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "-c",
            "user.name=factory",
            "-c",
            "user.email=factory@localhost",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(arguments);
    command
}

fn git(root: &Path, arguments: &[&str]) -> io::Result<String> {
    let output = git_command(root, arguments).output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "git {} failed: {}",
            arguments.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    String::from_utf8(output.stdout).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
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
    fn a_second_owner_of_the_store_is_refused() {
        let root = temporary("owner");
        let store = Store::open(&root).unwrap();
        assert!(Store::open(&root).is_err());
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }
}
