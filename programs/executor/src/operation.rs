use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use contracts::{
    AskedFile, BringCommits, BringReport, Bytes, EndRefused, EndRefusedEnd, EndRemoved,
    EndRemovedEnd, EndReport, EndWork, FOLDER_LIMIT, Failure, HeldReport, HeldWork, MachineStop,
    PrepareReport, PrepareWork, PushBranch, PushReport, ReadUnfinished, RepositoryCommit,
    UNRESOLVED_EXECUTION, UnfinishedReport,
};
use repositories::{Fetched, Push, Pushed};
use sandbox::Mediation;

use crate::session::{self, EngineWatch, Failed};
use crate::{Options, locks, readiness};

pub const HOST: &str = "github.com";
// where the mediator of a push has its socket and its log, below the directory of the work
pub const RUNTIME: &str = "operation/run";
// what the owner does at a stop for a login that does not work
const LOG_IN: &str = "; log in to `gh` on this machine and answer `retry`";
// of the files of a work, the one that holds the time of its filing
const FILED: &str = "filed";

// The directory of a work, where this filing of it made it. That of another filing counts as not there, and so does one
// that tells none: every store counts its works from w1.
// shortcut: two works of one number that were filed in the same second, each to a store of its own, count as one; let
// the orders name the store too once that is met
fn held(options: &Options, work: &str, filed_at: u64) -> Result<Option<PathBuf>, String> {
    let directory = options.state.join("works").join(single(work)?);
    let filed = directory.join(FILED);
    match fs::read(&filed) {
        Ok(told) => Ok((told == filed_at.to_string().as_bytes()).then_some(directory)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(format!("cannot read {}: {error}", filed.display())),
    }
}

// The same for an order that fills the directory, which is made where it is not there. What stands in its place is
// renamed and not changed, since it may be nowhere else.
pub fn claimed(options: &Options, work: &str, filed_at: u64) -> Result<PathBuf, String> {
    if let Some(directory) = held(options, work, filed_at)? {
        return Ok(directory);
    }
    let directory = options.state.join("works").join(work);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let time = contracts::utc(now.as_secs()).replace(['-', ':'], "");
    let aside = directory.with_file_name(format!("{work}.replaced-{time}"));
    // where one was set aside in this second already, the order is refused and comes again
    match fs::rename(&directory, &aside) {
        Ok(()) => contracts::log(&format!(
            "factory-executor: {} held the files of another filing of {work}, which are now in {}",
            directory.display(),
            aside.display()
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "cannot rename {} to {}: {error}",
                directory.display(),
                aside.display()
            ));
        }
    }
    let filed = directory.join(FILED);
    fs::create_dir_all(&directory)
        .and_then(|()| File::create(&filed))
        .and_then(|mut file| {
            file.write_all(filed_at.to_string().as_bytes())?;
            // before anything is beside it, or a loss of power could leave files of the work that tell no filing
            file.sync_all()
        })
        .map_err(|error| {
            // or each further try would set one more aside
            let _ = (fs::remove_file(&filed), fs::remove_dir(&directory));
            format!("cannot write {}: {error}", filed.display())
        })?;
    Ok(directory)
}

// The mirror of `github:<owner>/<repository>` on this machine, and its address on the hosting.
pub fn mirror_of(state: &Path, address: &str) -> Result<(PathBuf, String), String> {
    let refused = || format!("refused the address `{}`", contracts::escaped(address));
    let slug = address.strip_prefix("github:").ok_or_else(refused)?;
    let (owner, repository) = slug.split_once('/').ok_or_else(refused)?;
    single(owner)
        .and(single(repository))
        .map_err(|_| refused())?;
    Ok((
        state
            .join("mirrors/github")
            .join(owner)
            .join(format!("{repository}.git")),
        format!("https://{HOST}/{owner}/{repository}.git"),
    ))
}

// The token of the login of `gh` on this machine, asked at every use and kept nowhere.
fn hosting_token() -> Result<String, String> {
    contracts::login_token(gh_auth_token(readiness::ANSWER)).map_err(|refusal| refusal + LOG_IN)
}

// The question alone, which the readiness check asks too and whose answer it words itself.
pub fn gh_auth_token(limit: Duration) -> io::Result<Output> {
    let arguments = ["auth", "token", "--hostname", HOST];
    sandbox::run_unisolated_within(Command::new("gh").args(arguments), limit)
}

// The checks of the harness and of the machine before a session of the work, with the installs it needs, then the
// refresh of its mirrors. Once the engine is gone no install goes on and no further mirror is refreshed.
pub fn prepare(options: &Options, order: &PrepareWork, engine: &EngineWatch) -> PrepareReport {
    let harness = match session::harness(options, &order.harness, order.configuration.as_deref()) {
        Ok(harness) => harness,
        Err(Failed::Cut(reason, _)) => return PrepareReport::Held { reason },
        Err(
            Failed::Other(missing) | Failed::NotReady(_, missing) | Failed::Unresolved(missing),
        ) => {
            return PrepareReport::Refused {
                failure: refusal(missing),
            };
        }
    };
    if let Err(error) = readiness::gate() {
        let error = failed(&order.work, readiness::NO_EXECUTION.into(), &error);
        return PrepareReport::Refused {
            failure: failure(error),
        };
    }
    let stopped = |stop| PrepareReport::Stopped { stop };
    match session::identity(readiness::ANSWER) {
        Ok(Some(_)) => {}
        Ok(None) => return stopped(MachineStop::NoCommitIdentity),
        Err(fault) => {
            return PrepareReport::Refused {
                failure: refusal(format!("the commit identity {fault}")),
            };
        }
    }
    // a tool of the host is a program in /usr/bin, which every session sees
    if let Some(tool) = order
        .host_tools
        .iter()
        .find(|tool| component(tool).is_err() || !Path::new("/usr/bin").join(tool).is_file())
    {
        return stopped(MachineStop::HostToolMissing {
            tool: contracts::escaped(tool),
        });
    }
    let toolchains = [&order.toolchains, harness.tools()].concat();
    if let Err((toolchain, cause)) = session::toolchains(&options.state, &toolchains, engine) {
        return stopped(MachineStop::ToolchainInstallFailed { toolchain, cause });
    }
    match heads(options, order, engine) {
        Ok(Ok(heads)) => PrepareReport::Prepared { heads },
        Ok(Err(report)) => report,
        Err(error) => PrepareReport::Refused {
            failure: failure(error),
        },
    }
}

type Heads = Result<Vec<RepositoryCommit>, PrepareReport>;

