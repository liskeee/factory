use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sandbox::{Ended, Execution, Exit, Grant, MEDIATOR_LOG, Mediation};

const ROLES: &str = env!("CARGO_BIN_EXE_factory-executor");
const SWITCH: &str = "FACTORY_TOOL_ROWS";
const PUBLIC_PROBE: &str = "registry.npmjs.org:443";
const WORK: &str = "/factory/work";
const TOOLCHAIN_ON_PATH: &str = "/usr/local";
const NODE_TOOLCHAIN: &str = "/factory/toolchains/node";
const CACHE: &str = "/factory/cache";

struct Root(PathBuf);

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Root {
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn write(&self, name: &str, content: &str) {
        let path = self.path("work").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn session(&self, script: &str, toolchains: Vec<Grant>) -> Execution {
        let mut grants = vec![Grant::writable(self.path("work"), WORK)];
        grants.extend(toolchains);
        Execution {
            program: "/usr/bin/bash".into(),
            arguments: vec!["-c".into(), format!("set -e\n{script}")],
            directory: WORK.into(),
            grants,
            environment: Vec::new(),
            home: Some(self.path("home")),
            mediation: Some(Mediation {
                roles: ROLES.into(),
                runtime: self.path("run"),
                refused: Vec::new(),
            }),
            ..Execution::default()
        }
    }

    fn run(&self, name: &str, execution: &Execution) -> Ended {
        let ran = sandbox::run(execution).unwrap();
        let log = fs::read_to_string(self.path("run").join(MEDIATOR_LOG)).unwrap_or_default();
        record(
            name,
            execution.arguments.last().unwrap(),
            &format!(
                "{}{}[{:?}]\n--- mediator.log\n{log}",
                String::from_utf8_lossy(&ran.stdout),
                String::from_utf8_lossy(&ran.stderr),
                ran.ended
            ),
        );
        ran.ended
    }

    // the work becomes a clone of a checkout of the machine; this Git works in no repository that the environment
    // of the test names
    fn clone_of(&self, checkout: &Path) {
        let work = self.path("work");
        fs::remove_dir(&work).unwrap();
        let (checkout, work) = (checkout.to_str().unwrap(), work.to_str().unwrap());
        let arguments = ["clone", "--quiet", "--no-hardlinks", checkout, work];
        let ran = sandbox::run_unisolated("git", &arguments, Path::new("."), &[]).unwrap();
        let told = String::from_utf8_lossy(&ran.stderr);
        assert!(ran.status.success(), "{told}");
    }
}

fn root(name: &str) -> Option<Root> {
    if std::env::var_os(SWITCH).is_none() {
        eprintln!("skipped: set {SWITCH}=1 to run the tool rows");
        return None;
    }
    if !sandbox::available() {
        eprintln!("skipped: {} is missing", sandbox::BUBBLEWRAP);
        return None;
    }
    let reachable = PUBLIC_PROBE
        .to_socket_addrs()
        .ok()
        .and_then(|mut addresses| addresses.next())
        .is_some_and(|address| {
            TcpStream::connect_timeout(&address, Duration::from_secs(3)).is_ok()
        });
    if !reachable {
        eprintln!("skipped: {PUBLIC_PROBE} is unreachable from the host");
        return None;
    }
    let root = std::env::temp_dir().join(format!("tool-row-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for directory in ["home", "work"] {
        fs::create_dir_all(root.join(directory)).unwrap();
    }
    Some(Root(root))
}

fn toolchain(variable: &str) -> Option<PathBuf> {
    let found = std::env::var_os(variable).map(PathBuf::from);
    if found.is_none() {
        eprintln!("skipped: {variable} names no toolchain directory");
    }
    found
}

fn record(name: &str, command: &str, output: &str) {
    if let Some(directory) = std::env::var_os("FACTORY_TRANSCRIPT") {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(PathBuf::from(directory).join(format!("tool-row-{name}.txt")))
            .unwrap();
        writeln!(file, "$ {command}\n{output}").unwrap();
    }
}

fn node_on_path() -> Option<Grant> {
    toolchain("FACTORY_NODE").map(|node| Grant::read_only(node, TOOLCHAIN_ON_PATH))
}

fn exists(root: &Root, path: &str) -> bool {
    root.path("work").join(path).exists()
}

#[test]
fn native_packages_fetch_their_binaries_through_the_mediator() {
    let Some(root) = root("native-fallbacks") else {
        return;
    };
    let Some(node) = node_on_path() else {
        return;
    };
    root.write(
        "package.json",
        r#"{"name":"native-fallbacks","private":true,"dependencies":{"esbuild":"0.28.2","@swc/core":"1.16.22","unrs-resolver":"1.13.0"}}"#,
    );
    let through_npm = r#"npm install --omit=optional --foreground-scripts --no-audit --no-fund
./node_modules/esbuild/bin/esbuild --version
node -e 'require("unrs-resolver").ResolverFactory'
node -e 'require("@swc/wasm").transformSync("const a: number = 1", {jsc: {parser: {syntax: "typescript"}}})'"#;
    let ended = root.run(
        "native-fallbacks",
        &root.session(through_npm, vec![node.clone()]),
    );
    assert_eq!(ended.exit, Exit::Code(0));
    assert!(exists(&root, "node_modules/@swc/wasm"));

    let without_npm = r#"rm -rf node_modules/esbuild/bin/esbuild node_modules/@unrs node_modules/unrs-resolver/resolver.linux-x64-gnu.node
env PATH=/usr/bin:/bin /usr/local/bin/node node_modules/esbuild/install.js
env PATH=/usr/bin:/bin /usr/local/bin/node node_modules/napi-postinstall/lib/cli.js unrs-resolver 1.13.0 check
./node_modules/esbuild/bin/esbuild --version
node -e 'require("unrs-resolver").ResolverFactory'"#;
    let ended = root.run("native-fallbacks", &root.session(without_npm, vec![node]));
    assert_eq!(ended.exit, Exit::Code(0));
}

#[test]
fn a_minimal_next_app_downloads_its_swc_and_builds() {
    let Some(root) = root("next-minimal") else {
        return;
    };
    let Some(node) = node_on_path() else {
        return;
    };
    root.write(
        "package.json",
        r#"{"name":"minimal-next","private":true,"dependencies":{"next":"16.4.5","react":"19.2.0","react-dom":"19.2.0"}}"#,
    );
    root.write(
        "app/layout.js",
        "export default function RootLayout({ children }) {\n  return (\n    <html lang=\"en\">\n      <body>{children}</body>\n    </html>\n  );\n}\n",
    );
    root.write(
        "app/page.js",
        "export default function Page() {\n  return <p>minimal</p>;\n}\n",
    );
    let script = "npm install --omit=optional --no-audit --no-fund\nnpx next build";
    let ended = root.run("next-minimal", &root.session(script, vec![node]));

    assert_eq!(ended.exit, Exit::Code(0));
    assert!(exists(&root, ".next/BUILD_ID"));
    assert!(root.path("home/.cache/next-swc").is_dir());
}

#[test]
fn a_product_frontend_builds_without_a_backend_or_a_token() {
    let Some(root) = root("next-product") else {
        return;
    };
    let (Some(node), Some(checkout)) = (node_on_path(), toolchain("FACTORY_NEXT_CHECKOUT")) else {
        return;
    };
    root.clone_of(&checkout);
    let script = "corepack --version\nyarn --version\nyarn install --immutable\nyarn build";
    let ended = root.run("next-product", &root.session(script, vec![node]));

    assert_eq!(ended.exit, Exit::Code(0));
    assert!(exists(&root, ".next/BUILD_ID"));
}

#[test]
fn a_session_gets_corepack_and_yarn_from_the_granted_node() {
    let Some(root) = root("corepack") else {
        return;
    };
    let Some(node) = node_on_path() else {
        return;
    };
    root.write(
        "package.json",
        r#"{"name":"corepack-probe","private":true,"packageManager":"yarn@4.9.2"}"#,
    );
    let bare = root.session("command -v node && node --version", Vec::new());
    assert_eq!(root.run("corepack", &bare).exit, Exit::Code(0));
    let granted = root.session(
        "command -v node corepack yarn\nnode --version\ncorepack --version\nyarn --version",
        vec![node],
    );

    assert_eq!(root.run("corepack", &granted).exit, Exit::Code(0));
    assert!(
        root.path("home/.cache/node/corepack/v1/yarn/4.9.2/yarn.js")
            .is_file()
    );
}

#[test]
fn the_codex_tui_checks_for_an_update_without_a_login() {
    let Some(root) = root("codex-update") else {
        return;
    };
    let Some(codex) = toolchain("FACTORY_CODEX") else {
        return;
    };
    let script = r#"/opt/codex/codex --version
status=0
sleep 30 | TERM=xterm-256color timeout -s INT 25 script -qfec /opt/codex/codex /tmp/tty.log >/dev/null 2>&1 || status=$?
test "$status" -eq 124
cat ~/.codex/version.json"#;
    let ended = root.run(
        "codex-update",
        &root.session(script, vec![Grant::read_only(codex, "/opt/codex")]),
    );

    assert_eq!(ended.exit, Exit::Code(0));
    assert!(root.path("home/.codex/version.json").is_file());
    assert!(!root.path("home/.codex/auth.json").exists());
}

#[test]
fn opencode_fetches_its_catalog_language_servers_and_plugins() {
    let Some(root) = root("opencode-downloads") else {
        return;
    };
    let (Some(opencode), Some(node)) = (toolchain("FACTORY_OPENCODE"), node_on_path()) else {
        return;
    };
    root.write(
        "opencode.json",
        r#"{"$schema":"https://opencode.ai/config.json","lsp":true,"plugin":["is-number@7.0.0"]}"#,
    );
    root.write("index.ts", "const a: number = \"x\";\nexport default a;\n");
    root.write("init.lua", "local x = 1\nreturn x\n");
    root.write("package.json", r#"{"name":"lsp-probe","private":true}"#);
    let script = r#"O=/opt/opencode/bin/opencode
$O --version
$O models > /dev/null
npm install --no-audit --no-fund typescript@6.0.3
timeout 240 $O debug lsp diagnostics index.ts
timeout 240 $O debug lsp diagnostics init.lua > /dev/null"#;
    let ended = root.run(
        "opencode-downloads",
        &root.session(
            script,
            vec![Grant::read_only(opencode, "/opt/opencode/bin"), node],
        ),
    );

    assert_eq!(ended.exit, Exit::Code(0));
    let cache = root.path("home/.cache/opencode");
    assert!(cache.join("models.json").is_file());
    assert!(cache.join("bin/lua-language-server-x64-linux").is_dir());
    assert!(cache.join("packages/is-number@7.0.0").is_dir());
}

#[test]
fn cargo_fetches_a_git_dependency_over_https() {
    let Some(root) = root("cargo-git") else {
        return;
    };
    let Some(rust) = toolchain("FACTORY_RUST_TOOLCHAIN") else {
        return;
    };
    root.write(
        "Cargo.toml",
        "[package]\nname = \"git-dependency\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\nitoa = { git = \"https://github.com/dtolnay/itoa\", tag = \"1.0.15\" }\n",
    );
    root.write(
        "src/main.rs",
        "fn main() {\n    println!(\"{}\", itoa::Buffer::new().format(42));\n}\n",
    );
    let script = r#"cargo --version
cargo run -q
rm -rf ~/.cargo/git target Cargo.lock
CARGO_NET_GIT_FETCH_WITH_CLI=false cargo run -q"#;
    let ended = root.run(
        "cargo-git",
        &root.session(script, vec![Grant::read_only(rust, TOOLCHAIN_ON_PATH)]),
    );

    assert_eq!(ended.exit, Exit::Code(0));
    assert!(root.path("home/.cargo/git/checkouts").is_dir());
}

#[test]
fn a_pnpm_monorepo_runs_its_rows_on_the_toolchain_layout() {
    let Some(root) = root("monorepo") else {
        return;
    };
    let (Some(node), Some(origin), Some(rows)) = (
        toolchain("FACTORY_TOOLCHAIN_NODE"),
        toolchain("FACTORY_MONOREPO"),
        toolchain("FACTORY_MONOREPO_ROWS"),
    ) else {
        return;
    };
    root.clone_of(&origin);
    fs::create_dir_all(root.path("cache")).unwrap();
    let mut failed = Vec::new();
    // Each row is "## title" and the lines of its script; every row is a session with a fresh home.
    for (number, row) in fs::read_to_string(rows).unwrap().split("\n## ").enumerate() {
        let (title, script) = row.trim_start_matches("## ").split_once('\n').unwrap();
        let home = root.path(&format!("home-{number}"));
        fs::create_dir_all(&home).unwrap();
        let _ = fs::remove_file(root.path("run").join(MEDIATOR_LOG));
        let mut execution = root.session(
            script,
            vec![
                Grant::read_only(&node, NODE_TOOLCHAIN),
                Grant::writable(root.path("cache"), CACHE),
            ],
        );
        execution.home = Some(home);
        execution.path = vec![format!("{NODE_TOOLCHAIN}/bin").into()];
        execution.environment = [
            ("COREPACK_HOME", "corepack"),
            ("npm_config_store_dir", "pnpm-store"),
            ("npm_config_cache", "npm"),
        ]
        .map(|(key, directory)| (key.to_string(), format!("{CACHE}/{directory}")))
        .into();
        let started = Instant::now();
        let ended = root.run(&format!("monorepo-{number:02}"), &execution);
        record(
            "monorepo-summary",
            title,
            &format!("{:?} in {} s", ended.exit, started.elapsed().as_secs()),
        );
        if ended.exit != Exit::Code(0) {
            failed.push(title.to_string());
        }
    }
    assert_eq!(failed, Vec::<String>::new());
}
