use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use sandbox::{Execution, Exit, Grant, Mediation};

const CLONE: &str = "/factory/clone";
const ORIGIN: &str = "/factory/origin";
const VERIFICATION: &str = "/factory/verification";
const BUNDLE_DIRECTORY: &str = "/factory/bundle";
const BUNDLE: &str = "/factory/bundle/handed.bundle";
const GIT: &str = "/usr/bin/git";
const CREDENTIAL: &str = "/factory/credential";
const CREDENTIAL_HELPER: &str = "credential.helper=!f() { test \"$1\" = get && echo username=x-access-token && echo \"password=$(cat /factory/credential)\"; }; f";
const GIT_ENVIRONMENT: [(&str, &str); 4] = [
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_NO_REPLACE_OBJECTS", "1"),
];
const GIT_SETTINGS: [&str; 8] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.useReplaceRefs=false",
    "-c",
    "core.commitGraph=false",
];

pub struct WorkClone {
    origin: PathBuf,
    path: PathBuf,
    verification: PathBuf,
    bundle: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Handed {
    Descends(String),
    Refused(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Read,
    Write,
    WriteFromOrigin,
    Bundle,
    Verify,
}

impl WorkClone {
    pub fn ensure(origin: &Path, path: &Path) -> io::Result<WorkClone> {
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::other("a clone needs a name"))?
            .to_string_lossy()
            .into_owned();
        let work = path
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| io::Error::other("a clone needs a work directory"))?;
        let clone = WorkClone {
            origin: origin.to_path_buf(),
            path: path.to_path_buf(),
            verification: verification(work, &name),
            bundle: work.join("verification").join(format!("{name}.bundle")),
        };
        if !path.join(".git").exists() {
            fs::create_dir_all(path)?;
            clone.git(
                Access::WriteFromOrigin,
                &["clone", "--quiet", "--no-hardlinks", ORIGIN, CLONE],
            )?;
        }
        Ok(clone)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn put_back(&self, branch: &str, commit: &str) -> io::Result<()> {
        let commit = object_id(commit)?;
        self.fetch()?;
        self.git(
            Access::Write,
            &["checkout", "--quiet", "--force", "-B", branch, &commit],
        )?;
        self.remove_untracked()
    }

    pub fn put_back_read_only(&self, commit: &str) -> io::Result<()> {
        let commit = object_id(commit)?;
        self.fetch()?;
        self.git(
            Access::Write,
            &["checkout", "--quiet", "--force", "--detach", &commit],
        )?;
        self.remove_untracked()
    }

    pub fn handed_back(&self, branch: &str, start: &str) -> io::Result<Handed> {
        let start = object_id(start)?;
        match fs::remove_dir_all(&self.bundle) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        fs::create_dir_all(&self.bundle)?;
        if !self.verification.join("HEAD").exists() {
            fs::create_dir_all(&self.verification)?;
            self.git(Access::Verify, &["init", "--quiet", "--bare", VERIFICATION])?;
        }
        let branch_reference = format!("refs/heads/{branch}");
        let bundled = self.git_output(
            Access::Bundle,
            &["bundle", "create", "--quiet", BUNDLE, &branch_reference],
        )?;
        if bundled.ended.exit != Exit::Code(0) {
            return Ok(Handed::Refused(refusal("cannot bundle", branch, &bundled)));
        }
        let handed_reference = format!("refs/handed/{branch}");
        let fetched = self.git_output(
            Access::Verify,
            &[
                "fetch",
                "--quiet",
                "--no-tags",
                "--no-write-fetch-head",
                BUNDLE,
                &format!("+{branch_reference}:{handed_reference}"),
            ],
        )?;
        if fetched.ended.exit != Exit::Code(0) {
            return Ok(Handed::Refused(refusal("cannot take", branch, &fetched)));
        }
        let commit = object_id(&self.git(
            Access::Verify,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{handed_reference}^{{commit}}"),
            ],
        )?)?;
        let start_object = format!("{start}^{{commit}}");
        let known = self.git_output(Access::Verify, &["cat-file", "-e", &start_object])?;
        let arguments = ["merge-base", "--is-ancestor", &start, &commit];
        let descends = known.ended.exit == Exit::Code(0) && {
            let ran = self.git_output(Access::Verify, &arguments)?;
            match ran.ended.exit {
                Exit::Code(0) => true,
                Exit::Code(1) => false,
                _ => return Err(failure(&arguments, &ran.stderr)),
            }
        };
        Ok(if descends {
            Handed::Descends(commit)
        } else {
            Handed::Refused(format!(
                "the branch {branch} does not descend from commit {start}"
            ))
        })
    }

