// What the state directory of the executor says to the other programs too, also while no executor runs: the stop intent of
// the owner and the location of each harness program.

use std::fs::{self, DirBuilder, File};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use crate::Failure;

// The code with which an executor takes no new work: it ends once its work has ended, or the owner stopped it, and then
// it may run or not.
pub const EXECUTOR_DRAINING: &str = "executor-draining";
pub const EXECUTOR_STOPPED: &str = "executor-stopped";

// Why no new work is taken, by the code.
pub fn no_new_work(code: &str) -> Failure {
    let description = match code {
        EXECUTOR_STOPPED => {
            "the owner stopped the executor of this machine: let it take work again with `factory executor resume`"
        }
        _ => {
            "the executor of this machine drains: it ends once the work it took has ended, and takes no new work"
        }
    };
    Failure {
        code: code.into(),
        description: description.into(),
        retry_safe: true,
        problems: Vec::new(),
    }
}

// The stop intent holds while this file is there. Its presence is all that it says, so nobody finds it half written.
fn intent(state: &Path) -> PathBuf {
    state.join("stopped")
}

pub fn stopped_by_owner(state: &Path) -> bool {
    // where the system does not tell, nothing goes against the word of the owner
    intent(state).try_exists().unwrap_or(true)
}

// Keeps the stop intent, on the disk too before it returns.
pub fn keep_stop_intent(state: &Path) -> Result<(), Failure> {
    let intent = intent(state);
    let mut directory = DirBuilder::new();
    let kept = directory
        .recursive(true)
        .mode(0o700)
        .create(state)
        .and_then(|()| File::create(&intent))
        .and_then(|_| File::open(state)?.sync_all());
    kept.map_err(|error| state_unwritable(&intent, &error))
}

pub fn end_stop_intent(state: &Path) -> Result<(), Failure> {
    let intent = intent(state);
    match fs::remove_file(&intent).and_then(|()| File::open(state)?.sync_all()) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(state_unwritable(&intent, &error))
        }
        _ => Ok(()),
    }
}

pub fn state_unwritable(path: &Path, error: &io::Error) -> Failure {
    Failure {
        code: "state-unwritable".into(),
        description: format!("{}: {error}", path.display()),
        retry_safe: false,
        problems: Vec::new(),
    }
}

// The file with the location of the program of a harness on this machine, one line. The executor alone writes it.
pub fn harness_program_file(state: &Path, harness: &str) -> PathBuf {
    state.join("harness-programs").join(harness)
}

pub fn harness_program(state: &Path, harness: &str) -> Option<String> {
    let text = fs::read_to_string(harness_program_file(state, harness)).ok()?;
    Some(text.strip_suffix('\n').unwrap_or(&text).to_string())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn the_stop_intent_holds_until_it_is_ended_and_one_that_cannot_be_kept_is_told() {
        let root = std::env::temp_dir().join(format!("factory-intent-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let state = root.join("state/factory");
        assert!(!stopped_by_owner(&state));
        end_stop_intent(&state).unwrap();
        for _ in 0..2 {
            keep_stop_intent(&state).unwrap();
            assert!(stopped_by_owner(&state));
        }
        let mode = fs::metadata(&state).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "the state of the executor is private");
        end_stop_intent(&state).unwrap();
        assert!(!stopped_by_owner(&state));

        // a file stands where the state would be
        let state = state.join("file/factory");
        fs::write(state.parent().unwrap(), "").unwrap();
        let refused = keep_stop_intent(&state).unwrap_err();
        assert_eq!(refused.code, "state-unwritable");
        let told = format!("{}/stopped: ", state.display());
        assert!(refused.description.starts_with(&told), "{refused:?}");
        assert!(stopped_by_owner(&state), "an intent nobody can look for");
        assert_eq!(end_stop_intent(&state).unwrap_err().code, refused.code);
        fs::remove_dir_all(root).unwrap();
    }
}
