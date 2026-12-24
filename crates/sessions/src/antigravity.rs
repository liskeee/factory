use serde_json::json;

use crate::configuration::AcpConfiguration;

const SETTINGS: &str = r#"{"agentMode": "", "toolPermission": "always-proceed", "artifactReviewPolicy": "always-proceed", "allowNonWorkspaceAccess": true, "enableTerminalSandbox": false, "showTips": false, "showFeedbackSurvey": false, "notifications": false, "trustedWorkspaces": ["/factory/folder"]}
"#;
const CONFIG: &str = r#"{"plugins": {"swarm": {"enabled": false}}}
"#;

// Token usage is not declared: the usage of a turn leaves out the subagents (ticket 54).
pub fn antigravity() -> AcpConfiguration {
    AcpConfiguration::read(
        &json!({
            "name": "antigravity",
            "title": "Antigravity",
            "program": "agy",
            "arguments": ["acp", "--disable-telemetry"],
            "login": [".gemini/antigravity-cli/antigravity-oauth-token"],
            "files": {
                ".gemini/antigravity-cli/settings.json": SETTINGS,
                ".gemini/config/config.json": CONFIG
            },
            "skills": ".gemini/config/skills",
            "models": {
                "strong": { "model": "gemini-4-neon", "effort": "high" },
                "standard": { "model": "gemini-4-carbon", "effort": "medium" },
                "fast": { "model": "gemini-4-hydrogen", "effort": "medium" }
            },
            "hosts": [
                "daily-cloudcode-pa.googleapis.com",
                "aicode.googleapis.com",
                "www.googleapis.com",
                "lh3.googleusercontent.com",
                "oauth2.googleapis.com"
            ],
            "question_tool": "Run ask_question",
            "versions": ["1.5.23"]
        })
        .to_string(),
    )
    .expect("the built-in configuration of Antigravity is of the form")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_error_of_a_spent_limit_is_named_since_none_was_seen() {
        assert!(antigravity().limit_errors.is_empty());
    }

    #[test]
    fn each_class_names_a_model_and_its_effort() {
        let models = antigravity().models.unwrap();
        let model = |class| {
            (
                models[class].model.as_str(),
                models[class].effort.as_deref(),
            )
        };
        assert_eq!(model("strong"), ("gemini-4-neon", Some("high")));
        assert_eq!(model("standard"), ("gemini-4-carbon", Some("medium")));
        assert_eq!(model("fast"), ("gemini-4-hydrogen", Some("medium")));
    }
}
