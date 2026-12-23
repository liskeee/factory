use std::fs;
use std::io;
use std::path::Path;

use contracts::{
    EndOrder, EndReport, FOLDER_LIMIT, Failure, FolderFile, MachineStop, PrepareOrder,
    PrepareReport, PushOrder, PushReport, RepositoryCommit, UnfinishedOrder, UnfinishedReport,
};
use repositories::{Fetched, Push, Pushed};
use sandbox::Mediation;

use crate::{Options, session};

pub const HOST: &str = "github.com";

// The mirror of `github:<owner>/<repository>` on this machine, and its address on the hosting.
pub fn mirror_of(state: &Path, address: &str) -> Result<(std::path::PathBuf, String), String> {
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

// The checks of the machine before a session of the work, then the refresh of its mirrors.
pub fn prepare(options: &Options, order: &PrepareOrder) -> PrepareReport {
    let stopped = |stop| PrepareReport::Stopped { stop };
    if crate::session::identity().is_none() {
        return stopped(MachineStop::NoCommitIdentity);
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
    if let Err((toolchain, cause)) = crate::session::toolchains(&options.state, &order.toolchains) {
        return stopped(MachineStop::ToolchainInstallFailed { toolchain, cause });
    }
    match heads(options, order) {
        Ok(Ok(heads)) => PrepareReport::Prepared { heads },
        Ok(Err(report)) => report,
        Err((code, description)) => PrepareReport::Refused {
            failure: Failure {
                code: code.into(),
                ..refusal(description)
            },
        },
    }
}

type Heads = Result<Vec<RepositoryCommit>, PrepareReport>;

fn heads(options: &Options, order: &PrepareOrder) -> Result<Heads, (&'static str, String)> {
    let other = |description: String| ("executor-failed", description);
    let work = options
        .state
        .join("works")
        .join(single(&order.work).map_err(other)?);
    let mut heads = Vec::new();
    for repository in &order.repositories {
        let (mirror, remote) = mirror_of(&options.state, &repository.address).map_err(other)?;
        if !branch(&repository.base) {
            return Err(other(format!(
                "refused the base {}",
                contracts::escaped(&repository.base)
            )));
        }
        let fetched = repositories::mirror(
            &mirror,
            &remote,
            || contracts::hosting_token(HOST),
            Mediation {
                roles: options.roles.clone(),
                runtime: work.join("session").join("run"),
                refused: Vec::new(),
            },
        )
        .map_err(|error| {
            let context = format!("cannot refresh the mirror of {}", repository.name);
            failed(&order.work, context, &error)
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
        match repositories::base_head(&mirror, &repository.base) {
            Ok(Some(commit)) => heads.push(RepositoryCommit {
                repository: repository.name.clone(),
                commit,
            }),
            Ok(None) => {
                return Ok(Err(stop(format!(
                    "the repository {} has no branch {}",
                    repository.name, repository.base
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

pub fn push(options: &Options, order: &PushOrder) -> PushReport {
    match pushed(options, order) {
        Ok(Pushed::Done) => PushReport::Pushed,
        Ok(Pushed::Rejected(reason)) => PushReport::Rejected {
            reason: contracts::escaped(&login_said(reason)),
        },
        Ok(Pushed::Failed(reason)) => PushReport::Failed {
            reason: contracts::escaped(&reason),
        },
        Err((code, description)) => PushReport::Refused {
            failure: Failure {
                code: code.into(),
                ..refusal(description)
            },
        },
    }
}

fn pushed(options: &Options, order: &PushOrder) -> Result<Pushed, (&'static str, String)> {
    let other = |description: String| ("executor-failed", description);
    let work = options
        .state
        .join("works")
        .join(single(&order.work).map_err(other)?);
    let verification =
        repositories::verification(&work, component(&order.repository).map_err(other)?);
    if !verification.join("HEAD").exists() {
        return Ok(Pushed::Rejected(format!(
            "no commit of {} was handed over on this machine",
            order.repository
        )));
    }
    if !slug(&order.slug) || !branch(&order.branch) {
        return Err(other(format!(
            "refused the address {} or the branch {}",
            contracts::escaped(&order.slug),
            contracts::escaped(&order.branch)
        )));
    }
    let token = match contracts::hosting_token(HOST) {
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
            runtime: work.join("operation").join("run"),
            refused: Vec::new(),
        },
    }
    .run()
    .map_err(|error| {
        let context = format!("cannot push {}", order.repository);
        failed(&order.work, context, &error)
    })?;
    eprintln!(
        "factory-executor: {} pushed {} to {} on {}: {:?}",
        order.work, order.commit, order.branch, order.slug, outcome
    );
    Ok(outcome)
}

pub fn end(options: &Options, order: &EndOrder) -> EndReport {
    let removed = single(&order.work).and_then(|work| {
        let directory = options.state.join("works").join(work);
        match session::remove_tree(&directory) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("cannot remove {}: {error}", directory.display())),
        }
    });
    match removed {
        Ok(()) => {
            eprintln!(
                "factory-executor: {} ended, its clones and session files are removed",
                order.work
            );
            EndReport::Removed
        }
        Err(description) => EndReport::Refused {
            failure: refusal(description),
        },
    }
}

// The files of steps in the copy of the work folder. A link, a special file and a name that is not
// UTF-8 are left out, since the step may be unfinished for exactly such a file.
pub fn unfinished(options: &Options, order: &UnfinishedOrder) -> UnfinishedReport {
    let read = single(&order.work).and_then(|work| {
        let folder = options.state.join("works").join(work).join("folder");
        let mut files = Vec::new();
        let steps = folder.join("steps");
        // a session may have put a link in place of the directory itself
        if steps.symlink_metadata().is_ok_and(|found| found.is_dir()) {
            regular_files(&steps, "steps", &mut files)
                .map_err(|error| format!("the files of {work}: {error}"))?;
        }
        let asked = match &order.path {
            Some(path) => files
                .iter()
                .find(|file| contracts::escaped(file) == *path)
                .map(|file| {
                    // over the limit of a handover, so the file that broke it can be read
                    session::read_regular(&folder.join(file), FOLDER_LIMIT)
                        .map(|content| FolderFile {
                            path: path.clone(),
                            content,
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

fn regular_files(directory: &Path, prefix: &str, found: &mut Vec<String>) -> io::Result<()> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut entries = entries.collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let kind = entry.file_type()?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let path = format!("{prefix}/{name}");
        if kind.is_dir() {
            regular_files(&entry.path(), &path, found)?;
        } else if kind.is_file() {
            found.push(path);
        }
    }
    Ok(())
}

// git's answer to a token the hosting refused, with what the owner does about it
fn login_said(cause: String) -> String {
    match cause.contains("Authentication failed") {
        true => format!("{cause}; log in to `gh` on this machine and answer `retry`"),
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

// The refusal for an error of an isolated Git. An end that could not be confirmed is told by its
// type alone and names the work.
fn failed(work: &str, context: String, error: &io::Error) -> (&'static str, String) {
    match sandbox::unresolved(error) {
        Some(_) => (
            session::UNRESOLVED,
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

pub fn branch(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with(['/', '-', '.'])
        && !text.ends_with(['/', '.'])
        && !text.contains("..")
        && !text.contains("//")
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_./".contains(&byte))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;

    #[test]
    fn only_plain_addresses_and_branch_names_reach_git() {
        assert!(slug("owner/repo.name"));
        assert!(!slug("owner/repo/extra"));
        assert!(!slug("../repo"));
        assert!(branch("factory/main/w1"));
        assert!(!branch("factory/../main"));
        assert!(!branch("-f"));
        assert!(!branch("a b"));
    }

    #[test]
    fn an_end_of_git_that_cannot_be_confirmed_is_unresolved_by_its_type_and_names_the_work() {
        let typed = io::Error::other(sandbox::Unresolved { namespace: 7 });
        assert_eq!(
            failed("w1", "cannot read the base of api".into(), &typed),
            (
                session::UNRESOLVED,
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
    fn a_push_takes_a_repository_named_by_one_plain_path_component() {
        let options = Options {
            channel: PathBuf::new(),
            control: PathBuf::new(),
            // nothing was handed over here, so a push ends before it asks the hosting anything
            state: std::env::temp_dir().join(format!("push-names-{}", std::process::id())),
            harness: None,
            scenes: None,
            stand_in_silence: Duration::ZERO,
            owner_home: None,
            roles: PathBuf::new(),
        };
        let pushed = |repository: &str| {
            push(
                &options,
                &PushOrder {
                    work: "w1".into(),
                    repository: repository.into(),
                    commit: "0".repeat(40),
                    slug: "owner/api".into(),
                    branch: "factory/main/w1".into(),
                },
            )
        };
        assert_eq!(
            pushed("c++"),
            PushReport::Rejected {
                reason: "no commit of c++ was handed over on this machine".into()
            }
        );
        for name in ["", "..", "web/api", "api\n"] {
            assert!(
                matches!(pushed(name), PushReport::Refused { .. }),
                "{name:?}"
            );
        }
    }
}
