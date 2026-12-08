use std::fs;
use std::io;
use std::path::Path;

use contracts::{EndOrder, EndReport, Failure, PushOrder, PushReport};
use repositories::{Push, Pushed};
use sandbox::Mediation;

use crate::Options;

pub const HOST: &str = "github.com";

pub fn push(options: &Options, order: &PushOrder) -> PushReport {
    match pushed(options, order) {
        Ok(Pushed::Done) => PushReport::Pushed,
        Ok(Pushed::Rejected(reason)) => PushReport::Rejected {
            reason: contracts::escaped(&reason),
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
    let verification = repositories::verification(&work, single(&order.repository).map_err(other)?);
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
    let credential = &options.hosting_credential;
    contracts::read_hosting_credential(credential).map_err(other)?;
    let remote = format!("https://{HOST}/{}.git", order.slug);
    let outcome = Push {
        verification: &verification,
        commit: &order.commit,
        remote: &remote,
        branch: &order.branch,
        credential,
        mediation: Mediation {
            roles: options.roles.clone(),
            runtime: work.join("operation").join("run"),
            refused: Vec::new(),
        },
    }
    .run()
    .map_err(|error| {
        let code = match sandbox::unresolved(&error) {
            Some(_) => crate::session::UNRESOLVED,
            None => "executor-failed",
        };
        (code, format!("cannot push {}: {error}", order.repository))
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
        match fs::remove_dir_all(&directory) {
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

fn refusal(description: String) -> Failure {
    Failure {
        code: "executor-failed".into(),
        description: contracts::escaped(&description),
        retry_safe: false,
        problems: Vec::new(),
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
}
