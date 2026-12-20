// SkillTool: execute user-defined skill (prompt template) files programmatically.
//
// Skills are Markdown files discovered by `clawde_core::discover_skills`:
//   <project>/.clawde/skills/<name>.md   (also .agents/skills/, legacy .clawde/commands/)
//   ~/.clawde/skills/<name>.md           (also legacy ~/.clawde/commands/)
//   configured extra paths and git URLs
//
// Bundled skills (defined in bundled_skills.rs) are checked first before the
// discovered files, so they take precedence over same-named .md files.
//
// The model invokes this tool to expand a skill's prompt inline.
// Supports $ARGUMENTS ($1/$2 are also substituted) placeholder substitution.
// Use skill="list" to discover available skills.

use crate::bundled_skills::{expand_prompt, find_bundled_skill, user_invocable_skills};
use crate::{PermissionLevel, Tool, ToolContext, ToolResult};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use tracing::debug;

pub struct SkillTool;

#[derive(Debug, Deserialize)]
struct SkillInput {
    skill: String,
    #[serde(default)]
    args: Option<String>,
}

#[async_trait]
impl Tool for SkillTool {
    // Gates itself: calls `ctx.check_permission_for_path` in `execute()` (#210).
    fn self_gates(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        "Skill"
    }

    fn description(&self) -> &str {
        "Execute a skill (custom prompt template) by name. \
         Skills are .md files in .clawde/skills/ or ~/.clawde/skills/ \
         (legacy .clawde/commands/). \
         Use skill=\"list\" to discover available skills. \
         The expanded skill prompt is returned for you to act on."
    }

