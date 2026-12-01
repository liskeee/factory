use std::path::PathBuf;

pub const SESSION_HOME: &str = "/home/session";
pub const PROXY: &str = "http://127.0.0.1:8124";
pub const RELAY_ADDRESS: &str = "127.0.0.1:8124";
const NO_PROXY: &str = "localhost,127.0.0.1,::1";

pub const IDENTITY_KEYS: [&str; 4] = [
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
];

// The fixed session set. `path` holds the directories ahead of the system ones in PATH, and
// `identity` the Git name and address the commits of the execution carry.
pub fn session_environment(
    path: &[PathBuf],
    identity: Option<&(String, String)>,
) -> Vec<(&'static str, String)> {
    let mut search: Vec<String> = path
        .iter()
        .map(|directory| directory.to_string_lossy().into_owned())
        .collect();
    search.push("/usr/local/bin:/usr/bin:/bin".into());
    let mut set: Vec<(&'static str, String)> = [
        ("HOME", SESSION_HOME),
        ("TMPDIR", "/tmp"),
        ("LANG", "C.UTF-8"),
        ("HTTP_PROXY", PROXY),
        ("HTTPS_PROXY", PROXY),
        ("http_proxy", PROXY),
        ("https_proxy", PROXY),
        ("NO_PROXY", NO_PROXY),
        ("no_proxy", NO_PROXY),
        ("NODE_USE_ENV_PROXY", "1"),
        ("YARN_HTTP_PROXY", PROXY),
        ("YARN_HTTPS_PROXY", PROXY),
        ("CARGO_NET_GIT_FETCH_WITH_CLI", "true"),
        ("NEXT_TELEMETRY_DISABLED", "1"),
    ]
    .map(|(key, value)| (key, value.to_string()))
    .into();
    set.push(("PATH", search.join(":")));
    if let Some((name, email)) = identity {
        let [author, author_email, committer, committer_email] = IDENTITY_KEYS;
        set.extend([
            (author, name.clone()),
            (author_email, email.clone()),
            (committer, name.clone()),
            (committer_email, email.clone()),
        ]);
    }
    set
}

// Only the name and the address pass from the machine: no signing key and no other setting.
pub fn gitconfig((name, email): &(String, String)) -> String {
    let quoted = |value: &str| value.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "[user]\n\tname = \"{}\"\n\temail = \"{}\"\n",
        quoted(name),
        quoted(email)
    )
}

pub fn ssh_configuration(roles_program: &str) -> String {
    format!("Host *\n    ProxyCommand {roles_program} --role ssh-proxy %h %p\n")
}

pub fn passwd() -> String {
    let (user, group) = ids();
    format!("session:x:{user}:{group}:Session:{SESSION_HOME}:/bin/bash\n")
}

pub fn group() -> String {
    let (_, group) = ids();
    format!("session:x:{group}:\n")
}

pub fn hosts() -> &'static str {
    "127.0.0.1 localhost\n::1 localhost\n"
}

fn ids() -> (u32, u32) {
    (
        rustix::process::getuid().as_raw(),
        rustix::process::getgid().as_raw(),
    )
}
