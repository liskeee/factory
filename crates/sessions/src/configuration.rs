use std::collections::BTreeMap;
use std::path::{Component, Path};

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::harness::Capability;

// The names of the harnesses built into the factory, which no added configuration takes.
pub const BUILT_IN: &[&str] = &[
    "claude-code",
    "codex",
    "opencode",
    "antigravity",
    "stand-in",
];
pub const CLASSES: [&str; 3] = ["strong", "standard", "fast"];
pub const SESSION_LIMIT: u32 = 3;
// written in the session home by the executor, which no configuration replaces
const EXECUTOR_FILES: [&str; 2] = [".gitconfig", ".ssh/config"];

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClassEntry {
    pub model: String,
    #[serde(default)]
    pub effort: Option<String>,
}

// How an ACP harness tells of its subagents: the capability, in `_meta` of those of the client, that asks for it, and
// the notification that brings the state of one, in the form of OpenCode 2.4.1.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubagentNews {
    pub capability: String,
    pub notification: String,
}

// A harness that speaks ACP, as one JSON text of the form of part 9.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcpConfiguration {
    pub name: String,
    pub title: String,
    pub program: String,
    #[serde(default)]
    pub arguments: Vec<String>,
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
    // paths under the home, each a file or a directory, seen in the session at the same path
    pub login: Vec<String>,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    #[serde(default)]
    pub directories: Vec<String>,
    #[serde(default)]
    pub skills: Option<String>,
    // none: the sessions run on the default model of the harness
    #[serde(default)]
    pub models: Option<BTreeMap<String, ClassEntry>>,
    #[serde(default = "session_limit")]
    pub session_limit: u32,
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default)]
    pub refused: Vec<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    // naming the tool is the only declaration of the capability live question
    #[serde(default)]
    pub question_tool: Option<String>,
    // the names, in `data.errorName` of a failed prompt, of the errors that say the limit of the harness is spent
    #[serde(default)]
    pub limit_errors: Vec<String>,
    // none: the end of a turn counts whether subagents run or not
    #[serde(default)]
    pub subagents: Option<SubagentNews>,
    #[serde(default)]
    pub token_usage: bool,
    pub versions: Vec<String>,
}

fn session_limit() -> u32 {
    SESSION_LIMIT
}

// One fault of a configuration, as the owner is told it.
// Lower-case letters, digits and `-`, from a letter.
pub fn harness_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    pub field: &'static str,
    pub description: String,
}

impl AcpConfiguration {
    // Reads and checks a configuration; its name is not checked against the built-in harnesses.
    pub fn read(text: &str) -> Result<AcpConfiguration, Vec<Fault>> {
        // serde reads a form out of a list of its fields too, and a form with a flattened field out of an object alone
        #[derive(Deserialize)]
        #[serde(expecting = "a map")]
        struct Objects {
            #[serde(rename = "models")]
            _models: Option<BTreeMap<String, Map<String, Value>>>,
            #[serde(rename = "subagents")]
            _subagents: Option<Map<String, Value>>,
            #[serde(flatten)]
            _fields: Map<String, Value>,
        }
        let read = serde_json::from_str::<Objects>(text).and_then(|_| serde_json::from_str(text));
        let configuration: AcpConfiguration = read.map_err(|error| {
            vec![Fault {
                field: "text",
                description: error.to_string(),
            }]
        })?;
        let faults = configuration.faults();
        if faults.is_empty() {
            Ok(configuration)
        } else {
            Err(faults)
        }
    }

