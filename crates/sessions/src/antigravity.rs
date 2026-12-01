use crate::acp::AcpConfiguration;
use crate::harness::Capability;

const SETTINGS: &str = r#"{"agentMode": "", "toolPermission": "always-proceed", "artifactReviewPolicy": "always-proceed", "allowNonWorkspaceAccess": true, "enableTerminalSandbox": false, "showTips": false, "showFeedbackSurvey": false, "notifications": false, "trustedWorkspaces": ["/factory/folder"]}
"#;
const CONFIG: &str = r#"{"plugins": {"swarm": {"enabled": false}}}
"#;

// Token usage is not declared: the usage of a turn leaves out the subagents (ticket 54).
pub const ANTIGRAVITY: AcpConfiguration = AcpConfiguration {
    name: "antigravity",
    title: "Antigravity",
    program: "agy",
    arguments: &["acp", "--disable-telemetry"],
    environment: &[],
    login: &[".gemini/antigravity-cli/antigravity-oauth-token"],
    files: &[
        (".gemini/antigravity-cli/settings.json", SETTINGS),
        (".gemini/config/config.json", CONFIG),
    ],
    directories: &[],
    skills: ".gemini/config/skills",
    models: &[
        ("strong", "gemini-4-neon", Some("high")),
        ("standard", "gemini-4-argon", Some("medium")),
        ("fast", "gemini-3.8-flash", Some("medium")),
    ],
    refused: &[],
    question_tool: Some("Run ask_question"),
    capabilities: &[
        Capability::ModelChoice,
        Capability::Remark,
        Capability::SkillDiscovery,
    ],
    versions: &["1.5.18"],
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_class_names_a_model_and_its_effort() {
        assert_eq!(
            ANTIGRAVITY.model("strong"),
            Some(("gemini-4-neon", Some("high")))
        );
        assert_eq!(
            ANTIGRAVITY.model("standard"),
            Some(("gemini-4-argon", Some("medium")))
        );
        assert_eq!(
            ANTIGRAVITY.model("fast"),
            Some(("gemini-3.8-flash", Some("medium")))
        );
        assert_eq!(ANTIGRAVITY.model("huge"), None);
    }
}
