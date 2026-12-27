// The restore of a backup, which the program of the engine carries out: it alone opens a store.

use std::process::{Command, Stdio};

use contracts::{Failure, Instance, escaped};

use crate::client::local;
use crate::install::{failed, not_installed, take_turn};

// Gives where the data is that the backup replaced.
pub fn restore(instance: &Instance, file: &str) -> Result<Vec<String>, Failure> {
    let own = std::env::current_exe().map_err(|error| local(error.to_string()))?;
    let engine = own.with_file_name("factory-engine");
    if !engine.is_file() {
        return Err(not_installed("engine"));
    }
    // an installation would take the locks that the restore holds for programs that run
    let _turn = take_turn(&instance.components().map_err(local)?)?;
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
