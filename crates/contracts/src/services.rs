// The user services of this machine, which `systemctl` alone reaches.

use std::io;
use std::process::Command;
use std::time::Duration;

use crate::channel::output_within;
use crate::escaped;

// how long `systemctl` has for its answer, longer than a service manager needs that has much to do
const LIMIT: Duration = Duration::from_secs(30);

// Calls the `systemctl` of the `PATH` for the services of the user, and gives its own words where it fails.
pub fn systemctl(arguments: &[&str]) -> Result<(), String> {
    let call = format!("`systemctl --user {}`", arguments.join(" "));
    let mut systemctl = Command::new("systemctl");
    match output_within(LIMIT, systemctl.arg("--user").args(arguments)) {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => Err(format!(
            "{call} ended with {} and said: {}",
            output.status,
            escaped(String::from_utf8_lossy(&output.stderr).trim())
        )),
        Err(error) if error.kind() == io::ErrorKind::TimedOut => {
            Err(format!("{call} gave {error}"))
        }
        Err(error) => Err(format!("`systemctl` cannot be started: {error}")),
    }
}
