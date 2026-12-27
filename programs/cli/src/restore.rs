// The restore of a backup, which the program of the engine carries out: it alone opens a store.

use std::process::{Command, Stdio};

use contracts::{Failure, Instance, escaped, not_installed};

use crate::client::local;
use crate::install::{failed, take_turn};

// Gives where the data is that the backup replaced.
pub fn restore(instance: &Instance, file: &str) -> Result<Vec<String>, Failure> {
    let components = instance.components().map_err(local)?;
    // an installation would take the locks that the restore holds for programs that run
    let _turn = take_turn(&components)?;
    // This command may be that of another instance, since a named one gets no link to its own. So the engine beside it
    // counts only where this instance has none, as with a build that is not installed.
    let mut engine = components.join("factory-engine");
    if !engine.is_file() {
        let own = std::env::current_exe().map_err(|error| local(error.to_string()))?;
        engine = own.with_file_name("factory-engine");
    }
    if !engine.is_file() {
        return Err(not_installed("engine"));
    }
    let mut restores = Command::new(&engine);
    // the file may be what comes in there, as `/dev/stdin`
    restores.arg("restore").arg(file).stdin(Stdio::inherit());
    let ended = restores.output().map_err(|error| failed(&engine, &error))?;
    // an engine that was killed left no answer
    serde_json::from_slice(&ended.stdout).unwrap_or_else(|_| {
        Err(local(format!(
            "the restore of {file} did not come to its end: {} ended with {} and said: {}; give the command again",
            engine.display(),
            ended.status,
            escaped(String::from_utf8_lossy(&ended.stderr).trim())
        )))
    })
}
