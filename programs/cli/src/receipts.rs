// The commands of this client that have no reply. Each has a file in the state directory from before it is sent until its
// outcome is known, and the engine tells the outcome from its receipt.

use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use contracts::{
    Failure, Instance, ReceiptView, Reply, Request, RequestRefusal, SentRequest, is_identity,
};
use serde_json::{Value, json};

use crate::client;

fn directory(instance: &Instance) -> Result<PathBuf, Failure> {
    Ok(instance.state().map_err(client::local)?.join("client"))
}

fn file(instance: &Instance, identity: &str) -> Result<PathBuf, Failure> {
    Ok(directory(instance)?.join(format!("{identity}.json")))
}

// Keeps a command that is about to be sent. The file is not synced: it serves a lost reply and no power cut. Whoever
// holds what this returns still waits for the reply, and the list leaves the command out.
pub fn keep(instance: &Instance, identity: &str, sent: &SentRequest) -> Result<File, Failure> {
    let file = file(instance, identity)?;
    // under its own name it is locked from the start
    let draft = file.with_extension("new");
    let command = json!({
        "identity": identity,
        "command": sent.request.text("command"),
        "target": sent.request.target(),
        "sent_at": sent.sent_at,
    });
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory(instance)?)
        .and_then(|()| {
            let mut options = OpenOptions::new();
            options
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&draft)
        })
        .and_then(|mut kept| {
            kept.lock()?;
            writeln!(kept, "{command}")?;
            fs::rename(&draft, &file)?;
            Ok(kept)
        })
        .map_err(|error| {
            let _ = fs::remove_file(&draft);
            client::local(format!(
                "the command was not sent, as it cannot be kept in {}: {error}",
                file.display()
            ))
        })
}

// A file that cannot be removed is no failure of the command: the list tells of it once more.
pub fn forget(instance: &Instance, identity: &str) {
    if let Ok(file) = file(instance, identity) {
        let _ = fs::remove_file(file);
    }
}

// What the file of a command holds, which is nothing where there is none or a power cut left it empty.
fn kept(instance: &Instance, identity: &str) -> Result<ReceiptView, Failure> {
    let kept = fs::read(file(instance, identity)?).unwrap_or_default();
    let kept: Value = serde_json::from_slice(&kept).unwrap_or_default();
    let text = |field: &str| kept[field].as_str().map(str::to_string);
    Ok(ReceiptView {
        identity: identity.into(),
        sent_at: text("sent_at"),
        authority: None,
        command: text("command"),
        target: text("target"),
        precondition: None,
        digest: None,
        state: None,
        retry_safe: true,
        accepted_at: None,
        failure: None,
    })
}

// the reply `receipt` as an entry of the list
pub fn view(receipt: &Reply) -> ReceiptView {
    let fields = serde_json::to_value(receipt).expect("a reply is JSON");
    serde_json::from_value(fields).expect("an entry has each field of a receipt")
}

// The receipt of a command. It is `unknown-command` where the engine never accepted it, nor will, or where a restored
// store does not know it.
fn look_up(instance: &Instance, kept: &ReceiptView) -> Result<Reply, RequestRefusal> {
    let request = Request::ShowReceipt {
        identity: kept.identity.clone(),
        sent_at: kept.sent_at.clone(),
    };
    match client::send(instance, request)? {
        receipt @ Reply::Receipt { .. } => Ok(receipt),
        reply => Err(client::unexpected(&reply).into()),
    }
}

fn is_unknown(refusal: &RequestRefusal) -> bool {
    refusal.code == "unknown-command"
}

// Whether nothing is left to learn of a command. The engine does not know one with no state.
fn is_over(state: Option<&str>) -> bool {
    matches!(state, None | Some("completed" | "failed"))
}

pub fn show(instance: &Instance, identity: &str) -> Result<Reply, RequestRefusal> {
    let answer = look_up(instance, &kept(instance, identity)?);
    let over = match &answer {
        Ok(receipt) => is_over(view(receipt).state.as_deref()),
        Err(refusal) => is_unknown(refusal),
    };
    if over {
        forget(instance, identity);
    }
    answer
}

// Whether a process still waits for the reply to the command of this file, or has just got it and removed the file.
fn is_awaited(file: &Path) -> bool {
    match File::open(file) {
        Ok(file) => matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock)),
        Err(error) => error.kind() == ErrorKind::NotFound,
    }
}

// Every command of this client that lost its reply, the oldest first, with what the engine says of it. One whose reply
// is still awaited is left out: the engine may not have it yet, and would refuse it once a lookup called it unknown.
pub fn list(instance: &Instance) -> Result<Vec<ReceiptView>, RequestRefusal> {
    let directory = directory(instance)?;
    let failed = |error| client::local(format!("{}: {error}", directory.display()));
    let files = match fs::read_dir(&directory) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        files => files.map_err(failed)?,
    };
    let mut commands = Vec::new();
    for file in files {
        let file = file.map_err(failed)?;
        let name = file.file_name();
        let identity = name.to_str().and_then(|name| name.strip_suffix(".json"));
        if let Some(identity) = identity.filter(|identity| is_identity(identity))
            && !is_awaited(&file.path())
        {
            commands.push(kept(instance, identity)?);
        }
    }
    commands.sort_by_key(|command| (command.sent_at.clone(), command.identity.clone()));
    for command in &mut commands {
        match look_up(instance, command) {
            Ok(receipt) => {
                *command = ReceiptView {
                    sent_at: command.sent_at.take(),
                    ..view(&receipt)
                };
            }
            Err(refusal) if is_unknown(&refusal) => command.retry_safe = refusal.retry_safe,
            Err(refusal) => return Err(refusal),
        }
    }
    Ok(commands)
}

// the list was shown, so each command whose outcome it told goes from the next one
pub fn forget_told(instance: &Instance, commands: &[ReceiptView]) {
    for command in commands {
        if is_over(command.state.as_deref()) {
            forget(instance, &command.identity);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_over;

    #[test]
    fn a_command_stays_with_its_client_until_its_outcome_is_known() {
        for (state, over) in [
            (Some("pending"), false),
            (Some("executing"), false),
            (Some("completed"), true),
            (Some("failed"), true),
            (Some("uncertain"), false),
            (None, true),
        ] {
            assert_eq!(is_over(state), over, "{state:?}");
        }
    }
}
