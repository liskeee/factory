use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use domain::work_number;
use serde::Deserialize;
use workflow::Factory;

use crate::core::failure;
use crate::server::Options;
use crate::store::GitStore;

// What a restore leaves beside the store for the first start of the engine on it.
#[derive(Deserialize)]
pub struct Marker {
    // when the backup was restored, in seconds since the Unix epoch
    at: u64,
    // the path of the backup
    file: String,
    // the commit of the last record in the restored store, which tells that store from every other one
    commit: String,
    // The highest number of a work that the store which the restore replaced knew, where it told one: that of the last
    // restore of that store counts, and that of a marker which this one takes the place of.
    last_work: Option<u64>,
}

fn place(workspace: &Path) -> PathBuf {
    workspace.with_file_name("restored")
}

fn refused(workspace: &Path, what: &str, file: &str) -> io::Error {
    let place = place(workspace);
    let place = place.display();
    io::Error::other(format!(
        "the marker of a restore at {place} {what}; restore the backup again with `factory restore {file}`"
    ))
}

// The marker of a restore that no engine has taken over. An engine that passed over one it cannot read would start the
// steps of the backup by itself, and beside one with no store it would begin with an empty one.
pub fn marker(workspace: &Path) -> io::Result<Option<Marker>> {
    let marker: Marker = match fs::read(place(workspace)) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        read => read
            .and_then(|marker| Ok(serde_json::from_slice(&marker)?))
            .map_err(|error| refused(workspace, &format!("cannot be read: {error}"), "<file>"))?,
    };
    match workspace::Store::stands(workspace) {
        true => Ok(Some(marker)),
        false => Err(refused(workspace, "has no store beside it", &marker.file)),
    }
}

// Takes the restored store, whose last commit is `head`, as the truth: records the restore with the stops of the steps
// that were in progress, and only then removes the marker, which an engine that ends in between finds again. A restore
// that was cut short may have left the store it replaces, or none, where an engine that started meanwhile began one.
pub fn take_over(
    marker: Marker,
    head: &str,
    options: &Options,
    factory: &Factory<GitStore>,
) -> io::Result<()> {
    let unrecorded = |refusal| {
        let reason = failure(refusal).description;
        io::Error::other(format!("cannot record the restore of the store: {reason}"))
    };
    let Marker {
        at,
        file,
        commit,
        last_work,
    } = marker;
    if factory.state().map_err(unrecorded)?.restored != Some((at, file.clone())) {
        if commit != head {
            let other = "has another store beside it";
            return Err(refused(&options.workspace, other, &file));
        }
        let last_work = last_work.max(highest_work(&options.works)?).unwrap_or(0);
        let recorded = factory.record_restore(at, &file, last_work);
        recorded.map_err(unrecorded)?;
    }
    let place = place(&options.workspace);
    fs::remove_file(&place).map_err(|error| {
        let place = place.display();
        io::Error::other(format!(
            "cannot remove the marker of the restore at {place}: {error}"
        ))
    })
}

// The highest number of a work whose files the executor of this machine holds, also of one it set aside as
// `w5.replaced-<time>`.
// shortcut: a work that was filed after the backup, and of which neither these files nor the marker tell, is not known:
// on a new machine none is, and the files of an ended one are gone. A new work gets its number and may take over its
// branch and its pull request; skip a thousand numbers after a restore once the owner lets the count leave some out
fn highest_work(works: &Path) -> io::Result<Option<u64>> {
    let told = |error: io::Error| {
        let place = works.display();
        io::Error::other(format!(
            "cannot read the works of the executor at {place}: {error}"
        ))
    };
    let entries = match fs::read_dir(works) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        entries => entries.map_err(told)?,
    };
    let mut highest = None;
    for entry in entries {
        let name = entry.map_err(told)?.file_name();
        let work = name.to_str().and_then(|name| name.split('.').next());
        highest = highest.max(work.and_then(work_number));
    }
    Ok(highest)
}