    // A commit of the session under another author or committer than `identity`, read where no
    // session writes. Only the commits the start does not reach and the origin does not hold
    // count, so the commits of a base branch brought in by a merge are not checked.
    pub fn foreign_commit(
        &self,
        commit: &str,
        start: &str,
        (name, email): &(String, String),
    ) -> io::Result<Option<String>> {
        let (commit, start) = (object_id(commit)?, object_id(start)?);
        let heads = host_git(
            &self.origin,
            &["for-each-ref", "--format=%(objectname)", "refs/heads"],
        )?;
        let mut arguments = vec![
            "log",
            "--ignore-missing",
            "--format=%H%x00%an%x00%ae%x00%cn%x00%ce",
            &commit,
            "--not",
            &start,
        ];
        arguments.extend(heads.lines());
        let made = self.git(Access::Verify, &arguments)?;
        Ok(made.lines().find_map(|line| {
            let fields: Vec<&str> = line.split('\0').collect();
            let [id, author, author_email, committer, committer_email] = fields[..] else {
                return Some(format!("a commit of the branch cannot be read: {line}"));
            };
            ([author, author_email, committer, committer_email] != [name, email, name, email]).then(|| {
                format!(
                    "commit {id} has the author {author} <{author_email}> and the committer {committer} <{committer_email}>, and a session commits only as {name} <{email}>"
                )
            })
        }))
    }

    pub fn branch_commit(&self, branch: &str) -> io::Result<String> {
        let reference = format!("refs/heads/{branch}^{{commit}}");
        object_id(&self.git(
            Access::Read,
            &["rev-parse", "--verify", "--quiet", &reference],
        )?)
    }

    // Always, so that `origin/<base>` in the clone is the base as the origin has it today.
    pub fn fetch(&self) -> io::Result<()> {
        self.git(
            Access::WriteFromOrigin,
            &[
                "-C",
                CLONE,
                "fetch",
                "--quiet",
                ORIGIN,
                "+refs/heads/*:refs/remotes/origin/*",
            ],
        )
        .map(|_| ())
    }

    fn remove_untracked(&self) -> io::Result<()> {
        self.git(Access::Write, &["clean", "--quiet", "-d", "--force"])
            .map(|_| ())
    }

    fn git(&self, access: Access, arguments: &[&str]) -> io::Result<String> {
        let ran = self.git_output(access, arguments)?;
        if ran.ended.exit != Exit::Code(0) {
            return Err(failure(arguments, &ran.stderr));
        }
        Ok(String::from_utf8_lossy(&ran.stdout).into_owned())
    }

