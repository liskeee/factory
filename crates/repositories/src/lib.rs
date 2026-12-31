use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use sandbox::{Execution, Exit, Grant, Mediation};

const CLONE: &str = "/factory/clone";
const ORIGIN: &str = "/factory/origin";
const VERIFICATION: &str = "/factory/verification";
const BUNDLE_DIRECTORY: &str = "/factory/bundle";
const BUNDLE: &str = "/factory/bundle/handed.bundle";
pub const GIT: &str = "/usr/bin/git";
const CREDENTIAL: &str = "/factory/credential";
pub const GIT_ENVIRONMENT: [(&str, &str); 4] = [
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_NO_REPLACE_OBJECTS", "1"),
];
const GIT_SETTINGS: [&str; 10] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.useReplaceRefs=false",
    "-c",
    "core.commitGraph=false",
    // the maintenance that a fetch starts ends before the fetch does: one left in the background is killed with the
    // execution, before it packed anything
    "-c",
    "gc.autoDetach=false",
];
// Git takes the token from CREDENTIAL and from nowhere else, and gives up a transfer that moves less than a byte a
// second for 60 seconds, so that a hosting that stalls holds no mirror for good.
// shortcut: a hosting that prepares a pack for longer than that sends 5 bytes every 5 seconds, which count as less at
// times, so the mirror of such a repository may take several tries; ask the hosting for its progress once one does
const HOSTING_SETTINGS: [&str; 10] = [
    "-c",
    "credential.helper=",
    "-c",
    "credential.helper=!f() { test \"$1\" = get && echo username=x-access-token && echo \"password=$(cat /factory/credential)\"; }; f",
    "-c",
    "credential.interactive=false",
    "-c",
    "http.lowSpeedLimit=1",
    "-c",
    "http.lowSpeedTime=60",
];

#[derive(Clone)]
pub struct WorkClone {
    origin: PathBuf,
    path: PathBuf,
    verification: PathBuf,
    bundle: PathBuf,
    // past which each of its Gits is ended by force
    limit: Duration,
    // whether nobody waits for its Gits any more, which ends each by force too
    given_up: Arc<dyn Fn() -> bool + Send + Sync>,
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
    WriteFromVerification,
    Origin,
    Bundle,
    Verify,
}