fn heads(
    options: &Options,
    order: &PrepareWork,
    engine: &EngineWatch,
) -> Result<Heads, (&'static str, String)> {
    let other = |description: String| ("executor-failed", description);
    let work = claimed(options, &order.work, order.filed_at).map_err(other)?;
    let mut heads = Vec::new();
    for repository in &order.repositories {
        let (mirror, remote) = mirror_of(&options.state, &repository.address).map_err(other)?;
        if let Some(base) = &repository.base
            && !branch(base)
        {
            return Err(other(format!(
                "refused the base {}",
                contracts::escaped(base)
            )));
        }
        // no other order is in the mirror until its head is read, and this one is in one mirror at a time
        let Some(_mirror) = locks::lock_unless(&mirror, || engine.gave_up()) else {
            return Err(other("the engine gave up the preparation".into()));
        };
        let fetched = repositories::mirror(
            &mirror,
            &remote,
            hosting_token,
            Mediation {
                roles: options.roles.clone(),
                runtime: work.join("session").join("run"),
                refused: Vec::new(),
            },
            options.git_limit,
        )
        .or_else(|error| match may_pass_later(&error) {
            true => Ok(Fetched::Failed(error.to_string())),
            false => {
                let context = format!("cannot refresh the mirror of {}", repository.name);
                Err(failed(&order.work, context, &error))
            }
        })?;
        let stop = |cause: String| PrepareReport::Stopped {
            stop: MachineStop::HostingRefused {
                cause: contracts::escaped(&cause),
            },
        };
        match fetched {
            Fetched::Done => {}
            Fetched::Rejected(cause) => {
                return Ok(Err(stop(format!(
                    "the mirror of {} was refused: {}",
                    repository.name,
                    login_said(cause)
                ))));
            }
            Fetched::Failed(reason) => {
                return Ok(Err(PrepareReport::Failed {
                    reason: contracts::escaped(&format!("{}: {reason}", repository.name)),
                }));
            }
        }
        let Some(base) = &repository.base else {
            continue;
        };
        match repositories::base_head(&mirror, base, options.git_limit) {
            Ok(Some(commit)) => heads.push(RepositoryCommit {
                repository: repository.name.clone(),
                commit,
            }),
            Ok(None) => {
                return Ok(Err(stop(format!(
                    "the repository {} has no branch {base}",
                    repository.name
                ))));
            }
            Err(error) => {
                let context = format!("cannot read the base of {}", repository.name);
                return Err(failed(&order.work, context, &error));
            }
        }
    }
    Ok(Ok(heads))
}

pub fn push(options: &Options, order: &PushBranch) -> PushReport {
    match pushed(options, order) {
        Ok(Pushed::Done) => PushReport::Pushed,
        Ok(Pushed::Rejected(reason)) => PushReport::Rejected {
            reason: contracts::escaped(&login_said(reason)),
            lost: None,
        },
        Ok(Pushed::Lost(reason)) => PushReport::Rejected {
            reason: contracts::escaped(&reason),
            lost: Some(true),
        },
        Ok(Pushed::Failed(reason)) => PushReport::Failed {
            reason: contracts::escaped(&reason),
        },
        Err(error) => PushReport::Refused {
            failure: failure(error),
        },
    }
}

fn pushed(options: &Options, order: &PushBranch) -> Result<Pushed, (&'static str, String)> {
    let other = |description: String| ("executor-failed", description);
    let repository = component(&order.repository).map_err(other)?;
    let handed_over = held(options, &order.work, order.filed_at)
        .map_err(other)?
        .map(|work| (repositories::verification(&work, repository), work))
        .filter(|(verification, _)| verification.exists());
    let Some((verification, work)) = handed_over else {
        // the engine tells it where the branch does not hold the commit either
        return Ok(Pushed::Lost(format!(
            "nothing was pushed, since the recorded commit {} is lost: this machine does not have it, and it was never pushed before or its branch is gone or moved on",
            order.commit
        )));
    };
    if !slug(&order.slug) || !branch(&order.branch) {
        return Err(other(format!(
            "refused the address {} or the branch {}",
            contracts::escaped(&order.slug),
            contracts::escaped(&order.branch)
        )));
    }
    readiness::gate()
        .map_err(|error| failed(&order.work, readiness::NO_EXECUTION.into(), &error))?;
    let token = match hosting_token() {
        Ok(token) => token,
        Err(refusal) => return Ok(Pushed::Rejected(refusal)),
    };
    let remote = format!("https://{HOST}/{}.git", order.slug);
    let outcome = Push {
        verification: &verification,
        commit: &order.commit,
        remote: &remote,
        branch: &order.branch,
        token: &token,
        mediation: Mediation {
            roles: options.roles.clone(),
            runtime: work.join(RUNTIME),
            refused: Vec::new(),
        },
        limit: options.git_limit,
    }
    .run()
    .or_else(|error| match may_pass_later(&error) {
        true => Ok(Pushed::Failed(error.to_string())),
        false => {
            let context = format!("cannot push {}", order.repository);
            Err(failed(&order.work, context, &error))
        }
    })?;
    contracts::log(&format!(
        "factory-executor: {} pushed {} to {} on {}: {:?}",
        order.work, order.commit, order.branch, order.slug, outcome
    ));
    Ok(outcome)
}

// The two works of an order that brings commits, that with the lower number first: every order takes the locks in this
// order, so no two wait for each other. It is asked before the first lock, since an order whose names lead to one
// place would wait for itself for good.
pub fn both_works(order: &BringCommits) -> Result<[&str; 2], Failure> {
    let both = single(&order.work).and_then(|work| Ok([work, single(&order.from)?]));
    let mut both = both.map_err(refusal)?;
    if order.work == order.from {
        let same = format!("refused to bring the commits of {} to itself", order.work);
        return Err(refusal(same));
    }
    both.sort_by_key(|work| (work.len(), *work));
    Ok(both)
}

// Brings commits of one work to another, those of a parent to its child or those of the child back, with the locks of
// both works held.
pub fn bring(options: &Options, order: &BringCommits) -> BringReport {
    let (work, from) = (&order.work, &order.from);
    match brought(options, order) {
        Ok(Ok(())) => {
            let commits = order.repositories.iter();
            let commits = commits.map(|of| format!(" {} {}", of.repository, of.commit));
            let commits: String = commits.collect();
            contracts::log(&format!(
                "factory-executor: {work} has the commits of {from}:{commits}"
            ));
            BringReport::Brought
        }
        Ok(Err((repository, cause))) => {
            contracts::log(&format!(
                "factory-executor: {work} gets no commit of {from}: {cause}"
            ));
            BringReport::LacksStart { repository }
        }
        Err(error) => BringReport::Refused {
            failure: failure(error),
        },
    }
}

// The inner error names the repository whose commit does not contain its start, or is nowhere, and says which.
type Brought = Result<(), (String, String)>;

fn brought(options: &Options, order: &BringCommits) -> Result<Brought, (&'static str, String)> {
    let other = |description: String| ("executor-failed", description);
    if !branch(&order.branch) {
        return Err(other(format!(
            "refused the branch {}",
            contracts::escaped(&order.branch)
        )));
    }
    readiness::gate()
        .map_err(|error| failed(&order.work, readiness::NO_EXECUTION.into(), &error))?;
    // the work that gets the commits first, which has them where the order comes again
    let works = [
        (&order.work, order.filed_at),
        (&order.from, order.from_filed_at),
    ];
    let mut places = Vec::new();
    for (work, filed_at) in works {
        if let Some(directory) = held(options, work, filed_at).map_err(other)? {
            places.push((work, directory));
        }
    }
    // each commit is found and checked before the first is brought
    let mut found = Vec::new();
    for asked in &order.repositories {
        let repository = component(&asked.repository).map_err(other)?;
        let mut source = None;
        for (work, directory) in &places {
            let verification = repositories::verification(directory, repository);
            let start = asked.start.as_deref();
            let limit = options.git_limit;
            let contains = repositories::contains(&verification, &asked.commit, start, limit)
                .map_err(|error| {
                    let context = format!("cannot look for the commit of {repository} in {work}");
                    failed(&order.work, context, &error)
                })?;
            if let Some(contains) = contains {
                source = Some((verification, contains));
                break;
            }
        }
        let lacks = |cause: String| {
            let commit = format!("the commit {} of {repository}", asked.commit);
            Ok(Err((asked.repository.clone(), format!("{commit} {cause}"))))
        };
        let (work, from) = (&order.work, &order.from);
        match source {
            Some((verification, true)) => found.push((repository, &asked.commit, verification)),
            Some((_, false)) => {
                let start = asked.start.as_deref().unwrap_or_default();
                return lacks(format!("does not contain {start}"));
            }
            None => {
                let nowhere = match places.iter().any(|(work, _)| *work == from) {
                    true => format!("neither {from} nor {work} has it"),
                    false => format!("it has no files of {from}, and {work} does not have it"),
                };
                return lacks(format!("is not on this machine: {nowhere}"));
            }
        }
    }
    let directory = claimed(options, &order.work, order.filed_at).map_err(other)?;
    for (repository, commit, source) in found {
        let verification = repositories::verification(&directory, repository);
        let limit = options.git_limit;
        repositories::bring(&source, &verification, &order.branch, commit, limit).map_err(
            |error| {
                let context = format!("cannot bring the commit of {repository}");
                failed(&order.work, context, &error)
            },
        )?;
    }
    Ok(Ok(()))
}

