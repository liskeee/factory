// The readiness check of this machine, `factory check`. It only reports: a fault it finds stops a work by a rule of its
// own. For its first three subjects that rule is the gate below, which every order of an isolated execution must pass.

use std::fs;
use std::io;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use contracts::{ReadinessCheck, Reply};
use sandbox::{BUBBLEWRAP, Execution, Exit, Ran, run_unisolated_within};

use crate::operation::{HOST, gh_auth_token};
use crate::{Options, programs, session};

// the kernel and the bubblewrap of Ubuntu 24.04, the oldest system on which the isolation was tried, and the oldest Git
// that reads GIT_CONFIG_GLOBAL
const MINIMUM_KERNEL: &str = "6.8";
const MINIMUM_BUBBLEWRAP: &str = "0.9.0";
const MINIMUM_GIT: &str = "2.32.0";

// the time that a program of the machine has for its answer to the check or to an order
pub const ANSWER: Duration = Duration::from_secs(60);

// the words before the error of the gate in the refusal of an order
pub const NO_EXECUTION: &str = "this machine runs no isolated execution";

// a subject of the check, with what it told or its fault
type Subject = (&'static str, Result<String, String>);

// `limit` is the time that each program of the machine has for its answer.
pub fn check(options: &Options, limit: Duration) -> Reply {
    let identity = session::identity(limit).and_then(|identity| match identity {
        Some((name, email)) => Ok(format!("{name} <{email}>")),
        None => Err(
            "none on this machine: set user.name and user.email in the global Git configuration"
                .into(),
        ),
    });
    // outside CI mise looks on the network for a newer version of itself and writes down what it found
    let mut mise = Command::new("mise");
    let mise = run_unisolated_within(mise.arg("--version").env("CI", "1"), limit);
    let gh = login(gh_auth_token(limit), || {
        // a request that costs nothing of the budget, and to which `gh` itself sets no time limit
        let arguments = ["api", "--hostname", HOST, "--silent", "rate_limit"];
        run_unisolated_within(Command::new("gh").args(arguments), limit)
    });
    let isolation = isolation(|| empty_execution(limit), limit);
    let subjects = isolation.into_iter().chain([
        // any version of mise will do
        ("mise", installed(mise, "0")),
        ("gh", gh),
        ("commit identity", identity),
    ]);
    let checks: Vec<ReadinessCheck> = subjects
        .map(|(subject, found)| {
            let told = match found {
                Ok(description) => ("ok", description),
                Err(fault) => ("failed", fault),
            };
            (subject.to_string(), told)
        })
        .chain(programs::checked(options))
        .map(|(subject, (outcome, description))| ReadinessCheck {
            subject,
            outcome: outcome.into(),
            description: contracts::escaped(&description),
        })
        .collect();
    Reply::Readiness {
        ready: checks.iter().all(|check| check.outcome != "failed"),
        checks,
    }
}

// Asked at every order of an isolated execution, with nothing kept from the one before, so that a work walks on once
// the owner mended the machine. The error names the first subject that fails. An end of the empty execution that could
// not be confirmed keeps its type instead, by which the order is refused and the executor ends.
pub fn gate() -> io::Result<()> {
    let mut unresolved = None;
    let probe =
        || empty_execution(ANSWER).inspect_err(|error| unresolved = sandbox::unresolved(error));
    for (subject, found) in isolation(probe, ANSWER) {
        if let Err(fault) = found {
            return Err(match unresolved {
                Some(unresolved) => io::Error::other(unresolved),
                None => io::Error::other(format!("{subject}: {fault}; see factory check")),
            });
        }
    }
    Ok(())
}

// What every isolated execution needs of this machine. `limit` is the time that each program has for its answer.
fn isolation(probe: impl FnOnce() -> io::Result<Ran>, limit: Duration) -> [Subject; 3] {
    let release = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    [
        ("user namespaces", user_namespaces(&release, probe)),
        (
            "bubblewrap",
            present("bubblewrap", BUBBLEWRAP)
                .and_then(|()| installed(answer(BUBBLEWRAP, limit), MINIMUM_BUBBLEWRAP)),
        ),
        (
            "git",
            // the one that every operation on a repository runs
            present("git", repositories::GIT)
                .and_then(|()| installed(answer(repositories::GIT, limit), MINIMUM_GIT)),
        ),
    ]
}

fn empty_execution(limit: Duration) -> io::Result<Ran> {
    let empty = Execution {
        program: "/usr/bin/true".into(),
        ..Execution::default()
    };
    sandbox::run(&empty, limit)
}

fn answer(program: &str, limit: Duration) -> io::Result<Output> {
    // with a fault in the owner's configuration Git tells no version, and no operation on a repository reads that file
    let environment = repositories::GIT_ENVIRONMENT;
    run_unisolated_within(
        Command::new(program).arg("--version").envs(environment),
        limit,
    )
}

// `probe` runs an empty isolated execution, which bubblewrap starts in a user namespace of its own.
fn user_namespaces(
    release: &str,
    probe: impl FnOnce() -> io::Result<Ran>,
) -> Result<String, String> {
    let kernel = version(release).ok_or("the release of the kernel cannot be read")?;
    if numbers(kernel) < numbers(MINIMUM_KERNEL) {
        let [first, second, _] = numbers(kernel);
        return Err(format!(
            "kernel {first}.{second} is older than the minimum {MINIMUM_KERNEL}"
        ));
    }
    match probe() {
        Ok(ran) if ran.ended.exit == Exit::Code(0) => Ok("the kernel allows them".into()),
        Ok(ran) => {
            let told = String::from_utf8_lossy(&ran.stderr);
            let exit = ran.ended.exit;
            let end = format!("an empty isolated execution ended with {exit}: {told}");
            Err(end.trim_end_matches([':', ' ', '\n']).into())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Err("cannot be verified without bubblewrap".into())
        }
        // an end that cannot be confirmed is only told too: the check has no order to refuse and stops nothing, and the
        // gate looks at the error itself
        Err(error) => Err(format!("an empty isolated execution failed: {error}")),
    }
}

fn present(program: &str, path: &str) -> Result<(), String> {
    match Path::new(path).is_file() {
        true => Ok(()),
        false => Err(format!("no {program} at {path}")),
    }
}

// The version a program answers to `--version`, which is not below the minimum.
fn installed(answer: io::Result<Output>, minimum: &str) -> Result<String, String> {
    let output = answer.map_err(untold)?;
    let text = String::from_utf8_lossy(&output.stdout);
    let version = version(&text)
        .filter(|_| output.status.success())
        .ok_or("`--version` gave no version")?;
    match numbers(version) < numbers(minimum) {
        true => Err(format!("{version} is older than the minimum {minimum}")),
        false => Ok(version.into()),
    }
}

// Judged as at every use of the hosting: by the token that `gh` gives, then by the answer of the hosting to it, which
// `ask` fetches. A 401 alone is a login that does not work; a hosting that fails for a while stops no work.
fn login(
    token: io::Result<Output>,
    ask: impl FnOnce() -> io::Result<Output>,
) -> Result<String, String> {
    let token = token.map_err(untold)?;
    contracts::login_token(Ok(token)).map_err(|_| "not logged in on this machine")?;
    let said = match ask() {
        Ok(answer) if answer.status.success() => return Ok("logged in on this machine".into()),
        Ok(answer) => String::from_utf8_lossy(&answer.stderr).into_owned(),
        Err(error) => error.to_string(),
    };
    if said.contains("HTTP 401") {
        return Err("the hosting refuses the login on this machine".into());
    }
    let cause = said.trim().lines().next().unwrap_or("`gh` told no cause");
    Ok(format!(
        "logged in on this machine, but the hosting did not confirm it: {cause}"
    ))
}

// Why a program of the machine told nothing.
fn untold(error: io::Error) -> String {
    match error.kind() {
        io::ErrorKind::TimedOut => format!("gave {error}"),
        _ => format!("cannot be started: {error}"),
    }
}

// The first word that begins with a digit, a version with whatever follows its numbers. OpenCode writes a `v` before it.
pub fn version_word(text: &str) -> Option<&str> {
    text.split_whitespace()
        .map(|word| word.strip_prefix('v').unwrap_or(word))
        .find(|word| word.starts_with(|c: char| c.is_ascii_digit()))
}

fn version(text: &str) -> Option<&str> {
    let word = version_word(text)?;
    let end = word.find(|c: char| !c.is_ascii_digit() && c != '.');
    Some(word[..end.unwrap_or(word.len())].trim_end_matches('.'))
}

// The first three numbers of a version, 0 for one it does not have.
fn numbers(version: &str) -> [u64; 3] {
    let mut numbers = version.split('.').map(|number| number.parse().unwrap_or(0));
    std::array::from_fn(|_| numbers.next().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    use sandbox::Ended;

    use super::*;
    use crate::tests::on_a_machine;

    fn answered(status: i32, stdout: &str) -> io::Result<Output> {
        Ok(Output {
            status: ExitStatus::from_raw(status << 8),
            stdout: stdout.into(),
            stderr: Vec::new(),
        })
    }

    fn missing<T>() -> io::Result<T> {
        Err(io::Error::from_raw_os_error(2))
    }

    #[test]
    fn a_version_is_the_leading_numbers_of_the_first_word_that_begins_with_one() {
        for (said, read) in [
            ("6.12.121+deb13-cloud-amd64\n", Some("6.12.121")),
            ("bubblewrap 0.12.0\n", Some("0.12.0")),
            ("git version 2.47.3\n", Some("2.47.3")),
            ("git version 2.53.0.rc1\n", Some("2.53.0")),
            ("2026.11.12 linux-x64 (2026-11-21)\n", Some("2026.11.12")),
            ("no version", None),
        ] {
            assert_eq!(version(said), read, "{said}");
        }
    }

    #[test]
    fn the_version_of_a_harness_is_that_whole_word() {
        for (said, read) in [
            // what the four real programs answer
            ("2.1.357 (Claude Code)\n", Some("2.1.357")),
            ("codex-cli 0.170.0\n", Some("0.170.0")),
            ("opencode v2.4.1\n", Some("2.4.1")),
            ("1.6.2\n", Some("1.6.2")),
            // no 0.170.0
            ("codex-cli 0.170.0-alpha.1\n", Some("0.170.0-alpha.1")),
            ("no version", None),
        ] {
            assert_eq!(version_word(said), read, "{said}");
        }
    }

    #[test]
    fn a_program_is_there_from_its_minimum_on() {
        let older = |version: &str, minimum: &str| {
            Err(format!("{version} is older than the minimum {minimum}"))
        };
        for (said, minimum, found) in [
            ("bubblewrap 0.9.0", MINIMUM_BUBBLEWRAP, Ok("0.9.0".into())),
            ("bubblewrap 0.12.0", MINIMUM_BUBBLEWRAP, Ok("0.12.0".into())),
            (
                "bubblewrap 0.8.11",
                MINIMUM_BUBBLEWRAP,
                older("0.8.11", "0.9.0"),
            ),
            ("git version 2.32.0", MINIMUM_GIT, Ok("2.32.0".into())),
            ("git version 3.0", MINIMUM_GIT, Ok("3.0".into())),
            ("git version 2.31.8", MINIMUM_GIT, older("2.31.8", "2.32.0")),
            ("git version 2.9.5", MINIMUM_GIT, older("2.9.5", "2.32.0")),
        ] {
            assert_eq!(installed(answered(0, said), minimum), found, "{said}");
        }
        assert_eq!(present("git", "/usr/bin/true"), Ok(()));
        assert_eq!(
            present("git", "/nowhere/git"),
            Err("no git at /nowhere/git".into())
        );
        let nothing = Err("`--version` gave no version".to_string());
        assert_eq!(installed(answered(0, "usage"), MINIMUM_GIT), nothing);
        assert_eq!(installed(answered(1, "2.47.3"), MINIMUM_GIT), nothing);
        assert_eq!(
            installed(missing(), MINIMUM_GIT),
            Err("cannot be started: No such file or directory (os error 2)".into())
        );
    }

    #[test]
    fn a_kernel_below_the_minimum_fails_the_user_namespaces_with_no_probe() {
        let probed = || panic!("the check started an execution");
        assert_eq!(
            user_namespaces("6.7.12-generic\n", probed),
            Err("kernel 6.7 is older than the minimum 6.8".into())
        );
        assert_eq!(
            user_namespaces("", probed),
            Err("the release of the kernel cannot be read".into())
        );
    }

    #[test]
    fn an_empty_execution_that_fails_fails_the_user_namespaces_with_its_cause() {
        let ended = |exit, stderr: &str| {
            Ok(Ran {
                ended: Ended { exit, lost: None },
                stdout: Vec::new(),
                stderr: stderr.into(),
            })
        };
        let not_started = "bubblewrap did not start the execution (exit status: 1): bwrap: No permissions to create new namespace";
        for (probe, found) in [
            (
                ended(Exit::Code(0), ""),
                Ok("the kernel allows them".to_string()),
            ),
            (missing(), Err("cannot be verified without bubblewrap".into())),
            (
                Err(io::Error::other(not_started)),
                Err(format!("an empty isolated execution failed: {not_started}")),
            ),
            (
                ended(
                    Exit::Code(1),
                    "bwrap: setting up uid map: Permission denied\n",
                ),
                Err("an empty isolated execution ended with exit status 1: bwrap: setting up uid map: Permission denied".into()),
            ),
            (
                ended(Exit::Signal(9), ""),
                Err("an empty isolated execution ended with signal 9".into()),
            ),
            (
                Err(io::Error::other(sandbox::Unresolved { namespace: 1 })),
                Err("an empty isolated execution failed: unresolved execution: processes of pid namespace 1 are still alive".into()),
            ),
        ] {
            assert_eq!(user_namespaces("6.8.0-45-generic\n", || probe), found);
        }
    }

    // arguments of bubblewrap that put a file in the place of one of this machine
    const KERNEL: [&str; 3] = ["--ro-bind", "osrelease", "/proc/sys/kernel/osrelease"];
    const BWRAP: [&str; 3] = ["--ro-bind", "bwrap", BUBBLEWRAP];
    const NO_GIT: [&str; 3] = ["--ro-bind", "/dev/null", repositories::GIT];

    #[test]
    fn the_check_judges_the_machine_it_runs_on() {
        let options = crate::tests::options("machine");
        if std::env::var_os("FACTORY_TEST_MACHINE").is_some() {
            let told = check(&options, ANSWER);
            return println!("{}", serde_json::to_string(&told).unwrap());
        }
        if !sandbox::available() {
            eprintln!("skipped: {BUBBLEWRAP} is missing");
            return;
        }
        let state = options.state;
        fs::create_dir_all(&state).unwrap();
        // only a start under the launch guard takes GIT_DIR away
        let bwrap = "#!/bin/sh\necho bubblewrap ${GIT_DIR-0.8.0}\n";
        crate::tests::program(&state, "bwrap", bwrap);
        for (release, fault) in [
            ("6.7.0", "kernel 6.7 is older than the minimum 6.8"),
            (
                "6.8.0",
                "an empty isolated execution failed: bubblewrap did not start the execution (exit status: 0)",
            ),
        ] {
            fs::write(state.join("osrelease"), release).unwrap();
            let machine = [KERNEL, BWRAP, NO_GIT].concat();
            let test = "readiness::tests::the_check_judges_the_machine_it_runs_on";
            let told = on_a_machine(&state, &machine, test);
            for (subject, description) in [
                ("user namespaces", fault),
                ("bubblewrap", "0.8.0 is older than the minimum 0.9.0"),
                ("git", "no git at /usr/bin/git"),
                (
                    "mise",
                    "cannot be started: No such file or directory (os error 2)",
                ),
            ] {
                let failed = format!(
                    r#"{{"description":"{description}","outcome":"failed","subject":"{subject}"}}"#
                );
                assert!(told.contains(&failed), "{failed} is missing in {told}");
            }
        }
        fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn the_gate_names_the_first_subject_that_fails_and_passes_where_all_three_hold() {
        if std::env::var_os("FACTORY_TEST_MACHINE").is_some() {
            // nothing that this process found may count at its next question: it asks with the old bubblewrap, a newer
            // one, one that starts nothing and the old one again
            let old = fs::read_to_string("bwrap").unwrap();
            let newer = old.replace("0.8.0", "0.9.0");
            for bwrap in [old.as_str(), &newer, "#!/bin/sh\n", &old] {
                fs::write("bwrap", bwrap).unwrap();
                println!("{:?}", gate().map_err(|error| error.to_string()));
            }
            return;
        }
        if !sandbox::available() {
            eprintln!("skipped: {BUBBLEWRAP} is missing");
            return;
        }
        let state = crate::tests::options("gate").state;
        fs::create_dir_all(&state).unwrap();
        fs::write(state.join("osrelease"), "6.7.0").unwrap();
        // an old bubblewrap that runs executions all the same, with the one of this machine
        let own = state.join("own-bwrap");
        let own = own.to_str().unwrap();
        let bwrap = format!(
            "#!/bin/sh\n[ \"$1\" = --version ] && echo bubblewrap 0.8.0 && exit\nexec {own} \"$@\"\n"
        );
        crate::tests::program(&state, "bwrap", &bwrap);
        let old = [["--ro-bind", BUBBLEWRAP, own], BWRAP, NO_GIT].concat();
        let test = "readiness::tests::the_gate_names_the_first_subject_that_fails_and_passes_where_all_three_hold";
        let no_user_namespaces = ["--unshare-user", "--disable-userns"];
        let kernel = "user namespaces: kernel 6.7 is older than the minimum 6.8";
        // the rest is told by bubblewrap, and each version has its own words
        let execution = "user namespaces: an empty isolated execution failed: bubblewrap did not start the execution ";
        let bubblewrap = "bubblewrap: 0.8.0 is older than the minimum 0.9.0";
        let git = "git: no git at /usr/bin/git";
        for (machine, faults) in [
            ([&KERNEL[..], &old].concat(), [kernel; 4]),
            ([&no_user_namespaces[..], &old].concat(), [execution; 4]),
            (old, [bubblewrap, git, execution, bubblewrap]),
        ] {
            let told = on_a_machine(&state, &machine, test);
            let mut answers = told.split("Err(\"").skip(1);
            for fault in faults {
                let answer = answers.next().unwrap_or_default();
                assert!(
                    answer.starts_with(fault) && answer.contains("; see factory check\")"),
                    "{fault} is missing in {told}"
                );
            }
        }
        // the Git of the operations alone is asked, also where the owner left a fault in the global configuration
        fs::write(state.join("gitconfig"), "[alias\n").unwrap();
        let owner = ["--setenv", "GIT_CONFIG_GLOBAL", "gitconfig"];
        let told = on_a_machine(&state, &owner, test);
        assert_eq!(told.matches("Ok(())").count(), 4, "{told}");
        fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn a_program_that_gives_no_answer_within_its_limit_fails_its_subject() {
        let options = crate::tests::options("no-answer");
        if std::env::var_os("FACTORY_TEST_MACHINE").is_some() {
            let told = check(&options, Duration::from_secs(1));
            return println!("{}", serde_json::to_string(&told).unwrap());
        }
        if !sandbox::available() {
            eprintln!("skipped: {BUBBLEWRAP} is missing");
            return;
        }
        let state = options.state;
        fs::create_dir_all(&state).unwrap();
        for program in ["hangs", "mise", "gh", "git"] {
            crate::tests::program(&state, program, "#!/bin/sh\nexec /usr/bin/sleep 600\n");
        }
        let [bubblewrap, git] =
            [BUBBLEWRAP, repositories::GIT].map(|at| ["--ro-bind", "hangs", at]);
        let test =
            "readiness::tests::a_program_that_gives_no_answer_within_its_limit_fails_its_subject";
        let told = on_a_machine(&state, &[bubblewrap, git].concat(), test);
        for (subject, fault) in [
            (
                "user namespaces",
                "an empty isolated execution failed: bubblewrap started nothing within 1 s",
            ),
            ("bubblewrap", "gave no answer within 1 s"),
            ("git", "gave no answer within 1 s"),
            ("mise", "gave no answer within 1 s"),
            ("gh", "gave no answer within 1 s"),
            // read with the `git` of the PATH
            (
                "commit identity",
                "cannot be read: `git` gave no answer within 1 s",
            ),
        ] {
            let failed = format!(r#"","outcome":"failed","subject":"{subject}"}}"#);
            let mut checks = told.split(r#"{"description":""#);
            assert!(
                checks.any(|check| check.starts_with(fault) && check.contains(&failed)),
                "{subject}: {fault} is missing in {told}"
            );
        }
        fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn a_gh_that_cannot_be_started_is_told_from_one_that_gives_no_token() {
        let asked = || panic!("the check asked the hosting with no token");
        for no_token in [answered(1, ""), answered(0, "")] {
            let found = login(no_token, asked);
            assert_eq!(found, Err("not logged in on this machine".into()));
        }
        assert_eq!(
            login(missing(), asked),
            Err("cannot be started: No such file or directory (os error 2)".into())
        );
    }

    #[test]
    fn a_login_works_where_gh_has_a_token_that_the_hosting_does_not_answer_with_401() {
        let failed = |stderr: &str| {
            answered(1, "").map(|output| Output {
                stderr: stderr.into(),
                ..output
            })
        };
        let refused = || Err("the hosting refuses the login on this machine".to_string());
        let unconfirmed = |said: &str| {
            Ok(format!(
                "logged in on this machine, but the hosting did not confirm it: {said}"
            ))
        };
        for (answer, found) in [
            (answered(0, ""), Ok("logged in on this machine".into())),
            (failed("gh: Bad credentials (HTTP 401)\n"), refused()),
            // an answer with no JSON
            (failed("gh: HTTP 401\n"), refused()),
            (failed("gh: HTTP 503\n"), unconfirmed("gh: HTTP 503")),
            (failed(""), unconfirmed("`gh` told no cause")),
            (
                failed(
                    "error connecting to api.github.com\ncheck your internet connection or https://githubstatus.com\n",
                ),
                unconfirmed("error connecting to api.github.com"),
            ),
            (
                Err(io::ErrorKind::TimedOut.into()),
                unconfirmed("timed out"),
            ),
        ] {
            assert_eq!(login(answered(0, "gho_abc123\n"), || answer), found);
        }
    }
}
