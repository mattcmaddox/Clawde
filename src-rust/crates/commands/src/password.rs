// `/password` command — pull a remote credential vault, lock it, or show
// status.
//
// In the TUI, bare `/password` is intercepted to open the remote URL +
// password dialog, and `/password lock` relocks immediately. The command
// itself backs the non-interactive paths: `/password status`, `/password
// lock`, and a usage/status message if the command is reached headlessly.

use super::*;
use async_trait::async_trait;
use clawde_core::vault;

pub struct PasswordCommand;

fn status_message() -> String {
    let status = vault::status();
    let mut lines = vec![status.describe()];
    let remembered = Settings::load_sync()
        .ok()
        .and_then(|settings| settings.config.vault_url)
        .map(|url| vault::Vault::strip_url_password(&url));
    lines.push(format!(
        "remembered URL: {}",
        remembered
            .as_deref()
            .filter(|url| !url.trim().is_empty())
            .unwrap_or("(none)")
    ));
    if let Some(payload) = vault::unlocked_payload() {
        lines.push(format!(
            "unlocked providers: {} credential(s), {} key pool(s)",
            payload.credentials.len(),
            payload.keys.len()
        ));
    }
    if std::env::var_os("CLAWDE_VAULT_PASSWORD").is_some()
        || std::env::var_os("CLAWDE_VAULT_PASSWORD_FILE").is_some()
    {
        lines.push("headless unlock env: configured".to_string());
    }
    lines.join("\n")
}

#[async_trait]
impl SlashCommand for PasswordCommand {
    fn name(&self) -> &str {
        "password"
    }

    fn description(&self) -> &str {
        "Pull a remote credential vault, lock it, or show status"
    }

    fn help(&self) -> &str {
        "Usage: /password [status|lock]\n\
         \n\
         /password          Pull a remote vault.json (URL + password)\n\
         /password status   Show vault status, local vault path and publish path\n\
         /password lock     Drop the unlocked vault from memory for this session\n\
         \n\
         The URL field has a fixed https:// prefix: enter the site name or\n\
         host/path of the remote vault.json. Leave the password blank for a\n\
         plaintext vault served without auth. Otherwise the password is the\n\
         HTTP basic auth password (or the vault password for an encrypted\n\
         envelope published with `clawde vault init --encrypt`).\n\
         After a successful pull, every existing auth.json and vault.json copy\n\
         is rewritten with the same merged, non-duplicated set. Check Save\n\
         local copy to also create ~/.clawde/vault.json (override with\n\
         CLAWDE_VAULT_PATH); vault.json copies record the remote URL as their\n\
         origin. auth.json stays an equal copy without origin metadata.\n\
         Add basic auth as user:pass@host/path or set\n\
         CLAWDE_VAULT_BASIC_AUTH=user:pass. The URL is remembered in settings;\n\
         the password is never stored.\n\
         Headless modes unlock a remote vault via CLAWDE_VAULT_URL plus CLAWDE_VAULT_PASSWORD\n\
         (or --vault-password-file <path>); the local plaintext vault.json loads automatically."
    }

    fn arg_completions(&self, partial: &str) -> Vec<ArgCompletion> {
        let partial = partial.trim().to_lowercase();
        [
            ("status", "Show vault status and the local vault path"),
            (
                "lock",
                "Drop the decrypted vault from memory for this session",
            ),
        ]
        .into_iter()
        .filter(|(value, _)| {
            partial.is_empty() || value.starts_with(&partial) || partial.starts_with(*value)
        })
        .map(|(value, description)| ArgCompletion {
            value: value.to_string(),
            description: description.to_string(),
            available: true,
        })
        .collect()
    }

    async fn execute(&self, args: &str, _ctx: &mut CommandContext) -> CommandResult {
        match args.trim().to_ascii_lowercase().as_str() {
            "" | "status" => CommandResult::Message(status_message()),
            "lock" => {
                vault::lock();
                CommandResult::Message("Credential vault locked.".to_string())
            }
            other => CommandResult::Error(format!(
                "Unknown /password subcommand '{}'.\n{}",
                other,
                self.help()
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::tests::TestHome;

    fn test_ctx() -> CommandContext {
        CommandContext {
            config: clawde_core::config::Config::default(),
            cost_tracker: clawde_core::cost::CostTracker::new(),
            messages: vec![],
            working_dir: std::path::PathBuf::from("."),
            session_id: "test-session".to_string(),
            session_title: None,
            remote_session_url: None,
            mcp_manager: None,
            mcp_auth_runner: None,
            provider_registry: None,
            test_provider: None,
            effort: None,
            tool_use_tracker: None,
            autonomy: None,
            transient_prev_config: None,
        }
    }

    #[test]
    fn status_and_lock_are_text_results() {
        let _home = TestHome::new();
        vault::lock();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let ctx = &mut test_ctx();
        let CommandResult::Message(status) = rt.block_on(PasswordCommand.execute("status", ctx))
        else {
            panic!("expected status message");
        };
        assert!(status.contains("vault: locked"), "{status}");
        assert!(status.contains("local path:"), "{status}");

        let CommandResult::Message(locked) = rt.block_on(PasswordCommand.execute("lock", ctx))
        else {
            panic!("expected lock message");
        };
        assert!(locked.contains("locked"), "{locked}");
    }

    #[test]
    fn unknown_subcommand_is_an_error() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let result = rt.block_on(PasswordCommand.execute("bogus", &mut test_ctx()));
        assert!(matches!(result, CommandResult::Error(_)));
    }

    #[test]
    fn completions_offer_status_and_lock() {
        let values: Vec<String> = PasswordCommand
            .arg_completions("")
            .into_iter()
            .map(|entry| entry.value)
            .collect();
        assert_eq!(values, vec!["status", "lock"]);
        let filtered: Vec<String> = PasswordCommand
            .arg_completions("lo")
            .into_iter()
            .map(|entry| entry.value)
            .collect();
        assert_eq!(filtered, vec!["lock"]);
    }
}