pub fn end(options: &Options, order: &EndWork) -> EndReport {
    let removed = held(options, &order.work, order.filed_at).and_then(|held| {
        let Some(directory) = held else {
            return Ok(());
        };
        let failed = |error| format!("cannot remove {}: {error}", directory.display());
        // `filed` goes last, or the next cleanup would not find what this one left
        let mut others = Ok(());
        for entry in fs::read_dir(&directory).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            if entry.file_name() != FILED {
                others = others.and(sandbox::remove_tree(&entry.path()));
            }
        }
        others
            .and_then(|()| sandbox::remove_tree(&directory))
            .map_err(failed)
    });
    match removed {
        Ok(()) => {
            contracts::log(&format!(
                "factory-executor: {} ended, its clones and session files are removed",
                order.work
            ));
            let end = EndRemovedEnd::Removed;
            EndReport::Removed(EndRemoved { end })
        }
        Err(description) => EndReport::Refused(EndRefused {
            end: EndRefusedEnd::Refused,
            failure: refusal(description),
        }),
    }
}

// The files of steps in the copy of the work folder, without what the work folder cannot keep, since the step may be
// unfinished for exactly that.
pub fn unfinished(options: &Options, order: &ReadUnfinished) -> UnfinishedReport {
    let read = held(options, &order.work, order.filed_at).and_then(|held| {
        let root = match held {
            Some(root) if session::left_by(&root, &order.sessions)? => root,
            _ => {
                let (files, asked) = (Vec::new(), None);
                return Ok(UnfinishedReport::Found { files, asked });
            }
        };
        let folder = root.join("folder");
        let (files, _) = session::files_of_steps(&folder)
            .map_err(|error| format!("the files of {}: {error}", order.work))?;
        let asked = match &order.path {
            Some(path) => files
                .iter()
                .find(|file| contracts::escaped(file) == *path)
                .map(|file| {
                    // over the limit of a handover, so the file that broke it can be read
                    session::read_regular(&folder, file, FOLDER_LIMIT)
                        .map(|content| AskedFile {
                            path: path.clone(),
                            content: Bytes(content),
                        })
                        .map_err(|problem| format!("{path} {problem}"))
                })
                .transpose()?,
            None => None,
        };
        Ok(UnfinishedReport::Found {
            files: files.iter().map(|file| contracts::escaped(file)).collect(),
            asked,
        })
    });
    read.unwrap_or_else(|description| UnfinishedReport::Refused {
        failure: refusal(description),
    })
}

// Each directory of a work with the filing and the last start that its files tell. It changes nothing and waits for no
// order, so one that a cleanup removes meanwhile is left out.
pub fn list(options: &Options) -> HeldReport {
    match held_works(&options.state.join("works")) {
        Ok(works) => HeldReport::Listed { works },
        Err(description) => HeldReport::Refused {
            failure: refusal(description),
        },
    }
}

fn held_works(works: &Path) -> Result<Vec<HeldWork>, String> {
    let unread = |error: io::Error| format!("cannot read {}: {error}", works.display());
    let entries = match fs::read_dir(works) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries.map_err(unread)?,
    };
    let mut held = Vec::new();
    for entry in entries {
        let entry = entry.map_err(unread)?;
        let directory = entry.path();
        let work = entry.file_name().to_string_lossy().into_owned();
        if !directory.is_dir() || work.contains(".replaced-") {
            continue;
        }
        let time = |file| -> Result<Option<u64>, String> {
            let told = session::told_by(&directory.join(file))?;
            Ok(told.and_then(|told| told.trim().parse().ok()))
        };
        let (filed_at, started) = (time(FILED)?, time(session::STARTED)?);
        if directory.is_dir() {
            held.push(HeldWork {
                work: contracts::escaped(&work),
                filed_at,
                started,
            });
        }
    }
    Ok(held)
}

// git's answer to a token the hosting refused, with what the owner does about it
fn login_said(cause: String) -> String {
    match cause.contains("Authentication failed") {
        true => cause + LOG_IN,
        false => cause,
    }
}

fn refusal(description: String) -> Failure {
    Failure {
        code: "executor-failed".into(),
        description: contracts::escaped(&description),
        retry_safe: false,
        problems: Vec::new(),
    }
}

// The refusal of an order with the code and the description that `failed` gives.
fn failure((code, description): (&str, String)) -> Failure {
    Failure {
        code: code.into(),
        ..refusal(description)
    }
}

// Whether a later refresh or push may pass where this one failed with the error: the Git behind a mediator that was not
// ready never ran, and one past its limit was ended by force, so the hosting has refused nothing.
// shortcut: a mediator that can never be ready and a repository whose mirror is never made within the limit are ordered
// again for good, and the work shows no more than `running`; count such a failure as an unfinished step once the owner
// decides so
fn may_pass_later(error: &io::Error) -> bool {
    sandbox::not_ready(error).is_some() || error.kind() == io::ErrorKind::TimedOut
}

// The refusal for an error of the gate or of an isolated Git. An end that could not be confirmed is told by its type
// alone and names the work.
fn failed(work: &str, context: String, error: &io::Error) -> (&'static str, String) {
    match sandbox::unresolved(error) {
        Some(_) => (
            UNRESOLVED_EXECUTION,
            format!("work {work}: {context}: {error}"),
        ),
        None => ("executor-failed", format!("{context}: {error}")),
    }
}

fn single(word: &str) -> Result<&str, String> {
    let plain = !word.is_empty()
        && word
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        && word != "."
        && word != "..";
    match plain && Path::new(word).components().count() == 1 {
        true => Ok(word),
        false => Err(format!("refused the name `{}`", contracts::escaped(word))),
    }
}

// one plain path component with no control character, as a host tool and a repository are named
fn component(word: &str) -> Result<&str, String> {
    let plain = !word.is_empty()
        && word != "."
        && word != ".."
        && !word.contains('/')
        && !word.contains(char::is_control);
    match plain {
        true => Ok(word),
        false => Err(format!("refused the name `{}`", contracts::escaped(word))),
    }
}

fn slug(text: &str) -> bool {
    let mut parts = text.split('/');
    matches!((parts.next(), parts.next(), parts.next()), (Some(owner), Some(name), None) if single(owner).is_ok() && single(name).is_ok())
}