    fn permission_level(&self) -> PermissionLevel {
        PermissionLevel::ReadOnly
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "skill": {
                    "type": "string",
                    "description": "Skill name (without .md extension), or \"list\" to enumerate skills"
                },
                "args": {
                    "type": "string",
                    "description": "Arguments passed to the skill — replaces $ARGUMENTS in the template"
                }
            },
            "required": ["skill"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult {
        let params: SkillInput = match serde_json::from_value(input) {
            Ok(p) => p,
            Err(e) => return ToolResult::error(format!("Invalid input: {}", e)),
        };

        let skill_name = params.skill.trim().trim_end_matches(".md");
        if skill_name == "list" {
            let discovered = clawde_core::discover_skills_with_roots(
                &ctx.working_dir,
                &ctx.config.skills,
                &clawde_plugins::plugin_skill_roots(),
            );
            return list_skills(&discovered, &ctx.config.commands);
        }
        debug!(skill = skill_name, "Loading skill");
        let args_str = params.args.as_deref().unwrap_or("");

        // Check bundled skills first — they take precedence over disk files.
        if let Some(bundled) = find_bundled_skill(skill_name) {
            let args = params.args.as_deref().unwrap_or("");
            let prompt = expand_prompt(bundled, args);
            let prompt = prompt.trim().to_string();
            if prompt.is_empty() {
                return ToolResult::error(format!(
                    "Bundled skill '{}' expanded to empty content.",
                    skill_name
                ));
            }
            return ToolResult::success(prompt);
        }

        // Settings command templates come after bundled skills and before disk
        // discovery, matching slash dispatch order. They live in settings.json,
        // so there is no file path to pass through the permission gate.
        if let Some(template) = ctx.config.commands.get(skill_name) {
            let prompt = expand_template(&template.template, args_str);
            let prompt = prompt.trim().to_string();
            if prompt.is_empty() {
                return ToolResult::error(format!(
                    "Skill '{}' expanded to empty content.",
                    skill_name
                ));
            }
            return ToolResult::success(prompt);
        }

        let discovered = clawde_core::discover_skills_with_roots(
            &ctx.working_dir,
            &ctx.config.skills,
            &clawde_plugins::plugin_skill_roots(),
        );
        let Some(skill) = discovered.get(skill_name) else {
            return ToolResult::error(format!(
                "Skill '{}' not found. Use skill=\"list\" to see available skills.",
                skill_name
            ));
        };

        if let Err(e) = ctx.check_permission_for_tool_path(
            self,
            &format!("Load skill {}", params.skill),
            skill.source_path.clone(),
            true,
        ) {
            return ToolResult::error(e.to_string());
        }

        // Substitute $ARGUMENTS and positional $1/$2 (mirrors slash dispatch).
        let prompt = expand_template(&skill.template, args_str);
        let prompt = prompt.trim().to_string();
        if prompt.is_empty() {
            return ToolResult::error(format!("Skill '{}' expanded to empty content.", skill_name));
        }

        ToolResult::success(prompt)
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Expand `$ARGUMENTS` and positional `$1`/`$2` (mirrors slash dispatch).
fn expand_template(template: &str, args: &str) -> String {
    let mut words = args.split_whitespace();
    let arg1 = words.next().unwrap_or("");
    let arg2 = words.next().unwrap_or("");
    template
        .replace("$ARGUMENTS", args)
        .replace("$1", arg1)
        .replace("$2", arg2)
}

fn list_skills(
    discovered: &std::collections::HashMap<String, clawde_core::DiscoveredSkill>,
    settings_commands: &std::collections::HashMap<String, clawde_core::CommandTemplate>,
) -> ToolResult {
    let bundled = user_invocable_skills();
    let bundled_names: Vec<&str> = bundled.iter().map(|(n, _)| *n).collect();

    let mut lines: Vec<String> = bundled
        .iter()
        .map(|(name, desc)| format!("  {} — {} [bundled]", name, desc))
        .collect();

    // Settings templates, skipping any that shadow a bundled name.
    let mut settings: Vec<(&String, &clawde_core::CommandTemplate)> = settings_commands
        .iter()
        .filter(|(name, _)| !bundled_names.contains(&name.as_str()))
        .collect();
    settings.sort_by_key(|(name, _)| name.as_str());
    let mut shadowed_names: Vec<&str> = bundled_names.clone();
    for (name, template) in &settings {
        let desc = template.description.as_deref().unwrap_or("Custom command");
        lines.push(format!("  {} — {} [settings]", name, desc));
        shadowed_names.push(name.as_str());
    }

    // Disk skills, skipping any that shadow a bundled name or settings template.
    let mut disk: Vec<(&String, &clawde_core::DiscoveredSkill)> = discovered
        .iter()
        .filter(|(name, _)| !shadowed_names.contains(&name.as_str()))
        .collect();
    disk.sort_by_key(|(name, _)| name.as_str());
    for (name, skill) in &disk {
        lines.push(format!("  {} — {}", name, skill.description));
    }

    let total = lines.len();
    if total == 0 {
        return ToolResult::success(
            "No skills found. Create .md files in .clawde/skills/ to define skills.\n\
             Example: .clawde/skills/review.md"
                .to_string(),
        );
    }

    ToolResult::success(format!(
        "Available skills ({}):\n{}",
        total,
        lines.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run a future with `CLAWDE_HOME` pointed at a fresh temp dir so skill
    /// discovery never reads real user skills (and never races other
    /// env-mutating tests under parallelism). Serializes on the crate-wide
    /// [`crate::TEST_ENV_LOCK`] so all env-mutating tests in this crate share
    /// one mutex (AGENTS.md parallel-safe tests).
    #[allow(clippy::await_holding_lock)]
    // The guard must span the whole future: it serialises the CLAWDE_HOME
    // mutation against other env-mutating tests (same std::sync::Mutex
    // convention as crate::paths::ENV_LOCK). Test-only, single acquisition.
    async fn with_temp_home<T>(f: impl FnOnce(std::path::PathBuf) -> T) -> T::Output
    where
        T: std::future::Future,
    {
        let _lock = crate::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("CLAWDE_HOME", dir.path());
        let out = f(dir.path().to_path_buf()).await;
        std::env::remove_var("CLAWDE_HOME");
        out
    }

    #[tokio::test]
    async fn list_skills_is_hermetic_and_lists_bundled() {
        with_temp_home(|home| async move {
            let ctx = crate::test_support::allow_all_context(home);
            let res = SkillTool.execute(json!({ "skill": "list" }), &ctx).await;
            assert!(!res.is_error, "{}", res.content);
            assert!(res.content.contains("[bundled]"), "{}", res.content);
            assert!(res.content.contains("Available skills"), "{}", res.content);
        })
        .await;
    }

    #[tokio::test]
    async fn loads_legacy_commands_skill_with_argument_substitution() {
        with_temp_home(|home| async move {
            let commands_dir = home.join(".clawde").join("commands");
            std::fs::create_dir_all(&commands_dir).unwrap();
            std::fs::write(
                commands_dir.join("test-skill.md"),
                "---\nname: test-skill\ndescription: A test skill\n---\n\nDo the thing with $ARGUMENTS",
            )
            .unwrap();

            let ctx = crate::test_support::allow_all_context(home.clone());
            let res = SkillTool
                .execute(json!({ "skill": "test-skill", "args": "carefully" }), &ctx)
                .await;
            assert!(!res.is_error, "{}", res.content);
            assert_eq!(res.content, "Do the thing with carefully");
        })
        .await;
    }

    #[tokio::test]
    async fn loads_skills_dir_with_positional_arguments() {
        with_temp_home(|home| async move {
            let skills_dir = home.join(".clawde").join("skills");
            std::fs::create_dir_all(&skills_dir).unwrap();
            std::fs::write(
                skills_dir.join("first-skill.md"),
                "---\nname: first-skill\ndescription: From the skills folder\n---\n\nRun $1 then $2",
            )
            .unwrap();

            let ctx = crate::test_support::allow_all_context(home.clone());
            let res = SkillTool
                .execute(
                    json!({ "skill": "first-skill", "args": "alpha beta gamma" }),
                    &ctx,
                )
                .await;
            assert!(!res.is_error, "{}", res.content);
            assert_eq!(res.content, "Run alpha then beta");
        })
        .await;
    }

    #[tokio::test]
    async fn loads_bundled_skill_through_execute() {
        with_temp_home(|home| async move {
            let ctx = crate::test_support::allow_all_context(home);
            let res = SkillTool
                .execute(json!({ "skill": "simplify", "args": "this code" }), &ctx)
                .await;
            assert!(!res.is_error, "{}", res.content);
            assert!(res.content.contains("this code"), "{}", res.content);
        })
        .await;
    }

    #[tokio::test]
    async fn settings_command_template_loads_without_path_gate() {
        with_temp_home(|home| async move {
            let mut ctx = crate::test_support::allow_all_context(home);
            ctx.config.commands.insert(
                "greet".to_string(),
                clawde_core::CommandTemplate {
                    template: "Say $ARGUMENTS ($1/$2)".to_string(),
                    description: Some("Greet someone".to_string()),
                    agent: None,
                    model: None,
                },
            );
            let res = SkillTool
                .execute(json!({ "skill": "greet", "args": "hi there" }), &ctx)
                .await;
            assert!(!res.is_error, "{}", res.content);
            assert_eq!(res.content, "Say hi there (hi/there)");

            let list = SkillTool.execute(json!({ "skill": "list" }), &ctx).await;
            assert!(!list.is_error, "{}", list.content);
            assert!(
                list.content.contains("greet — Greet someone [settings]"),
                "{}",
                list.content
            );
        })
        .await;
    }

    #[tokio::test]
    async fn missing_skill_errors() {
        with_temp_home(|home| async move {
            let ctx = crate::test_support::allow_all_context(home);
            let res = SkillTool
                .execute(json!({ "skill": "does-not-exist" }), &ctx)
                .await;
            assert!(res.is_error);
            assert!(res.content.contains("not found"), "{}", res.content);
        })
        .await;
    }
}
