use serde_json::json;

use crate::configuration::AcpConfiguration;

// Snapshots are off: 1.x kept them in the data directory, which is the owner's own here.
const CONFIG: &str = r#"{"update": "disable", "share": "disabled", "automations": false, "snapshots": false, "lsp": false, "permissions": [{"action": "*", "resource": "*", "effect": "allow"}], "policies": [{"action": "provider.use", "resource": "opencode", "effect": "deny"}]}
"#;

// Token usage is not declared: the usage of a turn leaves out the subagents (ticket 56).
// The login is a row of opencode.db, which SQLite keeps as three files it creates and removes;
// the owner's sessions, projects and logs rest in the same directory (ticket 56).
// The errors of a spent limit of the ChatGPT account: the first on a login over chatgpt.com, the second on its login
// `Sign in with ChatGPT`, which serves the same models.
// shortcut: both names were read in the program of 2.4.1 and not seen on the wire; correct them at the first real limit
pub fn opencode() -> AcpConfiguration {
    AcpConfiguration::read(
        &json!({
            "name": "opencode",
            "title": "OpenCode",
            "program": "opencode",
            "arguments": ["acp"],
            "environment": {
                "OPENCODE_DISABLE_AUTOUPDATE": "true",
                "OPENCODE_DISABLE_MODELS_FETCH": "1"
            },
            "login": [".local/share/opencode"],
            "files": { ".config/opencode/opencode.json": CONFIG },
            "skills": ".config/opencode/skills",
            "models": {
                "strong": { "model": "openai/gpt-6.2-sol" },
                "standard": { "model": "openai/gpt-6.1-terra" },
                "fast": { "model": "openai/gpt-6-luna" }
            },
            "hosts": ["chatgpt.com"],
            "question_tool": "question",
            "limit_errors": ["provider.quota", "provider.chatgpt-limit"],
            "subagents": {
                "capability": "opencode/child-session-updates",
                "notification": "opencode/session/child_update"
            },
            "versions": ["2.4.1"]
        })
        .to_string(),
    )
    .expect("the built-in configuration of OpenCode is of the form")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spent_limit_of_the_account_is_named_for_both_chatgpt_logins() {
        assert_eq!(
            opencode().limit_errors,
            ["provider.quota", "provider.chatgpt-limit"]
        );
    }

    #[test]
    fn each_class_names_a_model() {
        let models = opencode().models.unwrap();
        let model = |class| {
            (
                models[class].model.as_str(),
                models[class].effort.as_deref(),
            )
        };
        assert_eq!(model("strong"), ("openai/gpt-6.2-sol", None));
        assert_eq!(model("standard"), ("openai/gpt-6.1-terra", None));
        assert_eq!(model("fast"), ("openai/gpt-6-luna", None));
    }
}