// Whether Git takes the name for a branch, by the rules of `git check-ref-format --branch`, as the engine asks of each
// base that it takes.
pub fn branch(name: &str) -> bool {
    let part = |part: &str| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock");
    name.split('/').all(part)
        && !name.starts_with('-')
        && !name.ends_with('.')
        && name != "HEAD"
        && !name.contains("..")
        && !name.contains("@{")
        && !name.contains(|letter: char| letter.is_control() || " ~^:?*[\\".contains(letter))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;
    use std::net::Shutdown;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc;
    use std::thread;

    use contracts::{
        BringCommitsOrder, CommitToBring, PrepareWorkOrder, PushBranchOrder, ReadUnfinishedOrder,
        RepositoryToPrepare,
    };

    use super::*;

    // the two for an engine that waits for them
    fn prepare(options: &Options, order: &PrepareWork) -> PrepareReport {
        super::prepare(options, order, &EngineWatch::default())
    }

    fn heads(options: &Options, order: &PrepareWork) -> Result<Heads, (&'static str, String)> {
        super::heads(options, order, &EngineWatch::default())
    }

    // the preparation of w1, filed at this time, with no repository and so with nothing that asks the hosting
    fn prepared(filed_at: u64) -> PrepareWork {
        PrepareWork {
            order: PrepareWorkOrder::PrepareWork,
            work: "w1".into(),
            filed_at,
            harness: session::STAND_IN.into(),
            configuration: None,
            repositories: Vec::new(),
            toolchains: Vec::new(),
            host_tools: Vec::new(),
        }
    }

    // the report of a push for which nothing was handed over
    fn lost(commit: &str) -> PushReport {
        PushReport::Rejected {
            reason: format!(
                "nothing was pushed, since the recorded commit {commit} is lost: this machine does not have it, and it was never pushed before or its branch is gone or moved on"
            ),
            lost: Some(true),
        }
    }

    // every name below the directory, and the sum of the content of each file
    fn listing(directory: &Path) -> String {
        let list = "find . | sort; find . -type f -exec sha256sum {} + | sort";
        crate::tests::shell(directory, list)
    }

    #[test]
    fn the_files_of_another_filing_or_of_none_are_not_there_for_an_order_and_a_preparation_sets_them_aside()
     {
        for filed in [Some("1"), Some(""), None] {
            let options = crate::tests::options("another-filing");
            let work = options.state.join("works/w1");
            fs::create_dir_all(work.join("folder/steps")).unwrap();
            fs::create_dir_all(work.join("verification/api.git")).unwrap();
            for (file, content) in [("folder/steps/half.md", "half\n"), ("started", "9")] {
                fs::write(work.join(file), content).unwrap();
            }
            if let Some(filed) = filed {
                fs::write(work.join("filed"), filed).unwrap();
            }
            let left = listing(&work);

            let read = ReadUnfinished {
                order: ReadUnfinishedOrder::ReadUnfinished,
                work: "w1".into(),
                filed_at: 2,
                sessions: vec![9],
                path: Some("steps/half.md".into()),
            };
            let (files, asked) = (Vec::new(), None);
            assert_eq!(
                unfinished(&options, &read),
                UnfinishedReport::Found { files, asked }
            );
            let handed = PushBranch {
                order: PushBranchOrder::PushBranch,
                work: "w1".into(),
                filed_at: 2,
                repository: "api".into(),
                commit: "0".repeat(40),
                slug: "owner/api".into(),
                branch: "factory/main/w1".into(),
            };
            assert_eq!(push(&options, &handed), lost(&handed.commit));
            let ended = EndWork {
                order: contracts::EndWorkOrder::EndWork,
                work: "w1".into(),
                filed_at: 2,
            };
            assert!(matches!(end(&options, &ended), EndReport::Removed(_)));
            assert_eq!(listing(&work), left, "{filed:?}");

            // a second preparation of the filing finds its own
            for _ in 0..2 {
                assert_eq!(heads(&options, &prepared(2)), Ok(Ok(Vec::new())));
                assert_eq!(fs::read_to_string(work.join("filed")).unwrap(), "2");
                fs::write(work.join("prepared"), "Build 1\n").unwrap();
            }
            assert!(work.join("prepared").exists());
            let works = fs::read_dir(options.state.join("works")).unwrap();
            let names = works.map(|entry| entry.unwrap().file_name().into_string().unwrap());
            let mut names: Vec<_> = names.collect();
            names.sort();
            let [own, aside] = &names[..] else {
                panic!("{names:?}");
            };
            assert_eq!(own, "w1");
            let time = aside.strip_prefix("w1.replaced-").unwrap();
            let form: String = time
                .chars()
                .map(|c| if c.is_ascii_digit() { '0' } else { c })
                .collect();
            assert_eq!(form, "00000000T000000Z");
            assert_eq!(listing(&work.with_file_name(aside)), left, "{filed:?}");

            assert!(matches!(end(&options, &ended), EndReport::Removed(_)));
            assert!(!work.exists());
            fs::remove_dir_all(&options.state).unwrap();
        }
    }

    // the order that brings the commits of w2, filed at 2, to w1, filed at 1; each is a repository, a start and a commit
    fn bringing(commits: &[(&str, Option<&str>, &str)]) -> BringCommits {
        BringCommits {
            order: BringCommitsOrder::BringCommits,
            work: "w1".into(),
            filed_at: 1,
            branch: "factory/main/w1".into(),
            from: "w2".into(),
            from_filed_at: 2,
            repositories: commits
                .iter()
                .map(|(repository, start, commit)| CommitToBring {
                    repository: repository.to_string(),
                    start: start.map(str::to_string),
                    commit: commit.to_string(),
                })
                .collect(),
        }
    }

    // the verification repository of a work with the branch of the work at the last of three commits, which it gives
    fn handed_over(options: &Options, work: &str, repository: &str) -> (PathBuf, [String; 3]) {
        let directory = options.state.join("works").join(work);
        let verification = repositories::verification(&directory, repository);
        fs::create_dir_all(&verification).unwrap();
        fs::write(directory.join(FILED), &work[1..]).unwrap();
        // no two repositories have a commit in common
        let made = crate::tests::shell(
            &verification,
            &format!(
                "git init --quiet --bare .; tree=$(git mktree < /dev/null); last=; for said in start build review; do last=$(git commit-tree -m \"{work} {repository} $said\" ${{last:+-p $last}} $tree); echo $last; done; git update-ref refs/handed/factory/main/{work} $last"
            ),
        );
        let commits: Vec<_> = made.lines().map(str::to_string).collect();
        (verification, commits.try_into().unwrap())
    }

    fn references(verification: &Path) -> String {
        let list = "git for-each-ref --format='%(objectname) %(refname)'";
        crate::tests::shell(verification, list)
    }

    #[test]
    fn commits_are_brought_of_every_repository_or_of_none_and_again_once_the_first_work_is_gone() {
        if !sandbox::available() {
            eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
            return;
        }
        let options = crate::tests::options("bring");
        let nowhere = "1".repeat(40);
        if std::env::var_os("FACTORY_TEST_ONCE_MORE").is_none() {
            fs::create_dir_all(&options.state).unwrap();
            let name = "operation::tests::commits_are_brought_of_every_repository_or_of_none_and_again_once_the_first_work_is_gone";
            let told = crate::tests::once_more(&options.state, name);
            // the report names the repository alone, so the log tells why
            for cause in [
                "neither w2 nor w1 has it",
                "it has no files of w2, and w1 does not have it",
            ] {
                let line = format!(
                    "factory-executor: w1 gets no commit of w2: the commit {nowhere} of web is not on this machine: {cause}\n"
                );
                assert!(told.contains(&line), "{told}");
            }
            return fs::remove_dir_all(&options.state).unwrap();
        }
        let (from_api, [api_start, _, api]) = handed_over(&options, "w2", "api");
        let (from_web, [web_start, web_built, web]) = handed_over(&options, "w2", "web");
        let (to_api, [_, own_built, own]) = handed_over(&options, "w1", "api");
        let left = [&from_api, &from_web].map(|of| references(of));
        let held = listing(&options.state.join("works/w1"));
        let lacks_start = |repository: &str| BringReport::LacksStart {
            repository: repository.into(),
        };

        // of two repositories the second lacks its start: it is a commit of another history, or one that is nowhere
        for (start, commit) in [(&api_start, &web), (&web, &web_built)] {
            let order = bringing(&[
                ("api", Some(&api_start), &api),
                ("web", Some(start), commit),
            ]);
            let cause = format!("the commit {commit} of web does not contain {start}");
            let lacking = Ok(Err(("web".to_string(), cause)));
            assert_eq!(brought(&options, &order), lacking);
            assert_eq!(bring(&options, &order), lacks_start("web"));
        }
        // and so it is for a commit that the work itself has
        let order = bringing(&[("api", Some(&own), &own_built)]);
        assert_eq!(bring(&options, &order), lacks_start("api"));
        let order = bringing(&[("api", None, &api), ("web", None, &nowhere)]);
        assert_eq!(bring(&options, &order), lacks_start("web"));
        assert_eq!(listing(&options.state.join("works/w1")), held);

        let order = bringing(&[
            ("api", Some(&api_start), &api),
            ("web", Some(&web_start), &web),
        ]);
        let to_web = repositories::verification(&options.state.join("works/w1"), "web");
        let in_w1 = |commit: &str| format!("{commit} refs/handed/factory/main/w1\n");
        assert_eq!(references(&to_api), in_w1(&own));
        for _ in 0..2 {
            assert_eq!(bring(&options, &order), BringReport::Brought);
            assert_eq!(
                [&to_api, &to_web].map(|of| references(of)),
                [in_w1(&api), in_w1(&web)]
            );
        }
        assert_eq!([&from_api, &from_web].map(|of| references(of)), left);

        let cleanup = EndWork {
            order: contracts::EndWorkOrder::EndWork,
            work: "w2".into(),
            filed_at: 2,
        };
        assert!(matches!(end(&options, &cleanup), EndReport::Removed(_)));
        assert_eq!(bring(&options, &order), BringReport::Brought);
        let order = bringing(&[("web", Some(&web_start), &nowhere)]);
        assert_eq!(bring(&options, &order), lacks_start("web"));
        fs::remove_dir_all(&options.state).unwrap();
    }

    #[test]
    fn no_commit_is_brought_out_of_the_files_of_another_filing_or_into_them() {
        if !sandbox::available() {
            eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
            return;
        }
        let options = crate::tests::options("bring-filing");
        let (_, [start, _, commit]) = handed_over(&options, "w2", "api");
        let (to, _) = handed_over(&options, "w1", "api");
        let order = bringing(&[("api", Some(&start), &commit)]);
        let works = options.state.join("works");
        let left = listing(&works);

        // the files of another filing count as not there for the work that gives, as for a push
        let other = BringCommits {
            from_filed_at: 3,
            ..order.clone()
        };
        let repository = "api".into();
        assert_eq!(
            bring(&options, &other),
            BringReport::LacksStart { repository }
        );
        assert_eq!(listing(&works), left);

        // those in the place of the work that gets them are set aside, as at a preparation
        let filed = works.join("w1").join(FILED);
        fs::write(&filed, "7").unwrap();
        let own = references(&to);
        assert_eq!(bring(&options, &order), BringReport::Brought);
        assert_eq!(fs::read_to_string(&filed).unwrap(), "1");
        let brought = format!("{commit} refs/handed/factory/main/w1\n");
        assert_eq!(references(&to), brought);
        let names = fs::read_dir(&works).unwrap();
        let mut places = names.map(|entry| entry.unwrap().path());
        let aside = places.find(|place| place.to_string_lossy().contains("w1.replaced-"));
        let aside = repositories::verification(&aside.unwrap(), "api");
        assert_eq!(references(&aside), own);

        // a filing that cannot be read may be the one of the order
        for work in ["w1", "w2"] {
            let filed = works.join(work).join(FILED);
            let told = fs::read(&filed).unwrap();
            fs::remove_file(&filed).unwrap();
            fs::create_dir(&filed).unwrap();
            let report = bring(&options, &order);
            assert!(
                matches!(&report, BringReport::Refused { failure } if failure.description.starts_with("cannot read ")),
                "{report:?}"
            );
            fs::remove_dir(&filed).unwrap();
            fs::write(&filed, told).unwrap();
        }
        assert_eq!(references(&to), brought);
        fs::remove_dir_all(&options.state).unwrap();
    }

    #[test]
    fn a_git_that_fails_and_an_order_that_names_no_plain_things_are_refused() {
        if !sandbox::available() {
            eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
            return;
        }
        let options = crate::tests::options("bring-refused");
        let (from, [start, built, commit]) = handed_over(&options, "w2", "api");
        let refused = |order: &BringCommits| match bring(&options, order) {
            BringReport::Refused { failure } => failure.description,
            report => panic!("{order:?}: {report:?}"),
        };
        let order = bringing(&[("api", Some(&start), &commit)]);
        let none = BringCommits {
            branch: "main:evil".into(),
            ..order.clone()
        };
        assert_eq!(refused(&none), "refused the branch main:evil");
        for (repository, start, commit) in [
            ("../api", None, &*commit),
            ("api", Some("--all"), &commit),
            ("api", None, "--all"),
        ] {
            refused(&bringing(&[(repository, start, commit)]));
        }
        // an object that a loss of power emptied: the start, the one between the two, and the commit itself
        let object = |id: &str| from.join("objects").join(&id[..2]).join(&id[2..]);
        for lost in [&start, &built, &commit] {
            let object = object(lost);
            let whole = fs::read(&object).unwrap();
            fs::remove_file(&object).unwrap();
            fs::write(&object, "").unwrap();
            let told = refused(&order);
            let looked = "cannot look for the commit of api in w2: git ";
            assert!(told.starts_with(looked), "{told}");
            fs::write(&object, whole).unwrap();
        }
        // a directory that cannot be entered may hold the commit
        let verification = from.parent().unwrap();
        let mode =
            |mode| fs::set_permissions(verification, fs::Permissions::from_mode(mode)).unwrap();
        mode(0o000);
        let told = refused(&order);
        mode(0o755);
        assert!(
            told.starts_with("cannot look for the commit of api in w2: "),
            "{told}"
        );
        assert!(!options.state.join("works/w1").exists());
        // an object that is gone and that only the fetch asks for
        fs::remove_file(object(&built)).unwrap();
        let told = refused(&bringing(&[("api", None, &commit)]));
        let fetched = "cannot bring the commit of api: git ";
        assert!(told.starts_with(fetched), "{told}");
        fs::remove_dir_all(&options.state).unwrap();
    }

    #[test]
    fn a_directory_whose_filing_cannot_be_read_stays_and_the_orders_on_it_are_refused() {
        let options = crate::tests::options("unread-filing");
        let work = options.state.join("works/w1");
        // a directory in the place of the file is no file that is not there
        fs::create_dir_all(work.join("filed")).unwrap();
        let told = format!(
            "cannot read {}: Is a directory (os error 21)",
            work.join("filed").display()
        );
        let refused = Err(("executor-failed", told.clone()));
        assert_eq!(heads(&options, &prepared(1)), refused);
        let ended = EndWork {
            order: contracts::EndWorkOrder::EndWork,
            work: "w1".into(),
            filed_at: 1,
        };
        let EndReport::Refused(refused) = end(&options, &ended) else {
            panic!("the cleanup passed over it");
        };
        assert_eq!(refused.failure.description, told);
        assert!(work.join("filed").exists());
        fs::remove_dir_all(&options.state).unwrap();
    }

    #[test]
    fn files_of_another_filing_that_cannot_be_set_aside_stay_as_they_were() {
        let options = crate::tests::options("not-aside");
        let work = crate::tests::directory_of_w1(&options);
        fs::write(work.join("kept"), "kept\n").unwrap();
        let left = listing(&work);
        let works = options.state.join("works");
        let mode = |mode| fs::set_permissions(&works, fs::Permissions::from_mode(mode)).unwrap();
        mode(0o555);
        let refused = heads(&options, &prepared(2));
        mode(0o755);
        let Err((_, told)) = refused else {
            panic!("the preparation went on");
        };
        let renames = format!("cannot rename {} to ", work.display());
        assert!(told.starts_with(&renames), "{told}");
        assert_eq!(listing(&work), left);
        fs::remove_dir_all(&options.state).unwrap();
    }

    #[test]
    fn a_cleanup_that_leaves_something_leaves_it_to_be_found_by_the_next_one() {
        if !sandbox::available() {
            eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
            return;
        }
        let mut options = crate::tests::options("cut-cleanup");
        let ended = EndWork {
            order: contracts::EndWorkOrder::EndWork,
            work: "w1".into(),
            filed_at: 1,
        };
        if std::env::var_os("FACTORY_TEST_MACHINE").is_some() {
            options.state = std::env::current_dir().unwrap();
            for _ in 0..2 {
                let report = end(&options, &ended);
                assert!(matches!(report, EndReport::Refused(_)), "{report:?}");
            }
            return;
        }
        let work = crate::tests::directory_of_w1(&options);
        for directory in ["cache", "repositories", "session"] {
            fs::create_dir(work.join(directory)).unwrap();
        }
        // a mount cannot be removed
        let mount = work.join("repositories");
        let mount = mount.to_str().unwrap();
        let test = "operation::tests::a_cleanup_that_leaves_something_leaves_it_to_be_found_by_the_next_one";
        let told = crate::tests::on_a_machine(&options.state, &["--bind", mount, mount], test);
        assert!(told.contains("test result: ok. 1 passed"), "{told}");
        let left = "./filed\n./repositories\n";
        assert!(listing(&work).starts_with(&format!(".\n{left}")));
        assert!(matches!(end(&options, &ended), EndReport::Removed(_)));
        assert!(!work.exists());
        fs::remove_dir_all(&options.state).unwrap();
    }

    #[test]
    fn the_files_of_an_unfinished_step_are_those_of_a_session_that_the_store_knows() {
        let options = crate::tests::options("unfinished-known");
        let work = crate::tests::directory_of_w1(&options);
        fs::create_dir_all(work.join("folder/steps")).unwrap();
        fs::write(work.join("folder/steps/half.md"), "half\n").unwrap();
        let files = |sessions: &[u64]| {
            let order = ReadUnfinished {
                order: ReadUnfinishedOrder::ReadUnfinished,
                work: "w1".into(),
                filed_at: 1,
                sessions: sessions.into(),
                path: None,
            };
            match unfinished(&options, &order) {
                UnfinishedReport::Found { files, .. } => files,
                refused => panic!("{refused:?}"),
            }
        };
        let left = ["steps/half.md"];
        assert_eq!(files(&[7]), [""; 0], "no session was here");
        fs::write(work.join("started"), "9").unwrap();
        assert_eq!(files(&[7, 9]), left);
        assert_eq!(files(&[7]), [""; 0], "of a session newer than a backup");
        fs::write(work.join("started"), "").unwrap();
        assert_eq!(files(&[7]), left, "whose session it was is not known");
        fs::remove_dir_all(&options.state).unwrap();
    }

    #[test]
    fn the_list_of_what_is_held_names_the_filing_and_the_last_start_of_each_work_and_changes_nothing()
     {
        let options = crate::tests::options("held-works");
        let listed = || match list(&options) {
            HeldReport::Listed { mut works } => {
                works.sort_by(|one, other| one.work.cmp(&other.work));
                works
            }
            refused => panic!("{refused:?}"),
        };
        assert_eq!(listed(), []);
        assert!(!options.state.exists());

        let works = options.state.join("works");
        for (work, files) in [
            ("w1", &[("filed", "7"), ("started", "9")][..]),
            ("w2", &[("filed", "8")]),
            ("w3", &[]),
            ("w4", &[("filed", ""), ("started", "")]),
            ("w1.replaced-20261201T101500Z", &[("filed", "6")]),
        ] {
            fs::create_dir_all(works.join(work)).unwrap();
            for (file, told) in files {
                fs::write(works.join(work).join(file), told).unwrap();
            }
        }
        fs::write(works.join("w5"), "no directory\n").unwrap();
        let before = listing(&works);
        // as an order that runs for hours holds it
        let held_by_a_session = locks::lock(&works.join("w1"));
        thread::scope(|scope| {
            let ((says, heard), options) = (mpsc::channel(), &options);
            scope.spawn(move || says.send(list(options)));
            let answer = heard.recv_timeout(Duration::from_secs(10));
            drop(held_by_a_session);
            assert!(answer.is_ok(), "the list waits for the session");
        });
        let held = |work: &str, filed_at, started| HeldWork {
            work: work.into(),
            filed_at,
            started,
        };
        assert_eq!(
            listed(),
            [
                held("w1", Some(7), Some(9)),
                held("w2", Some(8), None),
                held("w3", None, None),
                held("w4", None, None),
            ]
        );
        assert_eq!(listing(&works), before);

        // what cannot be read is no work without a filing
        fs::create_dir(works.join("w3/filed")).unwrap();
        let HeldReport::Refused { failure } = list(&options) else {
            panic!("a list without what could not be read");
        };
        let unread = works.join("w3/filed").display().to_string();
        let told = format!("cannot read {unread}: Is a directory (os error 21)");
        assert_eq!(failure.description, told);
        fs::remove_dir_all(&options.state).unwrap();
    }

    #[test]
    fn a_work_holds_a_mirror_while_its_git_is_in_it_and_no_mirror_while_it_waits_for_another() {
        if !sandbox::available() {
            eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
            return;
        }
        let options = crate::tests::options("mirror-lock");
        let api = crate::tests::mirror(&options);
        let head = repositories::base_head(&api, "main", options.git_limit)
            .unwrap()
            .unwrap();
        let web = api.with_file_name("web.git");
        std::os::unix::fs::symlink(&api, &web).unwrap();
        let repository = |name: &str| RepositoryToPrepare {
            name: name.into(),
            address: format!("github:owner/{name}"),
            base: Some("main".into()),
        };
        let order = PrepareWork {
            order: PrepareWorkOrder::PrepareWork,
            work: "w1".into(),
            filed_at: 1,
            harness: session::STAND_IN.into(),
            configuration: None,
            repositories: vec![repository("api"), repository("web")],
            toolchains: Vec::new(),
            host_tools: Vec::new(),
        };
        let let_go = crate::tests::hold_next_git(&api);
        let in_web = locks::lock(&web);
        thread::scope(|scope| {
            let prepared = scope.spawn(|| heads(&options, &order).unwrap().unwrap());
            let (beside_git, entered) = let_go();
            let left = entered.recv_timeout(Duration::from_secs(5)).is_ok();
            drop(in_web);
            let heads = prepared.join().unwrap();
            assert!(heads.len() == 2 && heads.iter().all(|of| of.commit == head));
            assert!(!beside_git, "another order entered a mirror beside its Git");
            assert!(left, "a work that waits for a mirror held another");
        });
        fs::remove_dir_all(&options.state).unwrap();
    }

    #[test]
    fn a_preparation_whose_engine_goes_ends_the_refresh_it_is_in_and_begins_no_other() {
        if !sandbox::available() {
            eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
            return;
        }
        let options = crate::tests::options("engine-gone");
        if std::env::var_os("FACTORY_TEST_ONCE_MORE").is_none() {
            fs::create_dir_all(&options.state).unwrap();
            let name = "operation::tests::a_preparation_whose_engine_goes_ends_the_refresh_it_is_in_and_begins_no_other";
            crate::tests::once_more(&options.state, name);
            return fs::remove_dir_all(&options.state).unwrap();
        }
        let api = crate::tests::mirror(&options);
        std::os::unix::fs::symlink(&api, api.with_file_name("web.git")).unwrap();
        let repositories = ["api", "web"].map(|name| RepositoryToPrepare {
            name: name.into(),
            address: format!("github:owner/{name}"),
            base: Some("main".into()),
        });
        let order = PrepareWork {
            order: PrepareWorkOrder::PrepareWork,
            work: "w1".into(),
            filed_at: 1,
            harness: session::STAND_IN.into(),
            configuration: None,
            repositories: repositories.into(),
            toolchains: Vec::new(),
            host_tools: Vec::new(),
        };
        let (engine, connection) = UnixStream::pair().unwrap();
        let watch = EngineWatch::start(&connection).unwrap();
        let in_git = crate::tests::hold_git(&api);
        let report = thread::scope(|scope| {
            let report = scope.spawn(|| super::prepare(&options, &order, &watch));
            let (mut pipe, content) = in_git();
            engine.shutdown(Shutdown::Both).unwrap();
            let told = (0..500).any(|_| {
                thread::sleep(Duration::from_millis(20));
                watch.gave_up()
            });
            pipe.write_all(&content).unwrap();
            drop(pipe);
            assert!(told, "the watch does not see that the engine is gone");
            report.join().unwrap()
        });
        let given_up = "the engine gave up the preparation";
        assert!(
            matches!(&report, PrepareReport::Refused { failure } if failure.description == given_up),
            "{report:?}"
        );
        fs::remove_dir_all(&options.state).unwrap();
    }

    #[test]
    fn a_preparation_that_is_given_up_waits_for_no_mirror_that_another_order_refreshes() {
        let options = crate::tests::options("mirror-held");
        let address = "github:owner/api";
        let order = PrepareWork {
            repositories: vec![RepositoryToPrepare {
                name: "api".into(),
                address: address.into(),
                base: Some("main".into()),
            }],
            ..prepared(1)
        };
        // for as long as this test runs
        let _refreshed = locks::lock(&mirror_of(&options.state, address).unwrap().0);
        let (engine, connection) = UnixStream::pair().unwrap();
        let watch = EngineWatch::start(&connection).unwrap();
        let state = options.state.clone();
        let (says, heard) = mpsc::channel();
        thread::spawn(move || says.send(super::heads(&options, &order, &watch)));
        let early = heard.recv_timeout(Duration::from_millis(200));
        assert!(early.is_err(), "it did not wait: {early:?}");
        drop(engine);
        let given_up = (
            "executor-failed",
            "the engine gave up the preparation".into(),
        );
        let told = heard.recv_timeout(Duration::from_secs(5));
        assert_eq!(told, Ok(Err(given_up)));
        fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn a_branch_that_is_gone_refuses_a_preparation_only_where_the_order_names_it_as_a_base() {
        if !sandbox::available() {
            eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
            return;
        }
        let options = crate::tests::options("base-gone");
        let mirror = crate::tests::mirror(&options);
        let heads = |base: Option<&str>| {
            let order = PrepareWork {
                order: PrepareWorkOrder::PrepareWork,
                work: "w1".into(),
                filed_at: 1,
                harness: session::STAND_IN.into(),
                configuration: None,
                repositories: vec![RepositoryToPrepare {
                    name: "api".into(),
                    address: "github:owner/api".into(),
                    base: base.map(String::from),
                }],
                toolchains: Vec::new(),
                host_tools: Vec::new(),
            };
            heads(&options, &order).unwrap()
        };
        assert_eq!(heads(None), Ok(Vec::new()));
        let stop = MachineStop::HostingRefused {
            cause: "the repository api has no branch gone".into(),
        };
        assert_eq!(heads(Some("gone")), Err(PrepareReport::Stopped { stop }));
        // a name may hold more than letters and digits
        for base in ["release/1.0+build", "fix#12", "release@2", "główna"] {
            let made = format!("git branch '{base}' && git rev-parse '{base}'");
            let commit = crate::tests::shell(&mirror, &made).trim().into();
            let repository = "api".into();
            let head = RepositoryCommit { repository, commit };
            assert_eq!(heads(Some(base)), Ok(vec![head]), "{base}");
        }
        fs::remove_dir_all(&options.state).unwrap();
    }

    #[test]
    fn a_missing_program_is_refused_and_a_missing_login_held_before_the_machine_is_asked() {
        if !sandbox::available() {
            eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
            return;
        }
        if std::env::var_os("GIT_CONFIG_GLOBAL").is_none_or(|config| config != "/dev/null") {
            // this test once more, on a machine with no commit identity
            let name = "operation::tests::a_missing_program_is_refused_and_a_missing_login_held_before_the_machine_is_asked";
            let ran = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .output()
                .unwrap();
            let told = String::from_utf8_lossy(&ran.stdout);
            assert!(told.contains("test result: ok. 1 passed"), "{told}");
            return;
        }
        let mut options = crate::tests::options("harness-missing");
        let home = options.state.join("home");
        let login = home.join(sessions::CLAUDE_CODE_LOGIN);
        let order = PrepareWork {
            order: PrepareWorkOrder::PrepareWork,
            work: "w1".into(),
            filed_at: 1,
            harness: session::CLAUDE_CODE.into(),
            configuration: None,
            repositories: Vec::new(),
            toolchains: Vec::new(),
            host_tools: Vec::new(),
        };
        let refused = |options: &Options, order: &PrepareWork| match prepare(options, order) {
            PrepareReport::Refused { failure } => failure.description,
            report => panic!("{report:?}"),
        };
        assert_eq!(
            refused(&options, &order),
            "no location of the program of claude-code is named on this machine: name it with `factory harness program claude-code <path>`"
        );
        crate::programs::name(&options, &order.harness, "/usr/bin/true").unwrap();
        let no_home = "HOME names no home directory to find the login of a harness in";
        assert_eq!(
            refused(&options, &order),
            no_home,
            "an executor with no home says nothing of the login"
        );
        options.owner_home = Some(home.clone());
        let no_login = |title: &str, login: &Path| PrepareReport::Held {
            reason: format!(
                "{title} has no login at {} on this machine: log in with {title} itself",
                login.display()
            ),
        };
        assert_eq!(prepare(&options, &order), no_login("Claude Code", &login));
        fs::create_dir_all(login.parent().unwrap()).unwrap();
        fs::write(&login, "{}").unwrap();
        let stop = MachineStop::NoCommitIdentity;
        assert_eq!(prepare(&options, &order), PrepareReport::Stopped { stop });

        // the login places of an ACP harness and of Codex are looked for by checks of their own
        let release = options.state.join("release");
        fs::create_dir(&release).unwrap();
        for (harness, title, login) in [
            ("opencode", "OpenCode", ".local/share/opencode"),
            (session::CODEX, "Codex", sessions::CODEX_LOGIN),
        ] {
            fs::write(release.join(harness), "").unwrap();
            crate::programs::name(&options, harness, release.to_str().unwrap()).unwrap();
            let harness = harness.into();
            let order = PrepareWork {
                harness,
                ..order.clone()
            };
            options.owner_home = None;
            assert_eq!(refused(&options, &order), no_home, "{title}");
            options.owner_home = Some(home.clone());
            let held = no_login(title, &home.join(login));
            assert_eq!(prepare(&options, &order), held);
        }
        let unreadable = PrepareWork {
            harness: "fake".into(),
            configuration: Some("{".into()),
            ..order
        };
        let told = refused(&options, &unreadable);
        assert!(
            told.starts_with("the configuration of the harness fake is refused: "),
            "{told}"
        );
        fs::remove_dir_all(&options.state).unwrap();
    }

    #[test]
    fn only_plain_addresses_and_branch_names_reach_git() {
        assert!(slug("owner/repo.name"));
        assert!(!slug("owner/repo/extra"));
        assert!(!slug("../repo"));
        // Git itself says of each whether it takes it
        for name in [
            "factory/main/w1",
            "release/1.0+build",
            "fix#12",
            "release@2",
            "główna",
            "@",
            "a./-b",
            "refs/heads/HEAD",
            "a\"'`$(b);{c}|<d>&%2e!,=]",
            "",
            "HEAD",
            "-f",
            "/a",
            "a/",
            "a//b",
            "a/.b",
            "a..b",
            "a.",
            "a.lock",
            "a.lock/b",
            "a@{1}",
            "a b",
            "main ",
            "a\tb",
            "a\nb",
            "a\u{7f}b",
            "a~1",
            "a^",
            "a:b",
            "a?",
            "a*",
            "a[",
            "a\\b",
        ] {
            let mut git = Command::new(repositories::GIT);
            git.args(["check-ref-format", "--branch", name]);
            let taken = git.output().unwrap().status.success();
            assert_eq!(branch(name), taken, "{name:?}");
        }
    }

    #[test]
    fn an_end_of_git_that_cannot_be_confirmed_is_unresolved_by_its_type_and_names_the_work() {
        let typed = io::Error::other(sandbox::Unresolved { namespace: 7 });
        assert_eq!(
            failed("w1", "cannot read the base of api".into(), &typed),
            (
                UNRESOLVED_EXECUTION,
                "work w1: cannot read the base of api: unresolved execution: processes of pid namespace 7 are still alive"
                    .into()
            )
        );
        let said = io::Error::other(typed.to_string());
        assert_eq!(
            failed("w1", "cannot push api".into(), &said),
            (
                "executor-failed",
                "cannot push api: unresolved execution: processes of pid namespace 7 are still alive"
                    .into()
            )
        );
    }

    #[test]
    fn a_mediator_that_is_not_ready_at_a_refresh_or_a_push_is_a_failure_for_a_while() {
        if !sandbox::available() {
            eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
            return;
        }
        let mut options = crate::tests::options("not-ready");
        fs::create_dir_all(&options.state).unwrap();
        let Some(bin) = std::env::var_os("FACTORY_TEST_NOT_READY") else {
            // this test once more, in a process whose `gh` is a program of the test
            crate::tests::program(&options.state, "gh", "#!/bin/sh\necho token\n");
            let name = "operation::tests::a_mediator_that_is_not_ready_at_a_refresh_or_a_push_is_a_failure_for_a_while";
            let ran = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env("FACTORY_TEST_NOT_READY", &options.state)
                .env("PATH", format!("{}:/usr/bin:/bin", options.state.display()))
                .output()
                .unwrap();
            let told = String::from_utf8_lossy(&ran.stdout);
            assert!(told.contains("test result: ok. 1 passed"), "{told}");
            return fs::remove_dir_all(&options.state).unwrap();
        };
        // it ends before it takes a connection, so no Git reaches the hosting
        options.roles = "/usr/bin/false".into();
        let reason = "the network mediator ended before it was ready: exit status: 1";
        let refresh = PrepareWork {
            order: PrepareWorkOrder::PrepareWork,
            work: "w1".into(),
            filed_at: 1,
            harness: session::STAND_IN.into(),
            configuration: None,
            repositories: vec![RepositoryToPrepare {
                name: "web".into(),
                address: "github:owner/web".into(),
                // as once the start commit is recorded, when the mirror is refreshed all the same
                base: None,
            }],
            toolchains: Vec::new(),
            host_tools: Vec::new(),
        };
        let failed = PrepareReport::Failed {
            reason: format!("web: {reason}"),
        };
        assert_eq!(heads(&options, &refresh), Ok(Err(failed)));

        let api = crate::tests::mirror(&options);
        let verification = options.state.join("works/w1/verification");
        fs::create_dir_all(&verification).unwrap();
        std::os::unix::fs::symlink(api.join(".git"), verification.join("api.git")).unwrap();
        let handed = PushBranch {
            order: PushBranchOrder::PushBranch,
            work: "w1".into(),
            filed_at: 1,
            repository: "api".into(),
            commit: repositories::base_head(&api, "main", options.git_limit)
                .unwrap()
                .unwrap(),
            slug: "owner/api".into(),
            branch: "factory/main/w1".into(),
        };
        let failed = PushReport::Failed {
            reason: reason.into(),
        };
        assert_eq!(push(&options, &handed), failed);

        // one that cannot be started at all is a fault of this machine, and the work shows it
        options.roles = options.state.join("gone");
        let gone = "cannot refresh the mirror of web: No such file or directory (os error 2)";
        assert_eq!(
            heads(&options, &refresh),
            Err(("executor-failed", gone.into()))
        );
        assert!(matches!(
            push(&options, &handed),
            PushReport::Refused { .. }
        ));

        // a push of a commit that is not here and one with no login are refused, since neither passes by itself
        let refused = |options: &Options, order: &PushBranch, is_lost: Option<bool>| {
            let pushed = push(options, order);
            let told = matches!(pushed, PushReport::Rejected { lost, .. } if lost == is_lost);
            assert!(told, "{pushed:?}");
        };
        let unknown = PushBranch {
            commit: "1".repeat(40),
            ..handed.clone()
        };
        refused(&options, &unknown, Some(true));

        // a Git that waits for good, here at a configuration that is a pipe, is ended by force and has told nothing
        let _ = crate::tests::hold_git(&api);
        options.git_limit = Duration::from_secs(1);
        let ended = "/usr/bin/git ran for 1 s and was ended by force";
        let mut refresh = refresh;
        refresh.repositories[0].name = "api".into();
        refresh.repositories[0].address = "github:owner/api".into();
        let failed = PrepareReport::Failed {
            reason: format!("api: {ended}"),
        };
        assert_eq!(heads(&options, &refresh), Ok(Err(failed)));
        let failed = PushReport::Failed {
            reason: ended.into(),
        };
        assert_eq!(push(&options, &handed), failed);

        crate::tests::program(Path::new(&bin), "gh", "#!/bin/sh\nexit 1\n");
        refused(&options, &handed, None);
        fs::remove_dir_all(&options.state).unwrap();
    }

    #[test]
    fn a_push_takes_a_repository_named_by_one_plain_path_component() {
        // nothing was handed over here, so a push ends before it asks the hosting anything
        let options = crate::tests::options("push-names");
        let pushed = |repository: &str| {
            push(
                &options,
                &PushBranch {
                    order: PushBranchOrder::PushBranch,
                    work: "w1".into(),
                    filed_at: 1,
                    repository: repository.into(),
                    commit: "0".repeat(40),
                    slug: "owner/api".into(),
                    branch: "factory/main/w1".into(),
                },
            )
        };
        assert_eq!(pushed("c++"), lost(&"0".repeat(40)));
        for name in ["", "..", "web/api", "api\n"] {
            assert!(
                matches!(pushed(name), PushReport::Refused { .. }),
                "{name:?}"
            );
        }
    }
}