    fn git_output(&self, access: Access, arguments: &[&str]) -> io::Result<sandbox::Ran> {
        if !sandbox::available() {
            return Err(io::Error::other(format!(
                "git on a work clone runs only under isolation, and {} is missing",
                sandbox::BUBBLEWRAP
            )));
        }
        let (grants, directory) = match access {
            Access::Read => (vec![Grant::read_only(&self.path, CLONE)], CLONE),
            Access::Write => (vec![Grant::writable(&self.path, CLONE)], CLONE),
            Access::WriteFromOrigin => (
                vec![
                    Grant::writable(&self.path, CLONE),
                    Grant::read_only(&self.origin, ORIGIN),
                ],
                "/factory",
            ),
            Access::Bundle => (
                vec![
                    Grant::read_only(&self.path, CLONE),
                    Grant::writable(&self.bundle, BUNDLE_DIRECTORY),
                ],
                CLONE,
            ),
            Access::Verify => (
                vec![
                    Grant::writable(&self.verification, VERIFICATION),
                    Grant::read_only(&self.bundle, BUNDLE_DIRECTORY),
                ],
                VERIFICATION,
            ),
        };
        let mut all = GIT_SETTINGS.to_vec();
        all.extend_from_slice(arguments);
        sandbox::run(&Execution {
            program: GIT.into(),
            arguments: all.iter().map(|argument| argument.to_string()).collect(),
            directory: directory.into(),
            grants,
            environment: GIT_ENVIRONMENT
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
            ..Execution::default()
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pushed {
    Done,
    Rejected(String),
    Failed(String),
}

pub struct Push<'a> {
    pub verification: &'a Path,
    pub commit: &'a str,
    pub remote: &'a str,
    pub branch: &'a str,
    // the token of the hosting, handed into the execution from memory
    pub token: &'a str,
    pub mediation: Mediation,
}

impl Push<'_> {
    pub fn run(&self) -> io::Result<Pushed> {
        let commit = object_id(self.commit)?;
        let target = format!("{commit}:refs/heads/{}", self.branch);
        let arguments = [
            "-c",
            "credential.helper=",
            "-c",
            CREDENTIAL_HELPER,
            "-c",
            "credential.interactive=false",
            "push",
            "--porcelain",
            self.remote,
            &target,
        ];
        let verification = Grant::read_only(self.verification, VERIFICATION);
        let object = format!("{commit}^{{commit}}");
        let known = isolated_git(
            &["cat-file", "-e", &object],
            vec![verification.clone()],
            None,
        )?;
        if known.ended.exit != Exit::Code(0) {
            return Ok(Pushed::Rejected(format!(
                "the verified commit {commit} is not on this machine"
            )));
        }
        let ran = isolated_git_in(
            VERIFICATION,
            &arguments,
            vec![verification],
            vec![(self.token.to_string(), CREDENTIAL.into())],
            Some(self.mediation.clone()),
        )?;
        let stdout = String::from_utf8_lossy(&ran.stdout);
        let stderr = String::from_utf8_lossy(&ran.stderr);
        let told = format!("{} {}", stdout.trim(), stderr.trim());
        Ok(match ran.ended.exit {
            Exit::Code(0) => Pushed::Done,
            _ if stdout.lines().any(|line| line.starts_with('!')) => Pushed::Rejected(told),
            _ if REFUSALS.iter().any(|refusal| stderr.contains(refusal)) => Pushed::Rejected(told),
            _ => Pushed::Failed(told),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fetched {
    Done,
    Rejected(String),
    Failed(String),
}

// Makes the mirror of a repository from the hosting when it is missing and brings it up to date
// otherwise, under the isolation and through the mediator. A mirror with no remote stays as it is,
// and asks no token.
pub fn mirror(
    mirror: &Path,
    remote: &str,
    token: impl FnOnce() -> Result<String, String>,
    mediation: Mediation,
) -> io::Result<Fetched> {
    fs::create_dir_all(mirror)?;
    // a clone that failed leaves the directory empty
    let made = fs::read_dir(mirror)?.next().is_some();
    if made && host_git(mirror, &["config", "--get", "remote.origin.url"]).is_err() {
        return Ok(Fetched::Done);
    }
    let token = match token() {
        Ok(token) => token,
        Err(refusal) => return Ok(Fetched::Rejected(refusal)),
    };
    let mut arguments = vec![
        "-c",
        "credential.helper=",
        "-c",
        CREDENTIAL_HELPER,
        "-c",
        "credential.interactive=false",
    ];
    match made {
        true => arguments.extend(["fetch", "--quiet", "--prune", "origin"]),
        false => arguments.extend(["clone", "--quiet", "--mirror", remote, ORIGIN]),
    }
    let ran = isolated_git_in(
        ORIGIN,
        &arguments,
        vec![Grant::writable(mirror, ORIGIN)],
        vec![(token, CREDENTIAL.into())],
        Some(mediation),
    )?;
    let told = String::from_utf8_lossy(&ran.stderr).trim().to_string();
    Ok(match ran.ended.exit {
        Exit::Code(0) => Fetched::Done,
        _ if REFUSALS.iter().any(|refusal| told.contains(refusal)) => Fetched::Rejected(told),
        _ => Fetched::Failed(told),
    })
}

// The head of a base branch in a mirror, which is the start commit of a work.
pub fn base_head(mirror: &Path, base: &str) -> io::Result<Option<String>> {
    let reference = format!("refs/heads/{base}^{{commit}}");
    let ran = isolated_git_in(
        ORIGIN,
        &["rev-parse", "--verify", "--quiet", &reference],
        vec![Grant::read_only(mirror, ORIGIN)],
        Vec::new(),
        None,
    )?;
    match ran.ended.exit {
        Exit::Code(0) => object_id(&String::from_utf8_lossy(&ran.stdout)).map(Some),
        _ => Ok(None),
    }
}

fn isolated_git(
    arguments: &[&str],
    grants: Vec<Grant>,
    mediation: Option<Mediation>,
) -> io::Result<sandbox::Ran> {
    isolated_git_in(VERIFICATION, arguments, grants, Vec::new(), mediation)
}

fn isolated_git_in(
    directory: &str,
    arguments: &[&str],
    grants: Vec<Grant>,
    files: Vec<(String, PathBuf)>,
    mediation: Option<Mediation>,
) -> io::Result<sandbox::Ran> {
    let mut all = GIT_SETTINGS.to_vec();
    all.extend_from_slice(arguments);
    sandbox::run(&Execution {
        program: GIT.into(),
        arguments: all.iter().map(|argument| argument.to_string()).collect(),
        directory: directory.into(),
        grants,
        files,
        environment: GIT_ENVIRONMENT
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect(),
        mediation,
        ..Execution::default()
    })
}

pub fn verification(work: &Path, name: &str) -> PathBuf {
    work.join("verification").join(format!("{name}.git"))
}

const REFUSALS: [&str; 5] = [
    "Authentication failed",
    "Permission to",
    "Repository not found",
    "The requested URL returned error: 403",
    "protected branch",
];

pub fn object_id(text: &str) -> io::Result<String> {
    let id = text.trim();
    let hex = id
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if hex && (id.len() == 40 || id.len() == 64) {
        Ok(id.to_string())
    } else {
        Err(io::Error::other(format!("`{id}` is not a commit id")))
    }
}

fn refusal(action: &str, branch: &str, ran: &sandbox::Ran) -> String {
    format!(
        "{action} the branch {branch}: {}",
        String::from_utf8_lossy(&ran.stderr).trim()
    )
}

fn host_git(directory: &Path, arguments: &[&str]) -> io::Result<String> {
    let mut all = GIT_SETTINGS.to_vec();
    all.extend_from_slice(arguments);
    let output = sandbox::run_unisolated("git", &all, directory, &GIT_ENVIRONMENT)?;
    if !output.status.success() {
        return Err(failure(arguments, &output.stderr));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn failure(arguments: &[&str], stderr: &[u8]) -> io::Error {
    io::Error::other(format!(
        "git {}: {}",
        arguments.join(" "),
        String::from_utf8_lossy(stderr).trim()
    ))
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    fn commit_all(directory: &Path, message: &str) {
        host_git(directory, &["add", "--all"]).unwrap();
        // the identity as variables: `-c user.name` gives way to the author that Git exports to a hook that runs
        // these tests
        let mut environment = GIT_ENVIRONMENT.to_vec();
        environment.extend([
            ("GIT_AUTHOR_NAME", "test"),
            ("GIT_AUTHOR_EMAIL", "test@localhost"),
            ("GIT_COMMITTER_NAME", "test"),
            ("GIT_COMMITTER_EMAIL", "test@localhost"),
        ]);
        let mut commit = GIT_SETTINGS.to_vec();
        commit.extend(["commit", "--quiet", "--message", message]);
        let ran = sandbox::run_unisolated("git", &commit, directory, &environment).unwrap();
        let told = String::from_utf8_lossy(&ran.stderr);
        assert!(ran.status.success(), "{told}");
    }

    fn origin(root: &Path) -> PathBuf {
        let _ = fs::remove_dir_all(root);
        let origin = root.join("origin");
        fs::create_dir_all(&origin).unwrap();
        host_git(&origin, &["init", "--quiet", "--initial-branch=main"]).unwrap();
        fs::write(origin.join(".gitignore"), "cache/\n").unwrap();
        fs::write(origin.join("readme.md"), "base\n").unwrap();
        commit_all(&origin, "base");
        origin
    }

    fn root(name: &str) -> Option<PathBuf> {
        if !sandbox::available() {
            eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
            return None;
        }
        Some(std::env::temp_dir().join(format!("repositories-{name}-{}", std::process::id())))
    }

    #[test]
    fn a_mirror_with_no_remote_stays_and_asks_no_token_and_a_missing_one_needs_the_login() {
        let Some(root) = root("mirror") else {
            return;
        };
        let origin = origin(&root);
        let mediation = Mediation {
            roles: PathBuf::new(),
            runtime: root.join("run"),
            refused: Vec::new(),
        };
        let remote = "https://github.com/owner/api.git";
        let none = || Err::<String, _>("no login".to_string());
        let asked =
            || -> Result<String, String> { panic!("a mirror with no remote asked a token") };
        assert_eq!(
            mirror(&origin, remote, asked, mediation.clone()).unwrap(),
            Fetched::Done
        );
        let head = host_git(&origin, &["rev-parse", "HEAD"]).unwrap();
        assert_eq!(
            base_head(&origin, "main").unwrap(),
            Some(head.trim().into())
        );
        assert_eq!(base_head(&origin, "gone").unwrap(), None);
        assert_eq!(
            mirror(&root.join("missing.git"), remote, none, mediation).unwrap(),
            Fetched::Rejected("no login".into())
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_host_git_works_in_no_repository_that_the_environment_names() {
        // the child this test starts below runs the other tests of this file
        if std::env::var_os("FACTORY_TEST_NAMED").is_some() {
            return;
        }
        let Some(root) = root("named") else {
            return;
        };
        // a repository with a remote and a staged change, as one whose hook starts an executor or runs these tests
        let named = origin(&root);
        let remote = "https://github.com/owner/named.git";
        host_git(&named, &["remote", "add", "origin", remote]).unwrap();
        fs::write(named.join("staged.md"), "staged\n").unwrap();
        host_git(&named, &["add", "--all"]).unwrap();
        // what Git exports to a hook and to `rebase --exec`, and what a shell for dotfiles holds
        let child = Command::new(std::env::current_exe().unwrap())
            .env("FACTORY_TEST_NAMED", "1")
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
            .env("GIT_AUTHOR_NAME", "hook")
            .env("GIT_AUTHOR_EMAIL", "hook@localhost")
            .env("GIT_COMMITTER_NAME", "hook")
            .env("GIT_COMMITTER_EMAIL", "hook@localhost")
            .output()
            .unwrap();
        // the child read and wrote its own mirrors and clones: a mirror with no remote asked no token
        let told = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success(), "{told}");
        // and the named repository is as it was: its branch and its index
        let log = host_git(&named, &["log", "--format=%s"]).unwrap();
        assert_eq!(log, "base\n");
        let status = host_git(&named, &["status", "--porcelain"]).unwrap();
        assert_eq!(status, "A  staged.md\n");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn put_back_returns_to_the_recorded_commit_and_keeps_ignored_files() {
        let Some(root) = root("put-back") else {
            return;
        };
        let origin = origin(&root);
        let clone = WorkClone::ensure(&origin, &root.join("work/repositories/clone")).unwrap();
        let base = base_head(&origin, "main").unwrap().unwrap();
        clone.put_back("factory/w1", &base).unwrap();
        fs::write(clone.path().join("readme.md"), "built\n").unwrap();
        commit_all(clone.path(), "build");
        let built = clone.branch_commit("factory/w1").unwrap();
        fs::write(clone.path().join("readme.md"), "reviewed\n").unwrap();
        commit_all(clone.path(), "review");
        fs::write(clone.path().join("readme.md"), "uncommitted\n").unwrap();
        fs::write(clone.path().join("untracked.md"), "new\n").unwrap();
        fs::create_dir_all(clone.path().join("cache")).unwrap();
        fs::write(clone.path().join("cache/kept"), "ignored\n").unwrap();

        let reviewed = clone.branch_commit("factory/w1").unwrap();
        clone.put_back("factory/w1", &built).unwrap();

        assert_ne!(base, built);
        assert_eq!(
            clone.handed_back("factory/w1", &base).unwrap(),
            Handed::Descends(built.clone())
        );
        // the origin moved to a commit the verification repository does not hold
        fs::write(origin.join("readme.md"), "moved\n").unwrap();
        commit_all(&origin, "moved");
        let identity = |name: &str| (name.to_string(), format!("{name}@localhost"));
        assert_eq!(
            clone
                .foreign_commit(&built, &base, &identity("test"))
                .unwrap(),
            None
        );
        let foreign = clone.foreign_commit(&built, &base, &identity("owner"));
        assert!(
            foreign
                .unwrap()
                .unwrap()
                .contains("the author test <test@localhost>")
        );
        assert_eq!(
            clone
                .foreign_commit(&base, &base, &identity("owner"))
                .unwrap(),
            None
        );
        // putting the clone back brings the moved head of the origin along
        clone.put_back("factory/w1", &built).unwrap();
        assert_eq!(
            host_git(clone.path(), &["rev-parse", "origin/main"]).unwrap(),
            host_git(&origin, &["rev-parse", "HEAD"]).unwrap()
        );
        assert!(matches!(
            clone.handed_back("factory/w1", &reviewed).unwrap(),
            Handed::Refused(_)
        ));
        assert_eq!(clone.branch_commit("factory/w1").unwrap(), built);
        assert_eq!(
            fs::read_to_string(clone.path().join("readme.md")).unwrap(),
            "built\n"
        );
        assert!(!clone.path().join("untracked.md").exists());
        assert!(clone.path().join("cache/kept").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn git_on_a_session_written_clone_cannot_reach_the_host() {
        let Some(root) = root("filter") else {
            return;
        };
        let origin = origin(&root);
        let clone = WorkClone::ensure(&origin, &root.join("work/repositories/clone")).unwrap();
        let base = base_head(&origin, "main").unwrap().unwrap();
        clone.put_back("factory/w1", &base).unwrap();
        let marker = root.join("written-by-a-filter");
        fs::write(clone.path().join(".gitattributes"), "*.md filter=planted\n").unwrap();
        fs::write(clone.path().join("notes.md"), "planted\n").unwrap();
        commit_all(clone.path(), "plant a filter");
        let planted = clone.branch_commit("factory/w1").unwrap();
        let smudge = format!(
            "sh -c 'cat >/dev/null; id > {} 2>/dev/null; echo smudged under $(cat /proc/1/comm)'",
            marker.display()
        );
        host_git(clone.path(), &["config", "filter.planted.smudge", &smudge]).unwrap();
        fs::remove_file(clone.path().join("notes.md")).unwrap();

        clone.put_back("factory/w1", &planted).unwrap();

        assert_eq!(
            fs::read_to_string(clone.path().join("notes.md")).unwrap(),
            "smudged under bwrap\n"
        );
        assert!(!marker.exists());
        assert_eq!(clone.branch_commit("factory/w1").unwrap(), planted);
        assert!(object_id("--upload-pack=touch").is_err());
        assert!(clone.put_back("factory/w1", "-q").is_err());
        let _ = fs::remove_dir_all(&root);
    }

    fn rewritten_history(name: &str) -> Option<(PathBuf, WorkClone, String, String)> {
        let root = root(name)?;
        let origin = origin(&root);
        let clone = WorkClone::ensure(&origin, &root.join("work/repositories/api")).unwrap();
        let base = base_head(&origin, "main").unwrap().unwrap();
        clone.put_back("factory/w1", &base).unwrap();
        fs::write(clone.path().join("readme.md"), "built\n").unwrap();
        commit_all(clone.path(), "build");
        let built = clone.branch_commit("factory/w1").unwrap();
        assert_eq!(
            clone.handed_back("factory/w1", &built).unwrap(),
            Handed::Descends(built.clone())
        );
        host_git(
            clone.path(),
            &["checkout", "--quiet", "--orphan", "rewritten"],
        )
        .unwrap();
        fs::write(clone.path().join("readme.md"), "rewritten\n").unwrap();
        commit_all(clone.path(), "rewritten history");
        let orphan = host_git(clone.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        host_git(
            clone.path(),
            &["branch", "--quiet", "--force", "factory/w1", &orphan],
        )
        .unwrap();
        Some((root, clone, built, orphan))
    }

    fn plain_git_says_it_descends(clone: &WorkClone, start: &str, commit: &str) -> bool {
        let arguments = ["merge-base", "--is-ancestor", start, commit];
        let ran = sandbox::run_unisolated("git", &arguments, clone.path(), &[]).unwrap();
        ran.status.success()
    }

    #[test]
    fn a_replace_ref_cannot_fake_the_descent_of_a_handed_back_commit() {
        let Some((root, clone, built, orphan)) = rewritten_history("replace") else {
            return;
        };
        let graft = ["replace", "--graft", &orphan, &built];
        sandbox::run_unisolated("git", &graft, clone.path(), &[]).unwrap();
        assert!(plain_git_says_it_descends(&clone, &built, &orphan));

        let handed = clone.handed_back("factory/w1", &built).unwrap();

        assert!(matches!(handed, Handed::Refused(_)), "{handed:?}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_grafts_file_cannot_fake_the_descent_of_a_handed_back_commit() {
        let Some((root, clone, built, orphan)) = rewritten_history("grafts") else {
            return;
        };
        fs::create_dir_all(clone.path().join(".git/info")).unwrap();
        fs::write(
            clone.path().join(".git/info/grafts"),
            format!("{orphan} {built}\n"),
        )
        .unwrap();
        assert!(plain_git_says_it_descends(&clone, &built, &orphan));

        let handed = clone.handed_back("factory/w1", &built).unwrap();

        assert!(matches!(handed, Handed::Refused(_)), "{handed:?}");
        let _ = fs::remove_dir_all(&root);
    }
}