    fn faults(&self) -> Vec<Fault> {
        let mut faults = Vec::new();
        let mut fault = |field, description| faults.push(Fault { field, description });
        if !harness_name(&self.name) {
            fault(
                "name",
                format!(
                    "the name `{}` is not made of lower-case letters, digits and `-`",
                    self.name
                ),
            );
        }
        let written: Vec<(&'static str, &str)> = self
            .files
            .keys()
            .map(|path| ("files", path.as_str()))
            .chain(
                self.directories
                    .iter()
                    .map(|path| ("directories", path.as_str())),
            )
            .chain(self.skills.iter().map(|path| ("skills", path.as_str())))
            .collect();
        for (field, path) in &written {
            if !inside(path) {
                fault(
                    field,
                    format!("the path `{path}` is not a path inside the session home"),
                );
            } else if EXECUTOR_FILES.iter().any(|file| overlaps(path, file)) {
                fault(
                    field,
                    format!("the path `{path}` replaces a file the executor writes"),
                );
            }
        }
        for path in &self.login {
            if !inside(path) {
                fault(
                    "login",
                    format!("the login path `{path}` is not a path inside the home directory"),
                );
                continue;
            }
            let others = EXECUTOR_FILES
                .iter()
                .copied()
                .chain(written.iter().map(|(_, path)| *path));
            if let Some(other) = others.into_iter().find(|other| overlaps(path, other)) {
                fault(
                    "login",
                    format!(
                        "the login path `{path}` overlaps `{other}`, which the factory writes in the session home"
                    ),
                );
            }
        }
        if let Some(models) = &self.models
            && !(models.len() == CLASSES.len() && CLASSES.iter().all(|c| models.contains_key(*c)))
        {
            fault(
                "models",
                "the class table names strong, standard and fast, or is left out".into(),
            );
        }
        for host in self.hosts.iter().filter(|host| self.refused.contains(host)) {
            fault("hosts", format!("the host `{host}` is needed and refused"));
        }
        for tool in self.tools.iter().filter(|tool| !name_at_version(tool)) {
            fault("tools", format!("`{tool}` is no name@version"));
        }
        if self.limit_errors.iter().any(String::is_empty) {
            fault(
                "limit_errors",
                "an error that says the limit is spent has an empty name".into(),
            );
        }
        if let Some(news) = &self.subagents
            && (news.capability.is_empty() || news.notification.is_empty())
        {
            fault(
                "subagents",
                "the news of the subagents has an empty name".into(),
            );
        }
        if self.session_limit == 0 {
            fault(
                "session_limit",
                "the session limit is a whole number from 1".into(),
            );
        }
        if self.versions.is_empty() {
            fault(
                "versions",
                "a configuration names the versions it was run against".into(),
            );
        }
        faults
    }

    // The capabilities follow from the fields; a remark between turns comes from the generic adapter.
    pub fn capabilities(&self) -> Vec<Capability> {
        [
            (self.models.is_some(), Capability::ModelChoice),
            (self.question_tool.is_some(), Capability::LiveQuestion),
            (true, Capability::Remark),
            (self.token_usage, Capability::TokenUsage),
            (self.skills.is_some(), Capability::SkillDiscovery),
        ]
        .into_iter()
        .filter_map(|(declared, capability)| declared.then_some(capability))
        .collect()
    }
}

// What the engine knows of a harness: what its views show, and what a session's version and the capabilities a step
// requires are checked against.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Description {
    pub name: String,
    pub title: String,
    pub built_in: bool,
    // a configuration of the generic adapter, not an adapter in code
    pub configured: bool,
    // none: the sessions run on the default model of the harness
    pub models: Option<BTreeMap<String, ClassEntry>>,
    // whether its adapter hands the effort of a class entry to it
    pub sets_effort: bool,
    // the limit in force, and that of the configuration, which the owner may override
    pub session_limit: u32,
    pub session_limit_default: u32,
    pub versions: Vec<String>,
    pub capabilities: Vec<Capability>,
}

impl Description {
    // the warning for an installed version the adapter or the configuration was not run against
    pub fn another_version(&self, installed: &str) -> Option<String> {
        if self.versions.is_empty() || self.versions.iter().any(|version| version == installed) {
            return None;
        }
        let by = match self.configured {
            true => "the configuration",
            false => "the adapter",
        };
        Some(format!(
            "{installed} is installed and {by} was run against {}",
            self.versions.join(", ")
        ))
    }
}

impl AcpConfiguration {
    pub fn describe(&self, built_in: bool) -> Description {
        Description {
            name: self.name.clone(),
            title: self.title.clone(),
            built_in,
            configured: true,
            models: self.models.clone(),
            sets_effort: true,
            session_limit: self.session_limit,
            session_limit_default: self.session_limit,
            versions: self.versions.clone(),
            capabilities: self.capabilities(),
        }
    }
}

