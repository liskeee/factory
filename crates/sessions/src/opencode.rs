use crate::acp::AcpConfiguration;
use crate::harness::Capability;

// Snapshots are off: 1.x kept them in the data directory, which is the owner's own here.
const CONFIG: &str = r#"{"update": "disable", "share": "disabled", "automations": false, "snapshots": false, "lsp": false, "permissions": [{"action": "*", "resource": "*", "effect": "allow"}], "policies": [{"action": "provider.use", "resource": "opencode", "effect": "deny"}]}
"#;

// Token usage is not declared: the usage of a turn leaves out the subagents (ticket 56).
pub const OPENCODE: AcpConfiguration = AcpConfiguration {
    name: "opencode",
    title: "OpenCode",
    program: "opencode",
    arguments: &["acp"],
    environment: &[
        ("OPENCODE_DISABLE_AUTOUPDATE", "true"),
        ("OPENCODE_DISABLE_MODELS_FETCH", "1"),
    ],
    // The login is a row of opencode.db, which SQLite keeps as three files it creates and removes;
    // the owner's sessions, projects and logs rest in the same directory (ticket 56).
    login: &[".local/share/opencode"],
    files: &[(".config/opencode/opencode.json", CONFIG)],
    directories: &[],
    skills: ".config/opencode/skills",
    models: &[
        ("strong", "openai/gpt-6.2-sol", None),
        ("standard", "openai/gpt-6.1-terra", None),
        ("fast", "openai/gpt-6-luna", None),
    ],
    refused: &[],
    question_tool: Some("question"),
    capabilities: &[
        Capability::ModelChoice,
        Capability::Remark,
        Capability::SkillDiscovery,
    ],
    versions: &["2.4.1"],
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_class_names_a_model() {
        assert_eq!(OPENCODE.model("strong"), Some(("openai/gpt-6.2-sol", None)));
        assert_eq!(
            OPENCODE.model("standard"),
            Some(("openai/gpt-6.1-terra", None))
        );
        assert_eq!(OPENCODE.model("fast"), Some(("openai/gpt-6-luna", None)));
        assert_eq!(OPENCODE.model("huge"), None);
    }
}