impl WorkClone {
    // The clone at its place, where there may be none yet: `draft` makes one.
    pub fn at(origin: &Path, path: &Path, limit: Duration) -> io::Result<WorkClone> {
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::other("a clone needs a name"))?
            .to_string_lossy()
            .into_owned();
        let work = path
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| io::Error::other("a clone needs a work directory"))?;
        Ok(WorkClone {
            origin: origin.to_path_buf(),
            path: path.to_path_buf(),
            verification: verification(work, &name),
            bundle: work.join("verification").join(format!("{name}.bundle")),
            limit,
            given_up: Arc::new(|| false),
        })
    }

    // the same clone, whose Gits are also ended by force once they are given up
    pub fn until(&self, given_up: impl Fn() -> bool + Send + Sync + 'static) -> WorkClone {
        WorkClone {
            given_up: Arc::new(given_up),
            ..self.clone()
        }
    }

    // A clone made anew beside the place of this one, for the caller to move there once it is put back, since what a
    // Git ended by force leaves would pass for a clone. It holds the commit, which only the verification repository
    // has where it was not pushed.
    pub fn draft(&self, commit: &str) -> io::Result<WorkClone> {
        let draft = WorkClone {
            path: self.verification.with_extension("clone"),
            ..self.clone()
        };
        fresh_directory(&draft.path)?;
        draft.git(
            Access::WriteFromOrigin,
            &["clone", "--quiet", "--no-hardlinks", ORIGIN, CLONE],
        )?;
        draft.take(commit)?;
        Ok(draft)
    }

    // Takes the commit from the verification repository where the clone lacks it.
    pub fn take(&self, commit: &str) -> io::Result<()> {
        let commit = object_id(commit)?;
        let object = format!("{commit}^{{commit}}");
        if is_there(&self.git_output(Access::Read, &["cat-file", "-e", &object])?)? {
            return Ok(());
        }
        let fetched = in_verification(&self.verification, self.limit, || {
            self.git_output(
                Access::WriteFromVerification,
                &[
                    "fetch",
                    "--quiet",
                    "--no-tags",
                    "--no-write-fetch-head",
                    VERIFICATION,
                    &commit,
                ],
            )
        })?;
        if fetched.ended.exit == Exit::Code(0) {
            return Ok(());
        }
        // Each recorded commit was handed over there. One that holds objects and does not give the commit is
        // damaged, for which Git has the same words, and may still have it.
        let objects = vec![self.verification.join("objects")];
        let holds_nothing = !files(objects).any(|(_, found)| found.is_file());
        Err(io::Error::other(match holds_nothing {
            true => format!(
                "the recorded commit {commit} is lost: neither the hosting nor this machine has it, so it was never pushed or its branch is gone"
            ),
            false => format!(
                "neither the mirror nor the verification repository gave the recorded commit {commit}: {}",
                String::from_utf8_lossy(&fetched.stderr).trim()
            ),
        }))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn put_back(&self, branch: &str, commit: &str) -> io::Result<()> {
        let commit = object_id(commit)?;
        self.put_at(&["-B", branch, &commit])?;
        // a handover takes the whole history, of which the checkout reads the last commit alone, and that of the base
        // where the session merged it
        // shortcut: a file of an older commit is looked for and not read, so a damaged one still refuses each handover;
        // make a bundle here, as a handover does, once one is seen
        self.git(
            Access::Read,
            &[
                "rev-list",
                "--quiet",
                "--objects",
                &commit,
                "--remotes=origin",
            ],
        )
        .map(|_| ())
    }

    // The same for a repository that is only read, which has no branch of the work, also where sessions wrote to it.
    pub fn put_back_read_only(&self, branch: &str, commit: &str) -> io::Result<()> {
        let commit = object_id(commit)?;
        self.put_at(&["--detach", &commit])?;
        // no fault where there is none
        let reference = format!("refs/heads/{branch}");
        self.git(Access::Write, &["update-ref", "-d", &reference])
            .map(|_| ())
    }

    // Whether the clone stands as `put_back_read_only` left it: on no branch, and without that of the work.
    // shortcut: a session that wrote to it, left its branch and deleted it looks the same; compare the files with the
    // commit too once one does that
    pub fn is_only_read(&self, branch: &str) -> io::Result<bool> {
        let reference = format!("refs/heads/{branch}");
        let has = |arguments: &[&str]| {
            let ran = self.git_output(Access::Read, arguments)?;
            answer(arguments, &ran)
        };
        Ok(!has(&["symbolic-ref", "--quiet", "HEAD"])?
            && !has(&["show-ref", "--verify", "--quiet", &reference])?)
    }

    // Checks out with these arguments, of which the last is the commit, and takes away what a dropped session left.
    // shortcut: the settings and the hooks of a dropped session stay, since the installation of a project writes some
    // too, such as `core.hooksPath` or a filter, and nothing would write them again beside its ignored files; make the
    // whole Git directory anew once such a setting is seen to spoil a later session
    fn put_at(&self, at: &[&str]) -> io::Result<()> {
        let git = self.path.join(".git");
        // The checkout tells a changed file by its times, so it passes over one that Git wrote under attributes which the
        // session put here, and it stays converted once they are gone. So the index is made anew, and that before they go,
        // or a put back that is cut short in between would leave the next one no sign of it.
        let attributes = git.join("info/attributes").symlink_metadata();
        if !attributes.is_err_and(|error| error.kind() == io::ErrorKind::NotFound) {
            self.git(Access::Write, &["read-tree", "--empty"])?;
        }
        clear_git_directory(&git)?;
        let sparse = [
            "config",
            "--type=bool",
            "--default=false",
            "--get",
            "core.sparseCheckout",
        ];
        // ended only where a session made one, whose patterns take files away: the end leaves the extension
        // `worktreeConfig` in the configuration, for which some programs refuse to read the clone
        if self.git(Access::Read, &sparse)?.trim() == "true" {
            self.git(Access::Write, &["sparse-checkout", "disable"])?;
        }
        // The checkout passes over a file that a session marked skip-worktree (`S`), and it keeps the mark
        // assume-unchanged (a small letter), under which `git add --all` passes over what a later session changes.
        // Where it has to write another content over a change that either mark hides, it fails. An index made anew has
        // no marks. But every file is written again for it, and one that only a dropped commit tracks stays where it is
        // ignored, so it is made only where there is a mark, or where the names of the files, some 600,000 of them, are
        // more than an execution may print.
        let marked = |file: &str| file.starts_with('S') || file.starts_with(char::is_lowercase);
        let listed = self.git(Access::Read, &["ls-files", "-v"]);
        if listed.map_or(true, |files| files.lines().any(marked)) {
            self.git(Access::Write, &["read-tree", "--empty"])?;
        }
        // The checkout goes by the attributes that it finds in the files: under those of the dropped session they come out
        // converted.
        self.remove_untracked(&[":(glob)**/.gitattributes"])?;
        self.git(
            Access::Write,
            &[&["checkout", "--quiet", "--force"], at].concat(),
        )?;
        // after the checkout, since it makes a stash of the changes that a merge had put aside
        self.git(Access::Write, &["stash", "clear"])?;
        // the rule files first, since one of the dropped session may name with a `!` what a recorded rule ignores
        self.remove_untracked(&[":(glob)**/.gitignore"])?;
        self.remove_untracked(&[])
    }

    pub fn handed_back(&self, branch: &str, start: &str) -> io::Result<Handed> {
        let start = object_id(start)?;
        fresh_directory(&self.bundle)?;
        remove_locks(&self.verification);
        let branch_reference = format!("refs/heads/{branch}");
        let bundled = self.git_output(
            Access::Bundle,
            &["bundle", "create", "--quiet", BUNDLE, &branch_reference],
        )?;
        if bundled.ended.exit != Exit::Code(0) {
            return Ok(Handed::Refused(refusal("cannot bundle", branch, &bundled)));
        }
        let handed_reference = format!("refs/handed/{branch}");
        let fetched = in_verification(&self.verification, self.limit, || {
            self.git_output(
                Access::Verify,
                &[
                    "fetch",
                    "--quiet",
                    "--no-tags",
                    "--no-write-fetch-head",
                    BUNDLE,
                    &format!("+{branch_reference}:{handed_reference}"),
                ],
            )
        })?;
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
        let git = |arguments: &[&str]| self.git_output(Access::Verify, arguments);
        Ok(if descends(git, &start, &commit)? {
            Handed::Descends(commit)
        } else {
            Handed::Refused(format!(
                "the branch {branch} does not descend from commit {start}"
            ))
        })
    }

    // A commit of the session under another author or committer than `identity`, read where no
    // session writes. Only the commits the start does not reach and the origin does not hold
    // count, so the commits of a base branch, a tag or a pull request brought in by a merge are not checked. Git works
    // in the origin, whose heads may have moved past the ones that the clone took.
    // shortcut: what a session merged from a branch that the origin rewrote since, or took away with no pull request,
    // is under no reference and counts as its own; look for it among the objects of the origin once one is seen
    pub fn foreign_commit(
        &self,
        commit: &str,
        start: &str,
        (name, email): &(String, String),
    ) -> io::Result<Option<String>> {
        let (commit, start) = (object_id(commit)?, object_id(start)?);
        let made = self.git(
            Access::Origin,
            &[
                "log",
                "--format=%H%x00%an%x00%ae%x00%cn%x00%ce",
                &commit,
                "--not",
                &start,
                // behind the two ids, which must be there; the refresh for another work may take a head away meanwhile
                "--ignore-missing",
                "--all",
            ],
        )?;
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

    // Before every session, so that the clone has the branches of the origin as they are today, `origin/<base>` among
    // them. One that is gone goes here too, since Git makes no `release/1.0` beside a `release`.
    // shortcut: a tag stays, since a session may have made it, so one that the hosting replaced by a tag below its name
    // refuses the fetch, for which the clone is made anew; take away the tags that the hosting no longer has once a
    // clone made for that is missed
    pub fn fetch(&self) -> io::Result<()> {
        let mut arguments = vec!["-C", CLONE, "fetch", "--quiet", "--prune"];
        // a session that fetched with a depth left the history cut, and no later one could merge the base; Git refuses
        // the option where nothing is cut
        // shortcut: a cut at a commit that only the work has stays, and no later session can merge the base where the
        // objects behind it are still there; make such a clone anew, but not for a cut library, once one is seen
        if self.path.join(".git/shallow").symlink_metadata().is_ok() {
            arguments.push("--unshallow");
        }
        arguments.extend([ORIGIN, "+refs/heads/*:refs/remotes/origin/*"]);
        self.git(Access::WriteFromOrigin, &arguments).map(|_| ())
    }

    // Removes what is untracked and not ignored, at these paths alone where any are named. Git runs until it names nothing
    // more that it removed: what a `.gitignore` of a session names stays in the turn in which that file goes. One that
    // ignores itself, as in a `.venv`, stays with what it names.
    fn remove_untracked(&self, paths: &[&str]) -> io::Result<()> {
        // forced twice, since once leaves a directory that is a repository of its own
        let clean = [&["clean", "-d", "--force", "--force", "--"], paths].concat();
        while !self.git(Access::Write, &clean)?.is_empty() {}
        Ok(())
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
            Access::WriteFromVerification => (
                vec![
                    Grant::writable(&self.path, CLONE),
                    Grant::read_only(&self.verification, VERIFICATION),
                ],
                CLONE,
            ),
            Access::Origin => (
                vec![
                    Grant::read_only(&self.origin, ORIGIN),
                    Grant::read_only(&self.verification, VERIFICATION),
                ],
                ORIGIN,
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
        let mut git = isolated_git(directory, arguments, grants, None);
        if access == Access::Origin {
            // the commits of the session, which the origin does not hold
            git.environment.push((
                "GIT_ALTERNATE_OBJECT_DIRECTORIES".into(),
                format!("{VERIFICATION}/objects"),
            ));
        }
        if matches!(access, Access::Bundle | Access::Read) {
            // no file of cuts, so that the history goes whole also where the session fetched with a depth, and the put
            // back finds what is missing behind a cut
            git.environment
                .push(("GIT_SHALLOW_FILE".into(), String::new()));
        }
        sandbox::run_until(&git, self.limit, &*self.given_up)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pushed {
    Done,
    Rejected(String),
    // this machine does not have the commit, so the remote was not asked
    Lost(String),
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
    // past which each of its Gits is ended by force
    pub limit: Duration,
}

impl Push<'_> {
    pub fn run(&self) -> io::Result<Pushed> {
        let commit = object_id(self.commit)?;
        let target = format!("{commit}:refs/heads/{}", self.branch);
        let verification = vec![Grant::read_only(self.verification, VERIFICATION)];
        let object = format!("{commit}^{{commit}}");
        let git = isolated_git(
            VERIFICATION,
            &["cat-file", "-e", &object],
            verification.clone(),
            None,
        );
        let known = in_verification(self.verification, self.limit, || {
            sandbox::run(&git, self.limit)
        })?;
        if !is_there(&known)? {
            return Ok(Pushed::Lost(format!(
                "the verified commit {commit} is not on this machine"
            )));
        }
        let git = isolated_git(
            VERIFICATION,
            &["push", "--porcelain", self.remote, &target],
            verification,
            Some((self.token.to_string(), self.mediation.clone())),
        );
        let ran = sandbox::run(&git, self.limit)?;
        let stdout = String::from_utf8_lossy(&ran.stdout);
        let stderr = String::from_utf8_lossy(&ran.stderr);
        let told = format!("{} {}", stdout.trim(), stderr.trim());
        Ok(match ran.ended.exit {
            Exit::Code(0) => Pushed::Done,
            _ if stdout.lines().any(refuses) => Pushed::Rejected(told),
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

// Makes the mirror of a repository from the hosting when it is missing or a loss of power emptied it, and brings it up
// to date otherwise, under the isolation and through the mediator. A mirror with no remote stays as it is, and asks no
// token. The caller sees to it that nothing else makes, refreshes, clones or fetches from the mirror meanwhile. Past
// the limit each Git is ended by force.
pub fn mirror(
    mirror: &Path,
    remote: &str,
    token: impl FnOnce() -> Result<String, String>,
    mediation: Mediation,
    limit: Duration,
) -> io::Result<Fetched> {
    fs::create_dir_all(mirror)?;
    // made beside its place and moved there, since what a clone ended by force leaves would pass for a mirror
    let draft = mirror.with_extension("new");
    if emptied(mirror) {
        // out of its place in one step, since one that is half removed would pass for a mirror; the making clears it
        fresh_directory(&draft)?;
        fs::rename(mirror, &draft)?;
        fs::create_dir_all(mirror)?;
    }
    // the place of a mirror stays empty until one was made whole
    let made = fs::read_dir(mirror)?.next().is_some();
    if made {
        // with a default, no remote is an answer of Git, and a Git that fails is no mirror that is up to date
        let named = ["config", "--default", "", "--get", "remote.origin.url"];
        let git = isolated_git(ORIGIN, &named, vec![Grant::read_only(mirror, ORIGIN)], None);
        let ran = sandbox::run(&git, limit)?;
        if ran.ended.exit != Exit::Code(0) {
            return Err(failure(&named, &ran.stderr));
        }
        if ran.stdout.trim_ascii().is_empty() {
            return Ok(Fetched::Done);
        }
    }
    let token = match token() {
        Ok(token) => token,
        Err(refusal) => return Ok(Fetched::Rejected(refusal)),
    };
    let (place, arguments): (&Path, &[&str]) = if made {
        remove_locks(mirror);
        (mirror, &["fetch", "--quiet", "--prune", "origin"])
    } else {
        fresh_directory(&draft)?;
        (&draft, &["clone", "--quiet", "--mirror", remote, ORIGIN])
    };
    let git = isolated_git(
        ORIGIN,
        arguments,
        vec![Grant::writable(place, ORIGIN)],
        Some((token, mediation)),
    );
    let ran = sandbox::run(&git, limit)?;
    if !made && ran.ended.exit == Exit::Code(0) {
        fs::rename(&draft, mirror)?;
    }
    let told = String::from_utf8_lossy(&ran.stderr).trim().to_string();
    Ok(match ran.ended.exit {
        Exit::Code(0) => Fetched::Done,
        _ if REFUSALS.iter().any(|refusal| told.contains(refusal)) => Fetched::Rejected(told),
        _ => Fetched::Failed(told),
    })
}

// Whether a loss of power emptied a file that the mirror needs: Git syncs neither the objects and the references that a
// refresh brings nor the HEAD and the configuration of a mirror that it makes. It does not always say so itself: with
// an emptied HEAD or configuration a mirror has no remote, and with an emptied object a refresh may pass. What an
// emptied `packed-refs` held comes back with the refresh.
// shortcut: an object of several megabytes may be left half written instead, and is not found; read every object with
// `git fsck` once a mirror is seen to stay broken
fn emptied(mirror: &Path) -> bool {
    let needed = ["HEAD", "config", "refs", "objects"].map(|place| mirror.join(place));
    files(needed.into()).any(|(path, found)| {
        // what a Git ended by force leaves with nothing in it, and no later one reads; among the references `tmp_`
        // begins the name of a branch or a tag
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let unfinished = name.ends_with(".lock")
            || name.starts_with("tmp_") && path.starts_with(mirror.join("objects"));
        found.is_file() && found.len() == 0 && !unfinished
    })
}

// The head of a base branch in a mirror, which is the start commit of a work.
pub fn base_head(mirror: &Path, base: &str, limit: Duration) -> io::Result<Option<String>> {
    let reference = format!("refs/heads/{base}^{{commit}}");
    let arguments = ["rev-parse", "--verify", "--quiet", &reference];
    let grants = vec![Grant::read_only(mirror, ORIGIN)];
    let ran = sandbox::run(&isolated_git(ORIGIN, &arguments, grants, None), limit)?;
    match answer(&arguments, &ran)? {
        true => object_id(&String::from_utf8_lossy(&ran.stdout)).map(Some),
        false => Ok(None),
    }
}

// An isolated Git. With the token and the mediator it reaches the hosting and carries the settings of that; with
// neither its source is a local path, and it has no network.
fn isolated_git(
    directory: &str,
    arguments: &[&str],
    grants: Vec<Grant>,
    hosting: Option<(String, Mediation)>,
) -> Execution {
    let settings: &[&str] = match hosting {
        Some(_) => &HOSTING_SETTINGS,
        None => &[],
    };
    let (token, mediation) = hosting.unzip();
    Execution {
        program: GIT.into(),
        arguments: [&GIT_SETTINGS, settings, arguments]
            .concat()
            .iter()
            .map(|argument| argument.to_string())
            .collect(),
        directory: directory.into(),
        grants,
        files: token
            .map(|token| (token, CREDENTIAL.into()))
            .into_iter()
            .collect(),
        environment: GIT_ENVIRONMENT
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect(),
        mediation,
        ..Execution::default()
    }
}

pub fn verification(work: &Path, name: &str) -> PathBuf {
    work.join("verification").join(format!("{name}.git"))
}

// Runs a Git in the verification repository, which is made first where there is none and made anew where the Git fails:
// a loss of power empties what Git did not sync, which is all but the objects. Those stay, since they may be the only
// ones of a commit that was not pushed. The references may go: a handover writes its own, and nothing else reads one.
fn in_verification(
    verification: &Path,
    limit: Duration,
    git: impl Fn() -> io::Result<sandbox::Ran>,
) -> io::Result<sandbox::Ran> {
    if verification.join("HEAD").exists() {
        let ran = git()?;
        if ran.ended.exit == Exit::Code(0) {
            return Ok(ran);
        }
    }
    fs::create_dir_all(verification)?;
    for entry in fs::read_dir(verification)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            fs::remove_file(entry.path())?;
        } else if entry.file_name() != "objects" {
            fs::remove_dir_all(entry.path())?;
        }
    }
    let arguments = ["init", "--quiet", "--bare", VERIFICATION];
    let grants = vec![Grant::writable(verification, VERIFICATION)];
    let made = sandbox::run(&isolated_git(VERIFICATION, &arguments, grants, None), limit)?;
    if made.ended.exit != Exit::Code(0) {
        return Err(failure(&arguments, &made.stderr));
    }
    git()
}

// Whether a commit contains the one that it must start from, told by a verification repository that has the commit.
// `None` where it does not have it. The caller sees to it that no other Git writes there meanwhile.
pub fn contains(
    verification: &Path,
    commit: &str,
    start: Option<&str>,
    limit: Duration,
) -> io::Result<Option<bool>> {
    let commit = object_id(commit)?;
    let start = start.map(object_id).transpose()?;
    if !verification.try_exists()? {
        return Ok(None);
    }
    let git = |arguments: &[&str]| {
        let grants = vec![Grant::read_only(verification, VERIFICATION)];
        sandbox::run(&isolated_git(VERIFICATION, arguments, grants, None), limit)
    };
    let looked = |arguments: &[&str]| in_verification(verification, limit, || git(arguments));
    if !has_commit(looked, &commit)? {
        return Ok(None);
    }
    match start {
        Some(start) => descends(git, &start, &commit).map(Some),
        None => Ok(Some(true)),
    }
}

// Whether the repository of this Git has a commit. With `--ignore-missing` one that is not there is an answer of Git, for
// which a verification repository is not made anew.
fn has_commit(git: impl Fn(&[&str]) -> io::Result<sandbox::Ran>, commit: &str) -> io::Result<bool> {
    let arguments = ["rev-list", "--ignore-missing", "--no-walk", commit];
    let ran = git(&arguments)?;
    let found = String::from_utf8_lossy(&ran.stdout).trim() == commit;
    // Git passes over a commit that it cannot read too, and only says so
    if ran.ended.exit != Exit::Code(0) || !found && !ran.stderr.is_empty() {
        return Err(failure(&arguments, &ran.stderr));
    }
    Ok(found)
}

// Whether the start stands in the history of a commit, asked with this Git in a repository that has the commit.
fn descends(
    git: impl Fn(&[&str]) -> io::Result<sandbox::Ran>,
    start: &str,
    commit: &str,
) -> io::Result<bool> {
    if !has_commit(&git, start)? {
        return Ok(false);
    }
    let arguments = ["merge-base", "--is-ancestor", start, commit];
    answer(&arguments, &git(&arguments)?)
}

// The answer of a Git that ends with 0 for yes and with 1 for no.
fn answer(arguments: &[&str], ran: &sandbox::Ran) -> io::Result<bool> {
    match ran.ended.exit {
        Exit::Code(0) => Ok(true),
        // a bubblewrap that failed ends so too, and says why
        Exit::Code(1) if ran.stderr.is_empty() => Ok(false),
        _ => Err(failure(arguments, &ran.stderr)),
    }
}

// Whether `cat-file -e` found a commit. Git ends with 128 where there is none and where it cannot read it, and a
// bubblewrap that failed ends with 1.
fn is_there(ran: &sandbox::Ran) -> io::Result<bool> {
    match ran.ended.exit {
        Exit::Code(0) => Ok(true),
        Exit::Code(128) => Ok(false),
        _ => Err(failure(&["cat-file", "-e"], &ran.stderr)),
    }
}

// Takes a commit with its history from the verification repository of one work into that of another, under the reference
// to which a handover of the branch goes, so that no maintenance removes it there. Both may be the same repository,
// which then has the commit and gets the reference. The caller sees to it that no other Git writes in either meanwhile.
pub fn bring(
    from: &Path,
    to: &Path,
    branch: &str,
    commit: &str,
    limit: Duration,
) -> io::Result<()> {
    let commit = object_id(commit)?;
    remove_locks(to);
    let arguments = [
        // as a pack, which Git syncs and puts there whole, and not as loose objects, which it does not sync: the files of
        // the first work may go once the commit is recorded
        "-c",
        "fetch.unpackLimit=1",
        "fetch",
        "--quiet",
        "--no-tags",
        "--no-write-fetch-head",
        ORIGIN,
        &format!("+{commit}:refs/handed/{branch}"),
    ];
    let grants = vec![
        Grant::writable(to, VERIFICATION),
        Grant::read_only(from, ORIGIN),
    ];
    let git = isolated_git(VERIFICATION, &arguments, grants, None);
    let fetched = in_verification(to, limit, || sandbox::run(&git, limit))?;
    match fetched.ended.exit {
        Exit::Code(0) => Ok(()),
        _ => Err(failure(&arguments, &fetched.stderr)),
    }
}

fn fresh_directory(directory: &Path) -> io::Result<()> {
    match sandbox::remove_tree(directory) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => fs::create_dir_all(directory),
    }
}

// Removes the locks that a Git ended by force left in a Git directory, each of which refuses every later Git that takes
// it; no reference may have a name that ends so. The caller sees to it that no Git writes there meanwhile. A session
// may have written the directory, so no link is followed, also not one in place of the directory itself. A lock that
// stays is told by the next Git that takes it.
pub fn remove_locks(git: &Path) {
    // Git writes the packed references anew into this file and only where it is not there, so one that is left refuses
    // as a lock does; a branch may have the name, so none goes from a directory below
    let packed = git.join("packed-refs.new");
    for (path, _) in files(vec![git.to_path_buf()]) {
        if path == packed || path.extension().is_some_and(|ending| ending == "lock") {
            let _ = fs::remove_file(path);
        }
    }
}

// Ends the rebase, the sequence of picks and the bisect that a session left in progress in a Git directory, and empties
// `info`, whose rules and attributes no `git status` shows. A checkout ends a merge alone, and `git rebase --abort`
// would bring back the commits that are dropped. No link is followed here either, and what is no directory is told by
// the next Git.
fn clear_git_directory(git: &Path) -> io::Result<()> {
    if !git.symlink_metadata().is_ok_and(|found| found.is_dir()) {
        return Ok(());
    }
    for entry in fs::read_dir(git)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if ["info", "rebase-merge", "rebase-apply", "sequencer"].contains(&name.as_str())
            || name.starts_with("BISECT_")
        {
            sandbox::remove_tree(&entry.path())?;
        }
    }
    // a program that adds a rule finds the directory in every clone
    fs::create_dir(git.join("info"))
}

// What is no directory at the paths and below them. No link is followed, also not one in place of a path itself.
fn files(mut paths: Vec<PathBuf>) -> impl Iterator<Item = (PathBuf, fs::Metadata)> {
    std::iter::from_fn(move || {
        while let Some(path) = paths.pop() {
            match path.symlink_metadata() {
                Ok(found) if found.is_dir() => {
                    let entries = fs::read_dir(path).into_iter().flatten().flatten();
                    paths.extend(entries.map(|entry| entry.path()));
                }
                Ok(found) => return Some((path, found)),
                Err(_) => {}
            }
        }
        None
    })
}

const REFUSALS: [&str; 5] = [
    "Authentication failed",
    "Permission to",
    "Repository not found",
    "The requested URL returned error: 403",
    "protected branch",
];

// The reasons with which a push fails inside the hosting, as GitHub was seen to give them in an outage. `failed to update
// ref` is none of them: Git says it also where another branch is in the way, which does not pass by itself.
const OUTAGES: [&str; 3] = [
    "(Internal Server Error)",
    "(failure)",
    "(remote failed to report status)",
];

// Whether a line of `git push --porcelain` says that the hosting refused the branch.
fn refuses(line: &str) -> bool {
    line.starts_with('!') && !OUTAGES.iter().any(|reason| line.ends_with(reason))
}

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

fn failure(arguments: &[&str], stderr: &[u8]) -> io::Error {
    // the end alone, where Git says why: a filter that a session left in its clone may write as much as it likes before
    let end = &stderr[stderr.len().saturating_sub(2000)..];
    io::Error::other(format!(
        "git {}: {}",
        arguments.join(" "),
        String::from_utf8_lossy(end).trim()
    ))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    use super::*;

    const LIMIT: Duration = Duration::from_secs(600);

    fn host_git(directory: &Path, arguments: &[&str]) -> io::Result<String> {
        let mut git = Command::new("git");
        git.args(GIT_SETTINGS)
            .args(arguments)
            .current_dir(directory)
            .envs(GIT_ENVIRONMENT)
            // the identity as variables: `-c user.name` gives way to the author that Git exports to a hook that runs
            // these tests
            .envs([
                ("GIT_AUTHOR_NAME", "test"),
                ("GIT_AUTHOR_EMAIL", "test@localhost"),
                ("GIT_COMMITTER_NAME", "test"),
                ("GIT_COMMITTER_EMAIL", "test@localhost"),
            ]);
        let output = sandbox::run_unisolated(&mut git)?;
        if !output.status.success() {
            return Err(failure(arguments, &output.stderr));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn commit_all(directory: &Path, message: &str) {
        host_git(directory, &["add", "--all"]).unwrap();
        host_git(directory, &["commit", "--quiet", "--message", message]).unwrap();
    }

    fn origin(root: &Path) -> PathBuf {
        let _ = fs::remove_dir_all(root);
        let origin = root.join("origin");
        fs::create_dir_all(&origin).unwrap();
        host_git(&origin, &["init", "--quiet", "--initial-branch=main"]).unwrap();
        fs::write(origin.join(".gitignore"), "cache/\n").unwrap();
        // its path, so that two repositories made in the same second do not share this commit
        fs::write(origin.join("readme.md"), format!("{}\n", root.display())).unwrap();
        commit_all(&origin, "base");
        origin
    }

    // the clone of api in a work, at the head of `main`
    fn clone_of(origin: &Path, root: &Path) -> WorkClone {
        let place = root.join("work/repositories/api");
        let clone = WorkClone::at(origin, &place, LIMIT).unwrap();
        let base = base_head(origin, "main", LIMIT).unwrap().unwrap();
        fs::create_dir_all(place.parent().unwrap()).unwrap();
        fs::rename(clone.draft(&base).unwrap().path(), place).unwrap();
        clone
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
            mirror(&origin, remote, asked, mediation.clone(), LIMIT).unwrap(),
            Fetched::Done
        );
        let head = host_git(&origin, &["rev-parse", "HEAD"]).unwrap();
        assert_eq!(
            base_head(&origin, "main", LIMIT).unwrap(),
            Some(head.trim().into())
        );
        assert_eq!(base_head(&origin, "gone", LIMIT).unwrap(), None);
        assert_eq!(
            mirror(
                &root.join("missing.git"),
                remote,
                none,
                mediation.clone(),
                LIMIT
            )
            .unwrap(),
            Fetched::Rejected("no login".into())
        );
        // where Git cannot say whether there is a remote, the mirror is not taken as one that is up to date
        fs::write(origin.join(".git/config"), "[core\n").unwrap();
        assert!(mirror(&origin, remote, asked, mediation, LIMIT).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn only_a_git_that_reaches_the_hosting_carries_its_login_and_ends_a_transfer_that_stalls() {
        let stall = ["-c", "http.lowSpeedLimit=1", "-c", "http.lowSpeedTime=60"];
        let git = |hosting| {
            let execution = isolated_git(ORIGIN, &["fetch", "origin"], Vec::new(), hosting);
            let (settings, own) = execution.arguments.split_at(execution.arguments.len() - 2);
            assert_eq!(own, ["fetch", "origin"]);
            let ends_a_stall = settings.windows(stall.len()).any(|some| some == stall);
            (ends_a_stall, execution.files, execution.mediation.is_some())
        };
        let mediation = Mediation {
            roles: PathBuf::new(),
            runtime: PathBuf::new(),
            refused: Vec::new(),
        };
        // programs/executor/tests/isolation.rs shows that a making, a refresh and a push of the factory are such a Git
        let handed = vec![("token".to_string(), PathBuf::from(CREDENTIAL))];
        assert_eq!(git(Some(("token".into(), mediation))), (true, handed, true));
        assert_eq!(git(None), (false, Vec::new(), false));
        // what Git 2.47.3 was seen to say of a stall before and during a transfer: a transient failure, no refusal
        for told in [
            "fatal: unable to access 'https://github.com/owner/api.git/': Operation too slow. Less than 1 bytes/sec transferred the last 60 seconds",
            "error: RPC failed; curl 28 Operation too slow. Less than 1 bytes/sec transferred the last 60 seconds\nfatal: the remote end hung up unexpectedly",
        ] {
            assert!(!REFUSALS.iter().any(|refusal| told.contains(refusal)));
        }
    }

    #[test]
    fn a_push_that_failed_inside_the_hosting_is_no_refusal() {
        // the line of a branch as Git 2.47.3 was seen to print it
        let refused = |said: &str| refuses(&format!("!\t1111:refs/heads/factory/main/w1\t{said}"));
        for failure in [
            "[remote rejected] (Internal Server Error)",
            "[remote rejected] (failure)",
            "[remote failure] (remote failed to report status)",
        ] {
            assert!(!refused(failure), "{failure}");
        }
        for refusal in [
            "[rejected] (fetch first)",
            "[remote rejected] (protected branch hook declined)",
            "[remote rejected] (failed to update ref)",
        ] {
            assert!(refused(refusal), "{refusal}");
        }
        assert!(!refuses("Done"));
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
        let trace = root.join("trace");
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
            // every Git on the host writes its command here, and none in isolation, whose environment is its own
            .env("GIT_TRACE", &trace)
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
        // no Git on the host read a mirror: the ones traced are those of the tests
        let trace = fs::read_to_string(trace).unwrap();
        assert!(trace.contains("git commit"), "{trace}");
        for read in ["remote.origin.url", "--ignore-missing"] {
            assert!(!trace.contains(read), "{read} in {trace}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn put_back_returns_to_the_recorded_commit_and_keeps_ignored_files() {
        let Some(root) = root("put-back") else {
            return;
        };
        let origin = origin(&root);
        let clone = clone_of(&origin, &root);
        let base = base_head(&origin, "main", LIMIT).unwrap().unwrap();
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
        // as a library that a session cloned into its clone
        for library in ["vendor/tool", "cache/tool"] {
            host_git(clone.path(), &["init", "--quiet", library]).unwrap();
        }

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
        // the commit of an earlier session, which the origin does not hold, keeps the identity it was made under
        assert_eq!(
            clone
                .foreign_commit(&built, &built, &identity("owner"))
                .unwrap(),
            None
        );
        // a fetch brings the moved head of the origin along
        clone.fetch().unwrap();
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
        assert!(!clone.path().join("vendor").exists());
        assert!(clone.path().join("cache/kept").exists());
        assert!(clone.path().join("cache/tool/.git").exists());
        let _ = fs::remove_dir_all(&root);
    }

    const UNTRACKED: [&str; 3] = ["status", "--short", "--untracked-files=all"];

    // What a session adds to the rules of Git, with a file that they ignore. The first one ignores the second as well, and
    // takes back what a recorded one ignores.
    fn add_rules(clone: &Path) {
        let package = clone.join("apps/web");
        fs::create_dir_all(&package).unwrap();
        fs::write(clone.join("apps/.gitignore"), "web/\n!cache/\n").unwrap();
        fs::create_dir_all(clone.join("apps/cache")).unwrap();
        fs::write(clone.join("apps/cache/kept"), "ignored\n").unwrap();
        fs::write(package.join(".gitignore"), "local\n").unwrap();
        fs::write(package.join("local"), "left\n").unwrap();
        fs::write(clone.join(".gitattributes"), "* text eol=crlf\n").unwrap();
    }

    #[test]
    fn what_a_dropped_session_had_in_progress_ends_with_the_put_back_and_brings_nothing_back() {
        let Some(root) = root("in-progress") else {
            return;
        };
        let origin = origin(&root);
        let clone = clone_of(&origin, &root);
        let start = base_head(&origin, "main", LIMIT).unwrap().unwrap();
        let git = |arguments: &[&str]| host_git(clone.path(), arguments);
        let commit = |branch: &str, message: &str| {
            fs::write(clone.path().join("readme.md"), message).unwrap();
            commit_all(clone.path(), message);
            clone.branch_commit(branch).unwrap()
        };
        clone.put_back("other", &start).unwrap();
        commit("other", "other");
        clone.put_back("factory/w1", &start).unwrap();
        let (one, two) = (commit("factory/w1", "one"), commit("factory/w1", "two"));
        let place = clone.path().join(".git");
        for (state, arguments) in [
            (
                "rebase-merge",
                &["rebase", "--autostash", "--exec", "false", &start][..],
            ),
            (
                "rebase-apply",
                &["rebase", "--autostash", "--apply", "other"],
            ),
            ("sequencer", &["cherry-pick", &one, &two]),
            ("BISECT_LOG", &["bisect", "start", &two, &start]),
            // the checkout that ends such a merge makes a stash of the changes
            ("MERGE_AUTOSTASH", &["merge", "--autostash", "other"]),
            ("refs/stash", &["stash"]),
        ] {
            git(&["reset", "--quiet", "--hard", &two]).unwrap();
            fs::write(clone.path().join(".gitignore"), "half-done\n").unwrap();
            // most end with an error where they stop in the middle
            let _ = git(arguments);
            assert!(place.join(state).exists(), "{state}");
            clone.put_back("factory/w1", &start).unwrap();
            assert!(!place.join(state).exists(), "{state} stayed");
            assert!(git(&["rebase", "--abort"]).is_err(), "{state}");
            assert_eq!(git(&["stash", "list"]).unwrap(), "", "{state}");
            assert_eq!(clone.branch_commit("factory/w1").unwrap(), start);
        }

        let readme = || fs::read_to_string(clone.path().join("readme.md")).unwrap();
        let recorded = readme();
        git(&["reset", "--quiet", "--hard", &two]).unwrap();
        add_rules(clone.path());
        // one that ignores itself, as `python -m venv` makes it
        let tools = clone.path().join(".venv");
        fs::create_dir(&tools).unwrap();
        fs::write(tools.join(".gitignore"), "*\n").unwrap();
        clone.put_back("factory/w1", &start).unwrap();
        assert_eq!(git(&UNTRACKED).unwrap(), "");
        assert_eq!(readme(), recorded, "a rule that is gone converted it");
        assert!(tools.exists(), "an ignored directory is gone");
        assert!(
            clone.path().join("apps/cache/kept").exists(),
            "a recorded rule ignores it"
        );

        // a session may leave a link in such a place, and in that of the whole Git directory
        let outside = root.join("outside");
        fs::create_dir_all(outside.join("rebase-merge")).unwrap();
        let link = |to: &Path, at: &Path| std::os::unix::fs::symlink(to, at).unwrap();
        link(&outside, &place.join("rebase-merge"));
        clone.put_back("factory/w1", &start).unwrap();
        assert!(place.join("rebase-merge").symlink_metadata().is_err());
        fs::rename(&place, root.join("away")).unwrap();
        link(&outside, &place);
        assert!(clone.put_back("factory/w1", &start).is_err());
        assert!(outside.join("rebase-merge").exists(), "a link was followed");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_put_back_gives_the_files_that_a_session_hid_from_git_and_ends_its_sparse_checkout() {
        let Some(root) = root("sparse") else {
            return;
        };
        let origin = origin(&root);
        for file in ["src/main", "docs/guide"] {
            fs::create_dir_all(origin.join(file).parent().unwrap()).unwrap();
            fs::write(origin.join(file), "base\n").unwrap();
        }
        commit_all(&origin, "directories");
        let clone = clone_of(&origin, &root);
        let start = base_head(&origin, "main", LIMIT).unwrap().unwrap();
        let git = |arguments: &[&str]| host_git(clone.path(), arguments);
        let guide = clone.path().join("docs/guide");
        let put_back = || {
            clone.put_back("factory/w1", &start).unwrap();
            assert_eq!(fs::read_to_string(&guide).unwrap(), "base\n");
            // Git tells an entry that it passes over by another letter
            let files = git(&["ls-files", "-v"]).unwrap();
            assert!(files.lines().all(|file| file.starts_with("H ")), "{files}");
            assert!(git(&["sparse-checkout", "list"]).is_err(), "still sparse");
            assert_eq!(git(&UNTRACKED).unwrap(), "");
        };
        put_back();
        // a session may leave a link to the patterns of another repository
        let (info, other) = (clone.path().join(".git/info"), root.join("other"));
        fs::create_dir(&other).unwrap();
        fs::write(other.join("sparse-checkout"), "src\n").unwrap();
        fs::remove_dir_all(&info).unwrap();
        std::os::unix::fs::symlink(&other, &info).unwrap();
        put_back();
        assert!(
            other.join("sparse-checkout").exists(),
            "a link was followed"
        );

        for mark in ["--skip-worktree", "--assume-unchanged"] {
            let hide = || {
                git(&["update-index", mark, "docs/guide"]).unwrap();
                fs::write(&guide, "hidden\n").unwrap();
                put_back();
            };
            hide();
            // Git checks out no other content over a change that is hidden from it
            fs::write(&guide, "committed\n").unwrap();
            add_rules(clone.path());
            commit_all(clone.path(), "committed");
            hide();
        }
        // the end of a sparse checkout leaves this behind, which some programs that read a repository refuse
        let own_settings = clone.path().join(".git/config.worktree");
        assert!(!own_settings.exists());

        git(&["sparse-checkout", "set", "src"]).unwrap();
        assert!(!guide.exists());
        put_back();

        // Git marks no file that a merge left in conflict, and a later merge would take it away
        for branch in ["other", "factory/w1"] {
            clone.put_back(branch, &start).unwrap();
            fs::write(&guide, branch).unwrap();
            commit_all(clone.path(), branch);
        }
        git(&["sparse-checkout", "set", "src"]).unwrap();
        assert!(git(&["merge", "other"]).is_err());
        put_back();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_clone_that_sessions_wrote_to_turns_read_only_with_the_given_commit_and_nothing_of_theirs()
    {
        let Some(root) = root("turns-read-only") else {
            return;
        };
        let origin = origin(&root);
        for file in ["src/main", "docs/guide"] {
            fs::create_dir_all(origin.join(file).parent().unwrap()).unwrap();
            fs::write(origin.join(file), "base\n").unwrap();
        }
        commit_all(&origin, "directories");
        let clone = clone_of(&origin, &root);
        let start = base_head(&origin, "main", LIMIT).unwrap().unwrap();
        let git = |arguments: &[&str]| host_git(clone.path(), arguments);
        let guide = clone.path().join("docs/guide");
        for branch in ["factory/w1-other", "factory/w1"] {
            clone.put_back(branch, &start).unwrap();
            fs::write(&guide, branch).unwrap();
            commit_all(clone.path(), branch);
        }
        assert!(!clone.is_only_read("factory/w1").unwrap());
        fs::write(clone.path().join("src/main"), "stashed\n").unwrap();
        git(&["stash"]).unwrap();
        assert!(git(&["merge", "factory/w1-other"]).is_err());
        let ignored = clone.path().join("cache/kept");
        fs::create_dir(ignored.parent().unwrap()).unwrap();
        fs::write(&ignored, "ignored\n").unwrap();
        let turned = |left: &str| {
            clone.put_back_read_only("factory/w1", &start).unwrap();
            assert_eq!(git(&["rev-parse", "HEAD"]).unwrap().trim(), start, "{left}");
            assert!(clone.is_only_read("factory/w1").unwrap(), "{left}");
            assert!(git(&["merge", "--abort"]).is_err(), "{left}");
            assert_eq!(git(&["stash", "list"]).unwrap(), "", "{left}");
            assert_eq!(git(&UNTRACKED).unwrap(), "", "{left}");
            assert_eq!(fs::read_to_string(&guide).unwrap(), "base\n", "{left}");
            let files = git(&["ls-files", "-v"]).unwrap();
            assert!(files.lines().all(|file| file.starts_with("H ")), "{files}");
            assert!(git(&["sparse-checkout", "list"]).is_err(), "{left}");
            assert!(ignored.exists(), "{left}");
        };
        turned("a merge in progress and a stash");
        for mark in ["--skip-worktree", "--assume-unchanged"] {
            git(&["update-index", mark, "docs/guide"]).unwrap();
            fs::write(&guide, "hidden\n").unwrap();
            add_rules(clone.path());
            turned(mark);
        }
        git(&["sparse-checkout", "set", "src"]).unwrap();
        assert!(!guide.exists());
        turned("a sparse checkout");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn what_a_dropped_session_wrote_into_the_info_directory_of_git_hides_and_converts_nothing() {
        let Some(root) = root("info") else {
            return;
        };
        let origin = origin(&root);
        let clone = clone_of(&origin, &root);
        let start = base_head(&origin, "main", LIMIT).unwrap().unwrap();
        let git = |arguments: &[&str]| host_git(clone.path(), arguments);
        clone.put_back("factory/w1", &start).unwrap();
        let readme = clone.path().join("readme.md");
        let recorded = fs::read_to_string(&readme).unwrap();
        // as the installation of a project sets it for its hooks
        git(&["config", "core.hooksPath", ".husky"]).unwrap();
        let info = clone.path().join(".git/info");
        let write_rules = || {
            fs::write(info.join("exclude"), "local\n").unwrap();
            fs::write(info.join("attributes"), "* text eol=crlf\n").unwrap();
            fs::write(clone.path().join("local"), "left\n").unwrap();
            // Git writes the file under the rule, and an index younger than the file takes it for unchanged by its times
            fs::remove_file(&readme).unwrap();
            git(&["checkout", "--quiet", "--", "readme.md"]).unwrap();
            assert!(fs::read_to_string(&readme).unwrap().ends_with("\r\n"));
            let file = fs::File::options().append(true).open(&readme).unwrap();
            let before = std::time::SystemTime::now() - Duration::from_secs(60);
            file.set_modified(before).unwrap();
            git(&["update-index", "--refresh"]).unwrap();
        };
        let holds_none = |mode: &str| {
            assert!(
                !clone.path().join("local").exists(),
                "{mode}: a rule hid a file"
            );
            assert_eq!(fs::read_to_string(&readme).unwrap(), recorded, "{mode}");
        };
        write_rules();
        clone.put_back_read_only("factory/w1", &start).unwrap();
        holds_none("read-only");
        write_rules();
        clone.put_back("factory/w1", &start).unwrap();
        holds_none("write");
        fs::write(clone.path().join("local"), "of the next session\n").unwrap();
        assert_eq!(git(&UNTRACKED).unwrap(), "?? local\n");
        assert!(info.is_dir(), "a program that adds a rule there needs it");
        let hooks = git(&["config", "--local", "core.hooksPath"]).unwrap();
        assert_eq!(hooks, ".husky\n");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_commits_that_a_session_merged_from_the_origin_are_not_its_own_also_once_the_origin_moved_on()
     {
        let Some(root) = root("merged-base") else {
            return;
        };
        let origin = origin(&root);
        let start = base_head(&origin, "main", LIMIT).unwrap().unwrap();
        let commit_as = |directory: &Path, name: &str| {
            let author = format!("--author={name} <{name}@localhost>");
            let commit = ["commit", "--quiet", "--allow-empty", &author, "-m", name];
            host_git(directory, &commit).unwrap();
        };
        let in_origin = |arguments: &[&str]| host_git(&origin, arguments).unwrap();
        commit_as(&origin, "colleague");
        // a hotfix that was pushed as a tag alone, beside a tag that names no commit
        in_origin(&["checkout", "--quiet", "--detach"]);
        commit_as(&origin, "hotfix");
        in_origin(&["tag", "v1.0.1"]);
        in_origin(&["tag", "notes", "HEAD:readme.md"]);
        // and a branch with a pull request
        in_origin(&["checkout", "--quiet", "-b", "feature", "main"]);
        commit_as(&origin, "reviewer");
        in_origin(&["update-ref", "refs/pull/12/head", "HEAD"]);
        in_origin(&["checkout", "--quiet", "main"]);
        let clone = clone_of(&origin, &root);
        clone.put_back("factory/w1", &start).unwrap();
        commit_as(clone.path(), "test");
        for merged in ["origin/main", "v1.0.1", "origin/feature"] {
            let merge = ["merge", "--quiet", "--no-edit", merged];
            host_git(clone.path(), &merge).unwrap();
        }
        // the refresh for another work, or for a fresh start of this one, brings a head this clone did not take, and
        // takes away the branch, which the hosting deleted as it merged the pull request
        commit_as(&origin, "colleague");
        in_origin(&["branch", "--quiet", "-D", "feature"]);

        let identity = ("test".to_string(), "test@localhost".to_string());
        let foreign = || {
            let handed = clone.handed_back("factory/w1", &start).unwrap();
            let Handed::Descends(commit) = handed else {
                panic!("{handed:?}");
            };
            clone.foreign_commit(&commit, &start, &identity).unwrap()
        };
        assert_eq!(foreign(), None);
        // a head that Git lists and then cannot read, as one that the refresh for another work takes away meanwhile,
        // ends no check, and a commit that it cannot read always does
        fs::write(origin.join(".git/refs/heads/gone"), "").unwrap();
        assert_eq!(foreign(), None);
        let unread = clone.foreign_commit(&"1".repeat(40), &start, &identity);
        assert!(unread.is_err(), "{unread:?}");
        commit_as(clone.path(), "other");
        assert!(foreign().unwrap().contains("the author other <other@"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_history_that_a_session_cut_with_a_depth_is_handed_back_whole_and_whole_again_after_a_fetch()
     {
        let Some(root) = root("depth") else {
            return;
        };
        let origin = origin(&root);
        let move_on = |to: &str| {
            fs::write(origin.join("notes.md"), to).unwrap();
            commit_all(&origin, to);
        };
        move_on("start");
        let clone = clone_of(&origin, &root);
        let start = base_head(&origin, "main", LIMIT).unwrap().unwrap();
        clone.put_back("factory/w1", &start).unwrap();
        // a session looks for what is new on the hosting, into the branch of the origin too
        let hosting = format!("file://{}", origin.display());
        let looks = |reference: &str| {
            let fetch = ["fetch", "--quiet", "--depth=1", &hosting, reference];
            host_git(clone.path(), &fetch).unwrap();
        };

        looks("main");
        fs::write(clone.path().join("readme.md"), "built\n").unwrap();
        commit_all(clone.path(), "build");
        let built = clone.branch_commit("factory/w1").unwrap();
        let handed = clone.handed_back("factory/w1", &start).unwrap();
        assert_eq!(handed, Handed::Descends(built.clone()));
        // a library that a session fetched so stays cut, and no put back is refused for it
        let library = self::origin(&root.join("library"));
        fs::write(library.join("readme.md"), "library\n").unwrap();
        commit_all(&library, "library");
        let library = format!("file://{}", library.display());
        host_git(clone.path(), &["remote", "add", "library", &library]).unwrap();
        // into the branch `library`, and Git brings `library/main` of the remote up to date with it
        let fetch = ["fetch", "--quiet", "--depth=1", "library", "main:library"];
        host_git(clone.path(), &fetch).unwrap();

        for reference in ["main", "+main:refs/remotes/origin/main"] {
            move_on(&format!("one before {reference}"));
            move_on(reference);
            looks(reference);
            clone.fetch().unwrap();
            clone.put_back("factory/w1", &built).unwrap();
            // the next session merges its base, which Git refuses where nothing it sees is in both histories
            let merge = ["merge", "--quiet", "--no-edit", "origin/main"];
            host_git(clone.path(), &merge).unwrap();
            let merged = fs::read_to_string(clone.path().join("notes.md"));
            assert_eq!(merged.unwrap(), reference);
        }
        assert!(clone.path().join(".git/shallow").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_maintenance_that_a_fetch_starts_ends_before_the_fetch_does() {
        let Some(root) = root("maintenance") else {
            return;
        };
        let origin = origin(&root);
        let clone = clone_of(&origin, &root);
        // each fetch leaves a pack, and the second one makes the clone due for a maintenance, which packs all into one
        for limit in ["fetch.unpackLimit", "gc.autoPackLimit"] {
            host_git(clone.path(), &["config", limit, "1"]).unwrap();
        }
        for moved in ["one", "two"] {
            fs::write(origin.join("readme.md"), moved).unwrap();
            commit_all(&origin, moved);
            clone.fetch().unwrap();
        }
        let left = host_git(clone.path(), &["count-objects", "-v"]).unwrap();
        assert!(left.contains("\npacks: 1\n"), "{left}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn git_on_a_session_written_clone_cannot_reach_the_host() {
        let Some(root) = root("filter") else {
            return;
        };
        let origin = origin(&root);
        let clone = clone_of(&origin, &root);
        let base = base_head(&origin, "main", LIMIT).unwrap().unwrap();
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

    #[test]
    fn an_error_quotes_the_end_of_what_git_says_however_much_a_filter_wrote_before_it() {
        let Some(root) = root("loud-filter") else {
            return;
        };
        let origin = origin(&root);
        let clone = clone_of(&origin, &root);
        let base = base_head(&origin, "main", LIMIT).unwrap().unwrap();
        fs::write(clone.path().join(".git/loud"), "* filter=loud\n").unwrap();
        for (key, value) in [
            ("core.attributesFile", "/factory/clone/.git/loud"),
            ("filter.loud.clean", "cat"),
            (
                "filter.loud.smudge",
                "head --bytes=1000000 /dev/zero >&2; false",
            ),
            ("filter.loud.required", "true"),
        ] {
            host_git(clone.path(), &["config", key, value]).unwrap();
        }
        fs::remove_file(clone.path().join("readme.md")).unwrap();
        let refused = clone.put_back("factory/w1", &base).unwrap_err().to_string();
        assert!(refused.len() < 3000, "{} bytes", refused.len());
        assert!(refused.starts_with("git checkout --quiet --force -B factory/w1 "));
        assert!(refused.ends_with("smudge filter loud failed"), "{refused}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_locks_of_a_git_directory_are_removed_and_nothing_outside_it() {
        let root = std::env::temp_dir().join(format!("repositories-locks-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (git, outside) = (root.join("clone/.git"), root.join("outside"));
        let link = |to: &Path, at: &Path| std::os::unix::fs::symlink(to, at).unwrap();
        for directory in [&git.join("refs/heads/factory"), &outside] {
            fs::create_dir_all(directory).unwrap();
        }
        let left = [
            "index.lock",
            "refs/heads/factory/w1.lock",
            "packed-refs.new",
        ];
        // a branch may have the name of the new packed references
        let kept = ["HEAD", "refs/heads/packed-refs.new"];
        for file in left.iter().chain(&kept) {
            fs::write(git.join(file), "").unwrap();
        }
        // what a session may leave there
        fs::write(outside.join("index.lock"), "").unwrap();
        link(&outside.join("index.lock"), &git.join("HEAD.lock"));
        link(&outside, &git.join("refs/remotes"));
        link(&outside, &root.join("linked"));
        remove_locks(&git);
        remove_locks(&root.join("linked"));
        for file in left.iter().chain(&["HEAD.lock"]) {
            assert!(git.join(file).symlink_metadata().is_err(), "{file} stayed");
        }
        for file in kept {
            assert!(git.join(file).exists(), "{file} is gone");
        }
        assert!(outside.join("index.lock").exists(), "a link was followed");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_commit_is_handed_back_also_where_a_killed_git_left_its_locks_in_the_verification_repository()
     {
        let Some(root) = root("verification-locks") else {
            return;
        };
        let origin = origin(&root);
        let clone = clone_of(&origin, &root);
        let base = base_head(&origin, "main", LIMIT).unwrap().unwrap();
        clone.put_back("factory/w1", &base).unwrap();
        let handed_back = || clone.handed_back("factory/w1", &base).unwrap();
        let verification = verification(&root.join("work"), "api");
        // killed as it made the repository
        fs::create_dir_all(&verification).unwrap();
        fs::write(verification.join("HEAD.lock"), "").unwrap();
        assert_eq!(handed_back(), Handed::Descends(base.clone()));
        // killed as it took the branch
        fs::write(clone.path().join("readme.md"), "built\n").unwrap();
        commit_all(clone.path(), "build");
        fs::write(verification.join("refs/handed/factory/w1.lock"), "").unwrap();
        let built = clone.branch_commit("factory/w1").unwrap();
        assert_eq!(handed_back(), Handed::Descends(built));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_commit_is_handed_back_also_where_a_loss_of_power_emptied_files_of_the_verification_repository()
     {
        let Some(root) = root("verification-emptied") else {
            return;
        };
        let origin = origin(&root);
        let clone = clone_of(&origin, &root);
        let base = base_head(&origin, "main", LIMIT).unwrap().unwrap();
        clone.put_back("factory/w1", &base).unwrap();
        let verification = verification(&root.join("work"), "api");
        let handed_back = || clone.handed_back("factory/w1", &base).unwrap();
        assert_eq!(handed_back(), Handed::Descends(base.clone()));
        // Git syncs the objects that a handover brings and nothing else
        let reference = "refs/handed/factory/w1";
        for emptied in [&["HEAD"][..], &[reference], &["HEAD", "config", reference]] {
            fs::write(clone.path().join("readme.md"), emptied.concat()).unwrap();
            commit_all(clone.path(), "build");
            for file in emptied {
                fs::write(verification.join(file), "").unwrap();
            }
            let built = clone.branch_commit("factory/w1").unwrap();
            assert_eq!(handed_back(), Handed::Descends(built), "{emptied:?}");
        }
        // the objects of a commit that no clone may hold any more are not taken away for it
        let built = clone.branch_commit("factory/w1").unwrap();
        clone.put_back("factory/w1", &base).unwrap();
        fs::write(verification.join("HEAD"), "").unwrap();
        assert_eq!(handed_back(), Handed::Descends(base.clone()));
        host_git(&verification, &["cat-file", "-e", &built]).unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_commit_is_lost_where_nothing_was_handed_over_and_not_where_what_was_is_damaged() {
        let Some(root) = root("verification-lost") else {
            return;
        };
        let origin = origin(&root);
        let clone = clone_of(&origin, &root);
        let base = base_head(&origin, "main", LIMIT).unwrap().unwrap();
        clone.put_back("factory/w1", &base).unwrap();
        fs::write(clone.path().join("readme.md"), "built\n").unwrap();
        commit_all(clone.path(), "build");
        let built = clone.branch_commit("factory/w1").unwrap();
        let handed = clone.handed_back("factory/w1", &base).unwrap();
        assert_eq!(handed, Handed::Descends(built.clone()));
        let verification = verification(&root.join("work"), "api");
        host_git(&verification, &["repack", "-a", "-d", "--quiet"]).unwrap();
        let packs = verification.join("objects/pack");
        let index = fs::read_dir(&packs)
            .unwrap()
            .map(|entry| entry.unwrap().path());
        let mut index = index.filter(|path| path.extension().is_some_and(|kind| kind == "idx"));
        let index = index.next().unwrap();

        let refused = || clone.draft(&built).map(drop).unwrap_err().to_string();
        // Git says of one that is gone no more than of a commit that never was there
        let whole = fs::read(&index).unwrap();
        for damaged in [Some(&whole[..100]), None] {
            fs::remove_file(&index).unwrap();
            if let Some(cut) = damaged {
                fs::write(&index, cut).unwrap();
            }
            let told = refused();
            let kept = format!(
                "neither the mirror nor the verification repository gave the recorded commit {built}: "
            );
            assert!(told.starts_with(&kept), "{told}");
            assert!(
                told.contains("not our ref") && !told.contains("lost"),
                "{told}"
            );
            fs::write(&index, &whole).unwrap();
            clone.draft(&built).unwrap();
        }

        let lost = format!(
            "the recorded commit {built} is lost: neither the hosting nor this machine has it, so it was never pushed or its branch is gone"
        );
        fs::remove_dir_all(&verification).unwrap();
        // the first look leaves an empty repository there
        for _ in 0..2 {
            let told = refused();
            assert_eq!(told, lost);
        }
        let _ = fs::remove_dir_all(&root);
    }

    fn rewritten_history(name: &str) -> Option<(PathBuf, WorkClone, String, String)> {
        let root = root(name)?;
        let origin = origin(&root);
        let clone = clone_of(&origin, &root);
        let base = base_head(&origin, "main", LIMIT).unwrap().unwrap();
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

    fn plain_git(clone: &WorkClone, arguments: &[&str]) -> bool {
        let mut git = Command::new("git");
        let ran = sandbox::run_unisolated(git.args(arguments).current_dir(clone.path())).unwrap();
        ran.status.success()
    }

    fn plain_git_says_it_descends(clone: &WorkClone, start: &str, commit: &str) -> bool {
        plain_git(clone, &["merge-base", "--is-ancestor", start, commit])
    }

    #[test]
    fn a_commit_is_brought_from_the_verification_repository_of_one_work_into_that_of_another_and_stays()
     {
        let Some(root) = root("bring") else {
            return;
        };
        let origin = origin(&root);
        let clone = clone_of(&origin, &root);
        let base = base_head(&origin, "main", LIMIT).unwrap().unwrap();
        clone.put_back("factory/w2", &base).unwrap();
        fs::write(clone.path().join("readme.md"), "built\n").unwrap();
        commit_all(clone.path(), "build");
        let built = clone.branch_commit("factory/w2").unwrap();
        let handed = clone.handed_back("factory/w2", &base).unwrap();
        assert_eq!(handed, Handed::Descends(built.clone()));
        let from = verification(&root.join("work"), "api");
        let to = verification(&root.join("parent"), "api");
        let listing = || -> Vec<_> {
            let mut files: Vec<_> = files(vec![from.clone()])
                .map(|(path, _)| (fs::read(&path).unwrap(), path))
                .collect();
            files.sort();
            files
        };
        let left = listing();
        let whole = |of: &Path| contains(of, &built, Some(&base), LIMIT).unwrap();

        assert_eq!((whole(&from), whole(&to)), (Some(true), None));
        assert!(!to.exists(), "a look made a repository");
        bring(&from, &to, "factory/w1", &built, LIMIT).unwrap();

        let references = || host_git(&to, &["for-each-ref"]).unwrap();
        let brought = format!("{built} commit\trefs/handed/factory/w1\n");
        assert_eq!(references(), brought);
        assert_eq!(listing(), left);
        // Git syncs a pack and no loose object
        let objects = host_git(&to, &["count-objects"]).unwrap();
        assert!(objects.starts_with("0 objects"), "{objects}");
        fs::remove_dir_all(&from).unwrap();
        let maintained = || host_git(&to, &["gc", "--quiet", "--prune=now"]).unwrap();
        maintained();
        assert_eq!(whole(&to), Some(true));
        // a loss of power empties it, and the look that makes it anew takes the references away
        fs::write(to.join("HEAD"), "").unwrap();
        assert_eq!(whole(&to), Some(true));
        assert_eq!(references(), "");
        // as an order that comes again, with nothing left of the first work
        bring(&to, &to, "factory/w1", &built, LIMIT).unwrap();
        assert_eq!(references(), brought);
        maintained();
        assert_eq!(whole(&to), Some(true));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_verification_repository_tells_a_commit_it_lacks_from_one_without_its_start_and_keeps_its_references()
     {
        let Some((root, clone, built, orphan)) = rewritten_history("contains") else {
            return;
        };
        let handed = clone.handed_back("factory/w1", &built).unwrap();
        assert!(matches!(handed, Handed::Refused(_)), "{handed:?}");
        let verification = verification(&root.join("work"), "api");
        let of = |commit: &str, start| contains(&verification, commit, start, LIMIT);
        let references = || host_git(&verification, &["for-each-ref"]).unwrap();
        let handed = references();
        let unknown = "1".repeat(40);
        assert_eq!(of(&orphan, None).unwrap(), Some(true));
        assert_eq!(of(&orphan, Some(&orphan)).unwrap(), Some(true));
        // one that it has and that is no ancestor, and one that it lacks
        for start in [&built, &unknown] {
            assert_eq!(of(&orphan, Some(start)).unwrap(), Some(false));
        }
        assert_eq!(of(&unknown, None).unwrap(), None);
        assert_eq!(references(), handed);
        for no_id in ["", "--all", "main"] {
            assert!(of(no_id, None).is_err() && of(&orphan, Some(no_id)).is_err());
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_git_that_failed_tells_nothing_of_a_commit_and_its_start() {
        let (start, commit) = ("1".repeat(40), "2".repeat(40));
        let ran = |exit, stdout: &str, stderr: &str| sandbox::Ran {
            ended: sandbox::Ended { exit, lost: None },
            stdout: stdout.into(),
            stderr: stderr.into(),
        };
        // what the look for the start gives, and then the look at the history
        let told = |looked: &dyn Fn() -> sandbox::Ran, compared: &dyn Fn() -> sandbox::Ran| {
            let git = |arguments: &[&str]| {
                Ok(match arguments[0] {
                    "merge-base" => compared(),
                    _ => looked(),
                })
            };
            descends(git, &start, &commit).ok()
        };
        let found = || ran(Exit::Code(0), &start, "");
        // one that is ended by force, and a bubblewrap that fails on a machine with no more tasks
        for (exit, said) in [
            (Exit::Signal(9), ""),
            (Exit::Code(1), "bwrap: Can't fork for pid 1"),
        ] {
            let failed = || ran(exit, "", said);
            assert_eq!(told(&failed, &found), None, "{exit}");
            assert_eq!(told(&found, &failed), None, "{exit}");
            assert!(is_there(&failed()).is_err(), "{exit}");
        }
        assert_eq!(told(&found, &found), Some(true));
        // the answers of Git that there is no such commit, and that it is no ancestor
        assert_eq!(told(&|| ran(Exit::Code(0), "", ""), &found), Some(false));
        assert_eq!(told(&found, &|| ran(Exit::Code(1), "", "")), Some(false));
        let none = ran(Exit::Code(128), "", "fatal: Not a valid object name");
        assert!(!is_there(&none).unwrap());
    }

    #[test]
    fn a_git_that_could_not_run_tells_nothing_of_a_clone_a_mirror_or_a_commit() {
        let Some(root) = root("could-not-run") else {
            return;
        };
        let origin = origin(&root);
        let clone = clone_of(&origin, &root);
        let base = base_head(&origin, "main", LIMIT).unwrap().unwrap();
        clone.put_back("factory/w1", &base).unwrap();
        // bubblewrap enters no directory without the search permission, and ends with the status of an answer that is no
        let search = |mode| {
            for place in [clone.path(), &origin] {
                fs::set_permissions(place, fs::Permissions::from_mode(mode)).unwrap();
            }
        };
        search(0o644);
        let told = [
            clone.is_only_read("factory/w1").map(|_| ()),
            base_head(&origin, "main", LIMIT).map(|_| ()),
            clone.take(&base),
        ];
        search(0o755);
        for told in told {
            let told = told.map_err(|error| error.to_string()).unwrap_err();
            assert!(told.contains("bwrap: Can't chdir to "), "{told}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_chain_of_directories_deeper_than_any_path_beside_the_bundle_holds_no_later_handover() {
        let Some((root, clone, _, commit)) = rewritten_history("deep-bundle") else {
            return;
        };
        // as a program leaves it that the session named in its clone, and that Git runs for an object it lacks
        let mut chain = Command::new("sh");
        chain.args(["-c", "mkdir -p $(printf 'd/%.0s' $(seq 15000))"]);
        chain.current_dir(root.join("work/verification/api.bundle"));
        let made = sandbox::run_unisolated(&mut chain).unwrap();
        assert!(made.status.success(), "{made:?}");

        let handed = clone.handed_back("factory/w1", &commit).unwrap();

        assert_eq!(handed, Handed::Descends(commit));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_replace_ref_cannot_fake_the_descent_of_a_handed_back_commit() {
        let Some((root, clone, built, orphan)) = rewritten_history("replace") else {
            return;
        };
        assert!(plain_git(&clone, &["replace", "--graft", &orphan, &built]));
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