// The harnesses built into the factory, in the order of `BUILT_IN`.
pub fn built_in() -> Vec<Description> {
    let adapter = |name: &str,
                   title: &str,
                   model: fn(&str) -> Option<&'static str>,
                   versions: &[&str],
                   capabilities: &[Capability]| {
        Description {
            name: name.into(),
            title: title.into(),
            built_in: true,
            configured: false,
            models: Some(
                CLASSES
                    .iter()
                    .filter_map(|class| {
                        let model = model(class)?.to_string();
                        Some((
                            class.to_string(),
                            ClassEntry {
                                model,
                                effort: None,
                            },
                        ))
                    })
                    .collect(),
            ),
            sets_effort: true,
            session_limit: SESSION_LIMIT,
            session_limit_default: SESSION_LIMIT,
            versions: versions.iter().map(|version| version.to_string()).collect(),
            capabilities: capabilities.to_vec(),
        }
    };
    vec![
        adapter(
            "claude-code",
            "Claude Code",
            crate::claude_code::class_model,
            crate::CLAUDE_CODE_VERSIONS,
            crate::CLAUDE_CODE_CAPABILITIES,
        ),
        adapter(
            "codex",
            "Codex",
            crate::codex::codex_model,
            crate::CODEX_VERSIONS,
            crate::CODEX_CAPABILITIES,
        ),
        crate::opencode().describe(true),
        crate::antigravity().describe(true),
        Description {
            name: "stand-in".into(),
            title: "the stand-in harness".into(),
            built_in: true,
            configured: false,
            models: None,
            sets_effort: false,
            session_limit: SESSION_LIMIT,
            session_limit_default: SESSION_LIMIT,
            versions: Vec::new(),
            capabilities: crate::STAND_IN_CAPABILITIES.to_vec(),
        },
    ]
}

fn inside(path: &str) -> bool {
    let components: Vec<_> = Path::new(path).components().collect();
    components.iter().any(|c| matches!(c, Component::Normal(_)))
        && components
            .iter()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

// one is, holds or lies inside the other; a leading `./` names the same place
fn overlaps(one: &str, other: &str) -> bool {
    let plain = |path| Path::new(path).strip_prefix(".").unwrap_or(Path::new(path));
    let (one, other) = (plain(one), plain(other));
    one.starts_with(other) || other.starts_with(one)
}

pub(crate) fn name_at_version(entry: &str) -> bool {
    let plain = |word: &str| {
        !word.is_empty()
            && !word.starts_with('.')
            && word
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    };
    matches!(entry.split_once('@'), Some((name, version)) if plain(name) && plain(version))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADDED: &str = r#"{"name": "kilo", "title": "Kilo", "program": "kilo", "login": [".local/share/kilo"], "versions": ["1.0.0"]}"#;

    fn with(field: &str) -> String {
        ADDED.replacen('{', &format!("{{{field}, "), 1)
    }

    fn faults(text: &str) -> Vec<(&'static str, String)> {
        AcpConfiguration::read(text)
            .unwrap_err()
            .into_iter()
            .map(|fault| (fault.field, fault.description))
            .collect()
    }

    #[test]
    fn a_configuration_with_its_required_fields_alone_takes_the_defaults() {
        let configuration = AcpConfiguration::read(ADDED).unwrap();
        assert_eq!(configuration.session_limit, 3);
        assert_eq!(configuration.models, None);
        assert!(!configuration.token_usage);
        assert_eq!(configuration.capabilities(), [Capability::Remark]);
    }

    // Neither the fold nor the store reads the text of a configuration: one in the log that this parser refuses would
    // leave its harness out without a word.
    #[test]
    fn the_configuration_in_the_log_of_a_store_of_format_1_is_read() {
        let log = include_str!("../../workspace/tests/format_1/events.jsonl");
        let records = log.lines().map(|line| serde_json::from_str(line).unwrap());
        let events = records.flat_map(|record: Value| record["events"].as_array().unwrap().clone());
        let texts = events.filter(|event| event["event"] == "harness-added");
        let read: Vec<_> = texts
            .map(|event| AcpConfiguration::read(event["text"].as_str().unwrap()).unwrap())
            .collect();
        assert_eq!(read.len(), 1);
        // it leaves no field out
        let told = format!("{:#?}", read[0]);
        let empty = [": None", ": []", ": {}", ": false"].map(|value| told.matches(value).count());
        // the efforts of the two classes that set none
        assert_eq!(empty, [2, 0, 0, 0], "{told}");
    }

    #[test]
    fn an_unknown_field_or_a_missing_one_is_the_sentence_of_the_reader() {
        let unknown = faults(&with(r#""capabilities": []"#));
        assert_eq!(unknown[0].0, "text");
        assert!(
            unknown[0].1.contains("unknown field `capabilities`"),
            "{unknown:?}"
        );
        let missing = faults(&ADDED.replace(r#", "versions": ["1.0.0"]"#, ""));
        assert!(
            missing[0].1.contains("missing field `versions`"),
            "{missing:?}"
        );
    }

    #[test]
    fn a_text_or_a_class_written_as_a_list_of_its_fields_is_no_configuration() {
        let models = |strong: &str| {
            with(&format!(
                r#""models": {{"strong": {strong}, "standard": {{"model": "b"}}, "fast": {{"model": "c"}}}}"#
            ))
        };
        assert!(AcpConfiguration::read(&models(r#"{"model": "a"}"#)).is_ok());
        // every field in the order of the form
        let whole = r#"["kilo", "Kilo", "kilo", [], {}, [".local/share/kilo"], {}, [], null, null, 3, [], [], [], null, [], false, ["1.0.0"]]"#;
        for text in [&models(r#"["a"]"#), &models(r#"["a", "low"]"#), whole] {
            let faults = faults(text);
            assert_eq!((faults.len(), faults[0].0), (1, "text"), "{faults:?}");
            assert!(
                faults[0]
                    .1
                    .starts_with("invalid type: sequence, expected a map at line 1 column "),
                "{faults:?}"
            );
        }
    }

    #[test]
    fn every_fault_of_the_form_is_named_at_once() {
        let text = r#"{"name": "Kilo", "title": "Kilo", "program": "kilo",
            "login": ["/etc/kilo", ".ssh", ".kilo/settings.json/../x", ".kilo"],
            "files": {".kilo/settings.json": "{}", "../out": "", ".gitconfig": ""},
            "skills": ".kilo/skills",
            "models": {"strong": {"model": "a"}},
            "hosts": ["kilo.dev"], "refused": ["kilo.dev"], "tools": ["ripgrep"],
            "session_limit": 0, "versions": []}"#;
        assert_eq!(
            faults(text),
            [
                ("name", "the name `Kilo` is not made of lower-case letters, digits and `-`".to_string()),
                ("files", "the path `../out` is not a path inside the session home".into()),
                ("files", "the path `.gitconfig` replaces a file the executor writes".into()),
                ("login", "the login path `/etc/kilo` is not a path inside the home directory".into()),
                ("login", "the login path `.ssh` overlaps `.ssh/config`, which the factory writes in the session home".into()),
                ("login", "the login path `.kilo/settings.json/../x` is not a path inside the home directory".into()),
                ("login", "the login path `.kilo` overlaps `.kilo/settings.json`, which the factory writes in the session home".into()),
                ("models", "the class table names strong, standard and fast, or is left out".into()),
                ("hosts", "the host `kilo.dev` is needed and refused".into()),
                ("tools", "`ripgrep` is no name@version".into()),
                ("session_limit", "the session limit is a whole number from 1".into()),
                ("versions", "a configuration names the versions it was run against".into()),
            ]
        );
    }

    #[test]
    fn the_errors_of_a_spent_limit_are_named_and_declare_no_capability() {
        let plain = AcpConfiguration::read(ADDED).unwrap();
        assert!(plain.limit_errors.is_empty());
        let named = AcpConfiguration::read(&with(r#""limit_errors": ["provider.quota"]"#)).unwrap();
        assert_eq!(named.limit_errors, ["provider.quota"]);
        assert_eq!(named.capabilities(), plain.capabilities());
        assert_eq!(
            faults(&with(r#""limit_errors": ["", "provider.quota", ""]"#)),
            [(
                "limit_errors",
                "an error that says the limit is spent has an empty name".to_string()
            )]
        );
    }

    #[test]
    fn the_news_of_the_subagents_has_two_names_and_declares_no_capability() {
        let subagents = |text: &str| with(&format!(r#""subagents": {text}"#));
        let plain = AcpConfiguration::read(ADDED).unwrap();
        assert_eq!(plain.subagents, None);
        let named = subagents(r#"{"capability": "kilo/news", "notification": "kilo/child"}"#);
        let named = AcpConfiguration::read(&named).unwrap();
        assert_eq!(named.capabilities(), plain.capabilities());
        let news = named.subagents.unwrap();
        assert_eq!(
            (news.capability.as_str(), news.notification.as_str()),
            ("kilo/news", "kilo/child")
        );
        for empty in [
            r#"{"capability": "", "notification": "kilo/child"}"#,
            r#"{"capability": "kilo/news", "notification": ""}"#,
        ] {
            assert_eq!(
                faults(&subagents(empty)),
                [(
                    "subagents",
                    "the news of the subagents has an empty name".to_string()
                )]
            );
        }
        for other in [
            r#"["kilo/news", "kilo/child"]"#,
            r#"{"capability": "kilo/news"}"#,
            r#"{"capability": "kilo/news", "notification": "kilo/child", "depth": 1}"#,
        ] {
            assert_eq!(faults(&subagents(other))[0].0, "text", "{other}");
        }
    }

    #[test]
    fn a_path_written_with_a_leading_dot_slash_is_bounded_like_the_plain_path() {
        let text = with(
            r#""files": {"./.gitconfig": "", "./.kilo/settings.json": "{}"}, "skills": "./.ssh/config""#,
        )
        .replace(r#"".local/share/kilo""#, r#""./.ssh", ".kilo""#);
        assert_eq!(
            faults(&text),
            [
                ("files", "the path `./.gitconfig` replaces a file the executor writes".to_string()),
                ("skills", "the path `./.ssh/config` replaces a file the executor writes".into()),
                ("login", "the login path `./.ssh` overlaps `.ssh/config`, which the factory writes in the session home".into()),
                ("login", "the login path `.kilo` overlaps `./.kilo/settings.json`, which the factory writes in the session home".into()),
            ]
        );
    }

    #[test]
    fn a_login_path_beside_a_written_file_is_taken() {
        let text = with(r#""files": {".kilo/settings.json": "{}"}, "skills": ".kilo/skills""#)
            .replace(".local/share/kilo", ".kilo/auth.json");
        assert!(AcpConfiguration::read(&text).is_ok());
    }

    #[test]
    fn the_built_in_harnesses_are_described_in_their_order() {
        let names: Vec<String> = built_in().into_iter().map(|harness| harness.name).collect();
        assert_eq!(names, BUILT_IN);
        assert_eq!(
            built_in()[1].models.as_ref().unwrap()["fast"].model,
            "gpt-6-luna"
        );
    }

    #[test]
    fn the_adapter_of_every_harness_but_the_stand_in_sets_an_effort() {
        let without: Vec<String> = built_in()
            .into_iter()
            .filter(|harness| !harness.sets_effort)
            .map(|harness| harness.name)
            .collect();
        assert_eq!(without, ["stand-in"]);
        let added = AcpConfiguration::read(ADDED).unwrap();
        assert!(added.describe(false).sets_effort);
    }

    #[test]
    fn the_class_table_of_antigravity_alone_sets_an_effort() {
        let with: Vec<String> = built_in()
            .into_iter()
            .filter(|harness| {
                let mut entries = harness.models.iter().flatten();
                entries.any(|(_, entry)| entry.effort.is_some())
            })
            .map(|harness| harness.name)
            .collect();
        assert_eq!(with, ["antigravity"]);
    }

    #[test]
    fn a_version_that_is_not_named_is_told_beside_those_that_are() {
        let mut harness = built_in().remove(0);
        harness.versions = vec!["1.0.0".into(), "1.1.0".into()];
        assert_eq!(harness.another_version("1.1.0"), None);
        let told = |by| {
            Some(format!(
                "1.1.0-rc.1 is installed and {by} was run against 1.0.0, 1.1.0"
            ))
        };
        assert_eq!(harness.another_version("1.1.0-rc.1"), told("the adapter"));
        harness.configured = true;
        assert_eq!(
            harness.another_version("1.1.0-rc.1"),
            told("the configuration")
        );
        // the stand-in harness names none
        harness.versions.clear();
        assert_eq!(harness.another_version("1.1.0"), None);
    }

    #[test]
    fn the_capabilities_follow_from_the_fields() {
        use Capability::*;
        let models = r#""models": {"strong": {"model": "a"}, "standard": {"model": "b", "effort": "low"}, "fast": {"model": "c"}}"#;
        let read = |field| AcpConfiguration::read(&with(field)).unwrap();
        for (field, capabilities) in [
            (models, [ModelChoice, Remark]),
            (r#""question_tool": "ask""#, [LiveQuestion, Remark]),
            (r#""token_usage": true"#, [Remark, TokenUsage]),
            (r#""skills": ".kilo/skills""#, [Remark, SkillDiscovery]),
        ] {
            // the description of an added harness is what the engine checks a flow against
            assert_eq!(read(field).describe(false).capabilities, capabilities);
        }
        assert_eq!(
            read(models).models.unwrap()["standard"].effort.as_deref(),
            Some("low")
        );
    }
}
