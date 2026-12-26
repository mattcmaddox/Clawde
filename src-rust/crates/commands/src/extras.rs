// Assorted commands: `/advisor`, `/fast`, `/color` (full).
//
// Extracted from lib.rs (issue #232). Behavior-preserving move.

use super::*;
use async_trait::async_trait;

pub struct AdvisorCommand;
pub struct FastCommand;
pub struct ImageCommand;
pub struct ColorSetCommand;
pub struct OllamaCommand;
pub struct OnlineCommand;
pub struct PrivateCommand;
pub struct OfflineCommand;
pub struct NetworkCommand;

fn apply_network_mode_command(
    ctx: &mut CommandContext,
    mode: clawde_core::NetworkMode,
) -> CommandResult {
    let mut settings = match Settings::load_sync() {
        Ok(settings) => settings,
        Err(error) => {
            return CommandResult::Error(format!(
                "Failed to load settings before changing network mode: {error}"
            ));
        }
    };
    settings.set_network_mode(mode);
    if let Err(error) = settings.save_sync() {
        return CommandResult::Error(format!("Failed to persist network mode: {error}"));
    }
    ctx.config.set_network_mode(mode);
    clawde_core::set_network_blocked(mode == clawde_core::NetworkMode::Offline);
    let label = match mode {
        clawde_core::NetworkMode::Public => "public (network tools allowed)",
        clawde_core::NetworkMode::Private => {
            "private (WebSearch via SearXNG only; other network tools blocked)"
        }
        clawde_core::NetworkMode::Offline => "offline (network blocked)",
    };
    CommandResult::ConfigChangeMessage(ctx.config.clone(), format!("Network mode: {label}."))
}

// ---- /online, /private and /offline ---------------------------------------

#[async_trait]
impl SlashCommand for OnlineCommand {
    fn name(&self) -> &str {
        "online"
    }
    fn description(&self) -> &str {
        "Switch to public network mode (all network tools allowed)"
    }
    fn help(&self) -> &str {
        "Usage: /online\n\n\
         Sets network mode to public and persists the choice. Network-capable tools\n\
         may connect directly. Equivalent to /ollama public (or /ollama online)."
    }

    async fn execute(&self, _args: &str, ctx: &mut CommandContext) -> CommandResult {
        apply_network_mode_command(ctx, clawde_core::NetworkMode::Public)
    }
}

#[async_trait]
impl SlashCommand for PrivateCommand {
    fn name(&self) -> &str {
        "private"
    }
    fn description(&self) -> &str {
        "Switch to private network mode (SearXNG-only WebSearch, no direct tools)"
    }
    fn help(&self) -> &str {
        "Usage: /private\n\n\
         Sets network mode to private and persists the choice. WebSearch must use\n\
         strict SearXNG; WebFetch, shell, MCP and other network tools are blocked.\n\
         Equivalent to /ollama private."
    }

    async fn execute(&self, _args: &str, ctx: &mut CommandContext) -> CommandResult {
        apply_network_mode_command(ctx, clawde_core::NetworkMode::Private)
    }
}

#[async_trait]
impl SlashCommand for OfflineCommand {
    fn name(&self) -> &str {
        "offline"
    }
    fn description(&self) -> &str {
        "Switch to offline network mode (all network tools blocked)"
    }
    fn help(&self) -> &str {
        "Usage: /offline\n\n\
         Sets network mode to offline and persists the choice.\n\
         Network-capable and indirect-process tools are removed immediately.\n\
         Equivalent to /ollama offline."
    }

    async fn execute(&self, _args: &str, ctx: &mut CommandContext) -> CommandResult {
        apply_network_mode_command(ctx, clawde_core::NetworkMode::Offline)
    }
}

/// Report the live network mode and resolved web-search configuration.
fn network_status_report(ctx: &CommandContext) -> String {
    let settings = Settings::load_effective_sync(&ctx.working_dir);
    let env_backend = std::env::var("PREFERRED_SEARCH_BACKEND").ok();
    let env_url = std::env::var("SEARXNG_URL").ok();
    let resolved = clawde_tools::web_search::resolve_search_config(
        env_backend.as_deref(),
        env_url.as_deref(),
        &settings,
    );
    let mode = ctx.config.resolve_network_mode();
    let mode_label = match mode {
        clawde_core::NetworkMode::Public => "public (network tools allowed)",
        clawde_core::NetworkMode::Private => {
            "private (WebSearch via strict SearXNG only; other network tools blocked)"
        }
        clawde_core::NetworkMode::Offline => "offline (network blocked)",
    };
    let preferred = resolved.preferred_backend.as_deref().unwrap_or("auto");
    let effective = if mode == clawde_core::NetworkMode::Private {
        "searxng (forced by private mode)".to_string()
    } else {
        preferred.to_string()
    };
    let endpoints = if resolved.searxng_urls.is_empty() {
        "(none)".to_string()
    } else {
        resolved.searxng_urls.join(", ")
    };
    let last = clawde_tools::web_search::get_last_search_backend();
    let last_line = if last.is_empty() {
        "none yet in this session".to_string()
    } else {
        last
    };
    format!(
        "Network mode: {mode_label}\n\
         Web search backend: {effective} (saved preference: {preferred})\n\
         SearXNG endpoints: {endpoints}\n\
         Last search backend: {last_line}\n\
         TUI: /network opens the Network & search panel (Alt+Shift+S).\n\
         Set with: /network public|private|offline · /network backend auto|searxng|firecrawl|duckduckgo · /network searxng <url[,url...]|clear"
    )
}

// ---- /network -------------------------------------------------------------

#[async_trait]
impl SlashCommand for NetworkCommand {
    fn name(&self) -> &str {
        "network"
    }
    fn aliases(&self) -> Vec<&str> {
        vec!["net"]
    }
    fn description(&self) -> &str {
        "Open the network & search panel, or set network mode and web search options"
    }
    fn arg_completions(&self, partial: &str) -> Vec<ArgCompletion> {
        let prefix = partial.trim().to_ascii_lowercase();
        [
            (
                "status",
                "Show the current network mode and web search configuration",
            ),
            (
                "public",
                "Apply public network mode (network tools allowed)",
            ),
            (
                "private",
                "Apply private network mode (SearXNG-only WebSearch, no direct tools)",
            ),
            (
                "offline",
                "Apply offline network mode (network tools blocked)",
            ),
            (
                "backend",
                "Set the search backend: /network backend <auto|searxng|firecrawl|duckduckgo>",
            ),
            (
                "searxng",
                "Set SearXNG endpoints: /network searxng <url[,url...]|clear>",
            ),
        ]
        .into_iter()
        .filter(|(value, _)| value.starts_with(prefix.as_str()))
        .map(|(value, description)| ArgCompletion {
            value: value.into(),
            description: description.into(),
            available: true,
        })
        .collect()
    }
    fn help(&self) -> &str {
        "Usage: /network [status|public|private|offline|backend <name>|searxng <urls|clear>]\n\n\
         Bare /network opens the interactive Network & search panel in the TUI\n\
         (also Alt+Shift+S): pick Public, Private or Offline, choose the web search\n\
         backend, and edit the SearXNG endpoints in place.\n\n\
         Subcommands:\n\
           /network status                    — show the current configuration\n\
           /network public|private|offline    — apply and persist the network mode\n\
           /network backend <name>            — auto, searxng, firecrawl, duckduckgo\n\
           /network searxng <url[,url...]>    — set and persist SearXNG base URLs\n\
           /network searxng clear             — remove saved SearXNG base URLs\n\n\
         Private network mode forces strict SearXNG for WebSearch regardless of\n\
         the saved backend preference."
    }

    async fn execute(&self, args: &str, ctx: &mut CommandContext) -> CommandResult {
        let arg = args.trim();
        let lower = arg.to_ascii_lowercase();
        match lower.as_str() {
            "" | "status" => CommandResult::Message(network_status_report(ctx)),
            "public" | "online" => {
                apply_network_mode_command(ctx, clawde_core::NetworkMode::Public)
            }
            "private" => apply_network_mode_command(ctx, clawde_core::NetworkMode::Private),
            "offline" | "isolated" => {
                apply_network_mode_command(ctx, clawde_core::NetworkMode::Offline)
            }
            _ => {
                let mut parts = arg.splitn(2, char::is_whitespace);
                let head = parts.next().unwrap_or_default().to_ascii_lowercase();
                let rest = parts.next().unwrap_or_default().trim();
                match head.as_str() {
                    "backend" | "search" => {
                        let backend = rest.to_ascii_lowercase();
                        if !matches!(
                            backend.as_str(),
                            "auto" | "searxng" | "firecrawl" | "duckduckgo"
                        ) {
                            return CommandResult::Error(format!(
                                "Unknown search backend '{}'. Valid values: auto, searxng, firecrawl, duckduckgo.",
                                rest
                            ));
                        }
                        let mut settings = match Settings::load_sync() {
                            Ok(settings) => settings,
                            Err(error) => {
                                return CommandResult::Error(format!(
                                    "Failed to load settings: {error}"
                                ));
                            }
                        };
                        settings.preferred_search_backend = backend.clone();
                        if let Err(error) = settings.save_sync() {
                            return CommandResult::Error(format!(
                                "Failed to persist search backend: {error}"
                            ));
                        }
                        let mut message = format!("Search backend set to {backend}.");
                        if ctx.config.resolve_network_mode()
                            == clawde_core::NetworkMode::Private
                            && backend != "searxng"
                        {
                            message.push_str(
                                " Private network mode still forces strict SearXNG for WebSearch.",
                            );
                        }
                        if std::env::var("PREFERRED_SEARCH_BACKEND")
                            .ok()
                            .is_some_and(|value| !value.trim().is_empty())
                        {
                            message.push_str(
                                " PREFERRED_SEARCH_BACKEND is set in the environment and overrides this preference.",
                            );
                        }
                        CommandResult::Message(message)
                    }
                    "searxng" => {
                        let urls = if rest.eq_ignore_ascii_case("clear")
                            || rest.eq_ignore_ascii_case("none")
                        {
                            Vec::new()
                        } else {
                            match clawde_tools::web_search::parse_searxng_url_list(rest) {
                                Ok(urls) => urls,
                                Err(error) => return CommandResult::Error(error),
                            }
                        };
                        let mut settings = match Settings::load_sync() {
                            Ok(settings) => settings,
                            Err(error) => {
                                return CommandResult::Error(format!(
                                    "Failed to load settings: {error}"
                                ));
                            }
                        };
                        settings.searxng_urls = urls.clone();
                        if let Err(error) = settings.save_sync() {
                            return CommandResult::Error(format!(
                                "Failed to persist SearXNG endpoints: {error}"
                            ));
                        }
                        let shown = if urls.is_empty() {
                            "(cleared)".to_string()
                        } else {
                            urls.join(", ")
                        };
                        let mut message = format!("SearXNG endpoints: {shown}.");
                        if std::env::var("SEARXNG_URL")
                            .ok()
                            .is_some_and(|value| !value.trim().is_empty())
                        {
                            message.push_str(
                                " SEARXNG_URL is set in the environment and overrides the saved list.",
                            );
                        }
                        CommandResult::Message(message)
                    }
                    _ => CommandResult::Error(
                        "Usage: /network [status|public|private|offline|backend <name>|searxng <urls|clear>]"
                            .to_string(),
                    ),
                }
            }
        }
    }
}

// ---- /advisor ------------------------------------------------------------

#[async_trait]
impl SlashCommand for AdvisorCommand {
    fn name(&self) -> &str {
        "advisor"
    }
    fn description(&self) -> &str {
        "Set or unset the server-side advisor model"
    }
    fn help(&self) -> &str {
        "Usage: /advisor [<model>|off|unset]\n\n\
         Sets the advisor model used for server-side suggestions.\n\
         Examples:\n\
           /advisor claude-opus-4-6   — set advisor model\n\
           /advisor off               — disable the advisor\n\
           /advisor                   — show current advisor setting"
    }

    async fn execute(&self, args: &str, _ctx: &mut CommandContext) -> CommandResult {
        let arg = args.trim();
        let settings_dir = clawde_core::config::Settings::config_dir();
        let settings_path = settings_dir.join("settings.json");

        // Read or create settings JSON
        let mut settings_val: serde_json::Value = settings_path
            .exists()
            .then(|| std::fs::read_to_string(&settings_path).ok())
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| serde_json::json!({}));

        match arg {
            "" => {
                let current = settings_val
                    .get("advisorModel")
                    .and_then(|v| v.as_str())
                    .unwrap_or("(not set)");
                CommandResult::Message(format!("Advisor model: {current}"))
            }
            "off" | "unset" | "none" => {
                settings_val
                    .as_object_mut()
                    .map(|m| m.remove("advisorModel"));
                if let Ok(json) = serde_json::to_string_pretty(&settings_val) {
                    let _ = std::fs::write(&settings_path, json);
                }
                CommandResult::Message("Advisor model unset.".to_string())
            }
            model => {
                // Basic validation: must look like a model identifier
                if model.starts_with("claude-") || model.contains('/') {
                    settings_val["advisorModel"] = serde_json::Value::String(model.to_string());
                    if let Ok(json) = serde_json::to_string_pretty(&settings_val) {
                        let _ = std::fs::write(&settings_path, json);
                    }
                    CommandResult::Message(format!("Advisor model set to: {model}"))
                } else {
                    CommandResult::Message(format!(
                        "Unknown model '{model}'. Model IDs should start with 'claude-'.\n\
                         Use /model to see available models."
                    ))
                }
            }
        }
    }
}

// ---- /image --------------------------------------------------------------

#[async_trait]
impl SlashCommand for ImageCommand {
    fn name(&self) -> &str {
        "image"
    }
    fn description(&self) -> &str {
        "Switch to a vision-capable (or other capability) model"
    }
    fn arg_completions(&self, partial: &str) -> Vec<ArgCompletion> {
        // If the user is typing --capability <value>, return capability names.
        if let Some(cap_val) = partial
            .strip_prefix("--capability ")
            .or_else(|| partial.strip_prefix("-c "))
            .or_else(|| partial.strip_prefix("--capability="))
        {
            crate::capability_arg_completions(cap_val)
        } else {
            vec![]
        }
    }
    fn help(&self) -> &str {
        "Usage: /image [--capability <cap>]\n\n\
         Switches to the best capability-matched model for the current provider.\n\
         Defaults to vision when no --capability flag is given.\n\
         After switching, paste an image with Ctrl+V to include it in your prompt.\n\n\
         Examples:\n\
           /image                          — switch to a vision model\n\
           /image --capability audio       — switch to an audio-capable model\n\
           /image -c tools                 — switch to a tool-calling model"
    }

    async fn execute(&self, args: &str, ctx: &mut CommandContext) -> CommandResult {
        let trimmed = args.trim();

        // --help: show available capability flags.
        if trimmed == "--help" || trimmed == "-h" {
            return CommandResult::Message(format!(
                "/image [--capability <cap>]\n\n\
                     Switches to the best model with the given capability.\n\
                     Defaults to vision when no flag is given.\n\
                     After switching, paste an image with Ctrl+V to include it in your prompt.\n\n\
                     {}\n\n\
                     Examples:\n\
                       /image\n\
                       /image --capability audio\n\
                       /image -c tools",
                crate::capability_help_text()
            ));
        }

        let provider_id = ctx.config.selected_provider_id();
        let registry = clawde_api::ModelRegistry::new();

        // Determine which capability to filter by (default: Vision)
        // using the shared helper to keep the match logic in one place.
        let target_cap = if let Some(cap_val) = trimmed
            .strip_prefix("--capability ")
            .or_else(|| trimmed.strip_prefix("-c "))
            .or_else(|| trimmed.strip_prefix("--capability="))
            .map(|s| s.trim())
        {
            match crate::parse_capability_str(&cap_val.to_lowercase()) {
                Some(cap) => cap,
                None => {
                    return CommandResult::Message(format!(
                        "Unknown capability '{}'. Valid: image, audio, pdf, video, tools, reasoning, json",
                        cap_val
                    ));
                }
            }
        } else {
            clawde_api::ModelCapability::Vision
        };

        let cap_label = crate::capability_label(target_cap);

        // Use the generic capability-based lookup.
        let model = provider_lookup_ids(provider_id)
            .into_iter()
            .flat_map(|lookup_id| {
                registry
                    .list_by_capability(target_cap)
                    .into_iter()
                    .filter(move |m| &*m.info.provider_id == lookup_id)
            })
            .next()
            .map(|m| m.info.id.to_string())
            .or_else(|| {
                // Fallback: search across ALL providers for any model with this capability.
                registry
                    .list_by_capability(target_cap)
                    .first()
                    .map(|m| m.info.id.to_string())
            });

        if let Some(model_id) = model {
            let model_name = stripped_model_for_provider(provider_id, &model_id).to_string();
            let mut new_config = ctx.config.clone();
            new_config.model = Some(canonical_model_for_provider(provider_id, &model_id));
            CommandResult::ConfigChangeMessage(
                new_config,
                format!("Switched to {} — capable of {}.\n", model_name, cap_label),
            )
        } else {
            CommandResult::Message(format!(
                "No {}-capable model found for the current provider.\n\
                     Try switching to a different provider with /connect.",
                cap_label
            ))
        }
    }
}

// ---- /fast (/speed) ------------------------------------------------------

#[async_trait]
impl SlashCommand for FastCommand {
    fn name(&self) -> &str {
        "fast"
    }
    fn aliases(&self) -> Vec<&str> {
        vec!["speed"]
    }
    fn description(&self) -> &str {
        "Toggle fast mode (uses a faster/cheaper model)"
    }
    fn help(&self) -> &str {
        "Usage: /fast [on|off]\n\n\
         Fast mode switches to the active provider's smaller, faster model\n\
         for quick responses. Toggle without argument to switch.\n\
         The setting is persisted to ~/.clawde/ui-settings.json."
    }

    async fn execute(&self, args: &str, ctx: &mut CommandContext) -> CommandResult {
        let current = load_ui_settings();
        let currently_on = current.fast_mode.unwrap_or(false);

        let enable = match args.trim() {
            "on" | "enable" | "true" | "1" => true,
            "off" | "disable" | "false" | "0" => false,
            "" => !currently_on,
            other => {
                return CommandResult::Error(format!(
                    "Unknown argument '{}'. Use: /fast [on|off]",
                    other
                ));
            }
        };

        if let Err(e) = mutate_ui_settings(|s| s.fast_mode = Some(enable)) {
            return CommandResult::Error(format!("Failed to save setting: {}", e));
        }

        let provider_id = ctx.config.selected_provider_id();
        let fast_model = resolve_fast_model_id(&ctx.config);
        let normal_model =
            stripped_model_for_provider(provider_id, ctx.config.effective_model()).to_string();

        if enable {
            let mut new_config = ctx.config.clone();
            new_config.model = Some(canonical_model_for_provider(provider_id, &fast_model));
            CommandResult::ConfigChangeMessage(
                new_config,
                format!(
                    "Fast mode ON. Using {} for quicker, cheaper responses.\n\
                     Use /fast off to return to {}.",
                    fast_model, normal_model
                ),
            )
        } else {
            let mut new_config = ctx.config.clone();
            // Restore default / saved model
            new_config.model = None;
            let restored_model =
                stripped_model_for_provider(provider_id, new_config.effective_model()).to_string();
            CommandResult::ConfigChangeMessage(
                new_config,
                format!(
                    "Fast mode OFF. Restored to default model ({}).",
                    restored_model
                ),
            )
        }
    }
}

// ---- /color (full implementation) ----------------------------------------

#[async_trait]
impl SlashCommand for ColorSetCommand {
    fn name(&self) -> &str {
        "color-set"
    }
    fn hidden(&self) -> bool {
        true
    }
    fn description(&self) -> &str {
        "Internal: set prompt color — use /color instead"
    }

    async fn execute(&self, args: &str, _ctx: &mut CommandContext) -> CommandResult {
        let color = args.trim();
        if color.is_empty() {
            let current = load_ui_settings();
            return CommandResult::Message(format!(
                "Current prompt color: {}\n\
                 Use /color <name|#RRGGBB|default> to change it.\n\n\
                 Named colors: red, green, blue, yellow, cyan, magenta, white, orange, purple",
                current.prompt_color.as_deref().unwrap_or("default"),
            ));
        }

        let normalized = if color == "default" {
            None
        } else {
            // Validate hex or named color
            let known_colors = [
                "red", "green", "blue", "yellow", "cyan", "magenta", "white", "orange", "purple",
                "pink", "gray", "grey",
            ];
            let is_hex = color.starts_with('#')
                && (color.len() == 4 || color.len() == 7)
                && color[1..].chars().all(|c| c.is_ascii_hexdigit());
            if !is_hex && !known_colors.contains(&color.to_lowercase().as_str()) {
                return CommandResult::Error(format!(
                    "Unknown color '{}'. Use a color name (red, green, …) or a hex code (#RGB or #RRGGBB).",
                    color
                ));
            }
            Some(color.to_string())
        };

        match mutate_ui_settings(|s| s.prompt_color = normalized.clone()) {
            Ok(_) => CommandResult::Message(format!(
                "Prompt color set to {}.\n\
                 Restart the REPL for the change to take effect.",
                normalized.as_deref().unwrap_or("default")
            )),
            Err(e) => CommandResult::Error(format!("Failed to save color: {}", e)),
        }
    }
}

// ---- /ollama --------------------------------------------------------------

/// Show every canonical Ollama option with its current override or default,
/// plus the connection/mode/context summary that those options feed into.
fn ollama_options_report(
    ctx: &CommandContext,
    defaults: Option<&clawde_core::config::OllamaModelDefaults>,
) -> String {
    use clawde_api::providers::ollama_options as oo;

    let mut options = Settings::load_sync()
        .map(|settings| oo::canonical_options(&settings))
        .unwrap_or_default();
    if let Some(provider) = ctx.config.provider_configs.get("ollama") {
        for key in oo::OLLAMA_OPTION_KEYS {
            if let Some(value) = provider
                .options
                .get(*key)
                .and_then(|value| oo::normalize_option_value(key, value))
            {
                options.insert((*key).to_string(), value);
            }
        }
    }

    let model = ctx.config.effective_model().to_string();
    let host = ctx
        .config
        .resolve_provider_api_base("ollama")
        .and_then(|base| clawde_core::config::normalize_ollama_host(&base))
        .unwrap_or_else(|| "(not configured)".to_string());
    let mode = match ctx.config.resolve_network_mode() {
        clawde_core::NetworkMode::Public => "Public (network tools allowed)",
        clawde_core::NetworkMode::Private => "Private (WebSearch via SearXNG only)",
        clawde_core::NetworkMode::Offline => "Offline (network tools blocked)",
    };
    let registry = clawde_api::ModelRegistry::new();
    let context_window = clawde_query::compact::resolve_context_window_for_config(
        Some(&registry),
        &ctx.config,
        "ollama",
        &model,
    );
    let context_source = if oo::options_num_ctx(&options).is_some() {
        "from Clawde num_ctx override".to_string()
    } else if let Some(server_ctx) = defaults.and_then(|d| d.effective_num_ctx()) {
        if server_ctx == context_window {
            "from Ollama model default (/api/show)".to_string()
        } else {
            "Ollama/model default".to_string()
        }
    } else {
        "Ollama/model default (not reported by server)".to_string()
    };

    let mut out = String::from("Ollama settings\n");
    out.push_str(&format!(
        "  provider: {}\n",
        ctx.config.selected_provider_id()
    ));
    out.push_str(&format!("  model: {model}\n"));
    out.push_str(&format!("  host: {host}\n"));
    out.push_str(&format!("  mode: {mode}\n"));
    out.push_str(&format!(
        "  context window: {context_window} tokens ({context_source})\n"
    ));
    if let Some(defaults) = defaults {
        if !defaults.capabilities.is_empty() {
            out.push_str(&format!(
                "  capabilities: {}\n",
                defaults.capabilities.join(", ")
            ));
        }
    }
    out.push_str("\nOptions (Clawde override wins over Ollama/model default):\n");
    for spec in oo::OLLAMA_OPTION_SPECS {
        let (value, source) = match options.get(spec.key) {
            Some(value) => (oo::format_option_value(spec.key, value), "Clawde override"),
            None => {
                let server_value = defaults.and_then(|d| {
                    d.param(spec.key).map(str::to_string).or_else(|| {
                        (spec.key == "num_ctx")
                            .then(|| d.effective_num_ctx().map(|n| n.to_string()))
                            .flatten()
                    })
                });
                match server_value {
                    Some(value) => (value, "model default"),
                    None => ("Ollama default".to_string(), "model default"),
                }
            }
        };
        out.push_str(&format!("  {:<18} {:<20} {}\n", spec.key, value, source));
    }
    out.push_str("\nEdit: /ollama set <option> <value> · /ollama unset <option> · /ollama (opens the editor)\n");
    out.push_str("Examples: /ollama set num_ctx 32K · /ollama set temperature 0.2 · /ollama set top_k 20 · /ollama unset top_k");
    out
}

/// Persist one option change to both canonical settings locations, mirror it
/// into the live session config, and return the updated config so the caller
/// can emit a `ConfigChangeMessage`.
fn persist_ollama_option_command(
    ctx: &mut CommandContext,
    key: &str,
    value: Option<serde_json::Value>,
) -> Result<Config, String> {
    use clawde_api::providers::ollama_options as oo;
    let mut settings =
        Settings::load_sync().map_err(|error| format!("Failed to load settings: {error}"))?;
    let mut map = oo::canonical_options(&settings);
    match value {
        Some(value) => {
            map.insert(key.to_string(), value);
        }
        None => {
            map.remove(key);
        }
    }
    oo::persist_options(&mut settings, &map);
    settings
        .save_sync()
        .map_err(|error| format!("Failed to save Ollama option: {error}"))?;
    if let Some(saved) = settings.config.provider_configs.get("ollama") {
        ctx.config
            .provider_configs
            .insert("ollama".to_string(), saved.clone());
    }
    Ok(ctx.config.clone())
}

#[async_trait]
impl SlashCommand for OllamaCommand {
    fn name(&self) -> &str {
        "ollama"
    }
    fn description(&self) -> &str {
        "Configure Ollama host and options, and the session network mode"
    }
    fn arg_completions(&self, _partial: &str) -> Vec<ArgCompletion> {
        vec![
            ArgCompletion {
                value: "config".into(),
                description: "Open the Ollama configuration screen".into(),
                available: true,
            },
            ArgCompletion {
                value: "status".into(),
                description: "Show loaded models and reported VRAM usage".into(),
                available: true,
            },
            ArgCompletion {
                value: "options".into(),
                description: "Show every Ollama option and its effective value".into(),
                available: true,
            },
            ArgCompletion {
                value: "set".into(),
                description: "Set an Ollama option: /ollama set <option> <value>".into(),
                available: true,
            },
            ArgCompletion {
                value: "unset".into(),
                description: "Clear an Ollama override: /ollama unset <option>".into(),
                available: true,
            },
            ArgCompletion {
                value: "public".into(),
                description: "Apply and persist public network mode (network tools allowed)".into(),
                available: true,
            },
            ArgCompletion {
                value: "private".into(),
                description: "Apply and persist private network mode (SearXNG-only WebSearch)"
                    .into(),
                available: true,
            },
            ArgCompletion {
                value: "offline".into(),
                description: "Apply and persist offline network mode (network tools blocked)"
                    .into(),
                available: true,
            },
            ArgCompletion {
                value: "online".into(),
                description: "Alias for public network mode".into(),
                available: true,
            },
            ArgCompletion {
                value: "isolated".into(),
                description: "Alias for offline network mode".into(),
                available: true,
            },
            ArgCompletion {
                value: "refresh".into(),
                description: "Re-probe the configured host and refresh its model list".into(),
                available: true,
            },
            ArgCompletion {
                value: "discover".into(),
                description: "Scan the LAN for Ollama servers (bounded, remote-only)".into(),
                available: true,
            },
        ]
    }

    async fn execute(&self, args: &str, ctx: &mut CommandContext) -> CommandResult {
        let arg = args.trim();
        if arg.eq_ignore_ascii_case("status") {
            return match clawde_core::ollama_status_for_config(&ctx.config).await {
                Ok(status) if status.models.is_empty() => CommandResult::Message(
                    "Ollama is reachable; no models are loaded in VRAM.".to_string(),
                ),
                Ok(status) => {
                    let total_vram: u64 = status
                        .models
                        .iter()
                        .filter_map(|model| model.size_vram)
                        .sum();
                    let models = status
                        .models
                        .iter()
                        .map(|model| {
                            let vram = model
                                .size_vram
                                .map(|bytes| format!("{} MB VRAM", bytes / 1_048_576))
                                .unwrap_or_else(|| "VRAM unknown".to_string());
                            format!("{} ({})", model.name, vram)
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    CommandResult::Message(format!(
                        "Ollama loaded: {}\nTotal reported VRAM: {} MB",
                        models,
                        total_vram / 1_048_576
                    ))
                }
                Err(error) => CommandResult::Error(error),
            };
        }

        if arg.eq_ignore_ascii_case("options") {
            let model = ctx.config.effective_model().to_string();
            let defaults = tokio::time::timeout(
                std::time::Duration::from_secs(4),
                clawde_core::config::ensure_ollama_model_defaults(&ctx.config, &model, 60),
            )
            .await
            .ok()
            .flatten();
            return CommandResult::Message(ollama_options_report(ctx, defaults.as_ref()));
        }

        let lower = arg.to_ascii_lowercase();
        if lower == "set" || lower.starts_with("set ") {
            use clawde_api::providers::ollama_options as oo;
            let rest = arg[3..].trim();
            let mut parts = rest.splitn(2, char::is_whitespace);
            let key = parts.next().unwrap_or("").trim();
            let value = parts.next().unwrap_or("").trim();
            if key.is_empty() || value.is_empty() {
                return CommandResult::Error(
                    "Usage: /ollama set <option> <value> (for example: /ollama set num_ctx 32K). Use /ollama options to list options.".to_string(),
                );
            }
            let parsed = match oo::parse_option_input(key, value) {
                Ok(Some(value)) => value,
                Ok(None) => {
                    return CommandResult::Error(
                        "A value is required. Use /ollama unset <option> to clear an override."
                            .to_string(),
                    );
                }
                Err(error) => return CommandResult::Error(error),
            };
            let display = oo::format_option_value(key, &parsed);
            return match persist_ollama_option_command(ctx, key, Some(parsed)) {
                Ok(config) => CommandResult::ConfigChangeMessage(
                    config,
                    format!("Ollama option {key} set to {display} (Clawde override)."),
                ),
                Err(error) => CommandResult::Error(error),
            };
        }
        if lower == "unset" || lower.starts_with("unset ") {
            use clawde_api::providers::ollama_options as oo;
            let key = arg[5..].trim();
            if key.is_empty() || key.split_whitespace().count() != 1 {
                return CommandResult::Error("Usage: /ollama unset <option>".to_string());
            }
            if oo::option_spec(key).is_none() {
                return CommandResult::Error(format!(
                    "Unknown Ollama option '{key}'. Use /ollama options to list options."
                ));
            }
            let present = Settings::load_sync()
                .map(|settings| oo::canonical_options(&settings).contains_key(key))
                .unwrap_or(false)
                || ctx
                    .config
                    .provider_configs
                    .get("ollama")
                    .is_some_and(|provider| provider.options.contains_key(key));
            if !present {
                return CommandResult::Message(format!(
                    "Ollama option {key} is already at the Ollama/model default."
                ));
            }
            return match persist_ollama_option_command(ctx, key, None) {
                Ok(config) => CommandResult::ConfigChangeMessage(
                    config,
                    format!("Ollama option {key} unset (Ollama/model default)."),
                ),
                Err(error) => CommandResult::Error(error),
            };
        }

        if arg.eq_ignore_ascii_case("config") || arg.is_empty() {
            return CommandResult::Message(
                "Open the Ollama configuration screen with /ollama to set the remote host, select an installed model, and tune every request option. In headless mode use /ollama options, /ollama set <option> <value>, and /ollama unset <option>.".to_string(),
            );
        }

        match lower.as_str() {
            "public" | "online" => {
                apply_network_mode_command(ctx, clawde_core::NetworkMode::Public)
            }
            "private" => apply_network_mode_command(ctx, clawde_core::NetworkMode::Private),
            "isolated" | "offline" => {
                apply_network_mode_command(ctx, clawde_core::NetworkMode::Offline)
            }
            _ => CommandResult::Message(
                "Usage: /ollama [config|status|options|set <option> <value>|unset <option>|public|private|offline]. Public permits network tools; private allows only WebSearch via strict SearXNG; offline blocks network tools immediately. The TUI configuration screen shows every Ollama option with its source and lets you edit them.".to_string(),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_ctx() -> CommandContext {
        CommandContext {
            config: Config::default(),
            cost_tracker: CostTracker::new(),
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

    #[tokio::test]
    async fn online_and_offline_apply_and_persist_network_mode() {
        let _home = crate::keys::tests::TestHome::new();
        let was_blocked = clawde_core::is_network_blocked();
        let mut ctx = test_ctx();

        assert!(crate::find_command("online").is_some());
        assert!(crate::find_command("offline").is_some());

        let result = OfflineCommand.execute("", &mut ctx).await;
        let CommandResult::ConfigChangeMessage(cfg, message) = result else {
            panic!("expected ConfigChangeMessage, got {result:?}");
        };
        assert_eq!(
            cfg.resolve_network_mode(),
            clawde_core::NetworkMode::Offline
        );
        assert_eq!(
            ctx.config.resolve_network_mode(),
            clawde_core::NetworkMode::Offline
        );
        assert!(clawde_core::is_network_blocked());
        assert!(message.contains("offline"));
        assert_eq!(
            Settings::load_sync()
                .expect("settings load")
                .config
                .resolve_network_mode(),
            clawde_core::NetworkMode::Offline
        );

        // `/ollama offline` is accepted as the same quick switch.
        let result = OllamaCommand.execute("offline", &mut ctx).await;
        assert!(matches!(result, CommandResult::ConfigChangeMessage(..)));
        assert_eq!(
            ctx.config.resolve_network_mode(),
            clawde_core::NetworkMode::Offline
        );

        let result = OnlineCommand.execute("", &mut ctx).await;
        let CommandResult::ConfigChangeMessage(cfg, message) = result else {
            panic!("expected ConfigChangeMessage, got {result:?}");
        };
        assert_eq!(cfg.resolve_network_mode(), clawde_core::NetworkMode::Public);
        assert!(!clawde_core::is_network_blocked());
        assert!(message.contains("public"));
        let settings = Settings::load_sync().expect("settings load");
        assert_eq!(
            settings.config.resolve_network_mode(),
            clawde_core::NetworkMode::Public
        );
        assert!(settings
            .providers
            .get("ollama")
            .and_then(|c| c.options.get("mode"))
            .is_none());

        // `/private` and `/ollama private` select online private search.
        assert!(crate::find_command("private").is_some());
        let result = PrivateCommand.execute("", &mut ctx).await;
        let CommandResult::ConfigChangeMessage(cfg, message) = result else {
            panic!("expected ConfigChangeMessage, got {result:?}");
        };
        assert_eq!(
            cfg.resolve_network_mode(),
            clawde_core::NetworkMode::Private
        );
        assert!(!clawde_core::is_network_blocked());
        assert!(message.contains("private"));
        assert!(message.contains("SearXNG"));
        assert_eq!(
            Settings::load_sync()
                .expect("settings load")
                .config
                .resolve_network_mode(),
            clawde_core::NetworkMode::Private
        );
        let result = OllamaCommand.execute("private", &mut ctx).await;
        assert!(matches!(result, CommandResult::ConfigChangeMessage(..)));
        assert_eq!(
            ctx.config.resolve_network_mode(),
            clawde_core::NetworkMode::Private
        );
        clawde_core::set_network_blocked(was_blocked);
    }

    #[tokio::test]
    async fn network_command_reports_and_sets_search_options() {
        let _home = crate::keys::tests::TestHome::new();
        let mut ctx = test_ctx();
        assert!(crate::find_command("network").is_some());

        let result = NetworkCommand.execute("status", &mut ctx).await;
        let CommandResult::Message(report) = result else {
            panic!("expected status report, got {result:?}");
        };
        assert!(report.contains("Network mode: public"));
        assert!(report.contains("Web search backend: auto"));
        assert!(report.contains("/network"));

        let result = NetworkCommand.execute("backend searxng", &mut ctx).await;
        let CommandResult::Message(message) = result else {
            panic!("expected backend confirmation, got {result:?}");
        };
        assert!(message.contains("Search backend set to searxng"));
        assert_eq!(
            Settings::load_sync()
                .expect("settings load")
                .preferred_search_backend,
            "searxng"
        );

        let result = NetworkCommand
            .execute(
                "searxng http://one.example:8765/, http://two.example:8765",
                &mut ctx,
            )
            .await;
        let CommandResult::Message(message) = result else {
            panic!("expected endpoint confirmation, got {result:?}");
        };
        assert!(message.contains("http://one.example:8765, http://two.example:8765"));
        assert_eq!(
            Settings::load_sync().expect("settings load").searxng_urls,
            vec![
                "http://one.example:8765".to_string(),
                "http://two.example:8765".to_string()
            ]
        );

        let result = NetworkCommand
            .execute("searxng ftp://bad.example", &mut ctx)
            .await;
        assert!(matches!(result, CommandResult::Error(ref e) if e.contains("Invalid SearXNG URL")));
        let result = NetworkCommand.execute("backend bogus", &mut ctx).await;
        assert!(
            matches!(result, CommandResult::Error(ref e) if e.contains("Unknown search backend"))
        );

        let result = NetworkCommand.execute("searxng clear", &mut ctx).await;
        assert!(matches!(result, CommandResult::Message(ref m) if m.contains("cleared")));
        assert!(Settings::load_sync()
            .expect("settings load")
            .searxng_urls
            .is_empty());
    }

    #[tokio::test]
    async fn ollama_options_commands_report_set_and_unset() {
        let _home = crate::keys::tests::TestHome::new();
        let mut ctx = test_ctx();

        // Seed a stale top-level value to prove set/unset keep both settings
        // locations in sync and cannot revive old values.
        let mut settings = Settings::load_sync().expect("settings load");
        settings
            .providers
            .entry("ollama".to_string())
            .or_default()
            .options
            .insert("num_ctx".to_string(), serde_json::json!(4096));
        settings.save_sync().expect("settings save");

        let report = OllamaCommand.execute("options", &mut ctx).await;
        let CommandResult::Message(report) = report else {
            panic!("expected options report, got {report:?}");
        };
        assert!(report.contains("Ollama settings"));
        assert!(report.contains("num_ctx"));
        assert!(report.contains("top_k"));
        assert!(report.contains("Ollama/model default"));
        assert!(report.contains("/ollama set"));

        let result = OllamaCommand.execute("set num_ctx 32K", &mut ctx).await;
        let CommandResult::ConfigChangeMessage(cfg, message) = result else {
            panic!("expected config change, got {result:?}");
        };
        assert!(message.contains("num_ctx") && message.contains("32K"));
        assert_eq!(
            cfg.provider_configs["ollama"]
                .options
                .get("num_ctx")
                .and_then(|v| v.as_u64()),
            Some(32_768)
        );
        let settings = Settings::load_sync().expect("settings load");
        assert_eq!(
            settings.providers["ollama"]
                .options
                .get("num_ctx")
                .and_then(|v| v.as_u64()),
            Some(32_768)
        );

        let result = OllamaCommand.execute("set top_k 20", &mut ctx).await;
        assert!(matches!(result, CommandResult::ConfigChangeMessage(..)));
        assert_eq!(
            ctx.config.provider_configs["ollama"]
                .options
                .get("top_k")
                .and_then(|v| v.as_u64()),
            Some(20)
        );

        let report = OllamaCommand.execute("options", &mut ctx).await;
        let CommandResult::Message(report) = report else {
            panic!("expected options report");
        };
        assert!(report.contains("32768"));
        assert!(report.contains("Clawde override"));

        let result = OllamaCommand.execute("unset num_ctx", &mut ctx).await;
        assert!(matches!(result, CommandResult::ConfigChangeMessage(..)));
        let settings = Settings::load_sync().expect("settings load");
        assert!(!settings.config.provider_configs["ollama"]
            .options
            .contains_key("num_ctx"));
        assert!(!settings.providers["ollama"].options.contains_key("num_ctx"));
        assert!(!ctx.config.provider_configs["ollama"]
            .options
            .contains_key("num_ctx"));

        let result = OllamaCommand.execute("set top_p 1.5", &mut ctx).await;
        assert!(matches!(result, CommandResult::Error(ref e) if e.contains("between 0 and 1")));
        let result = OllamaCommand.execute("set bogus 1", &mut ctx).await;
        assert!(
            matches!(result, CommandResult::Error(ref e) if e.contains("Unknown Ollama option"))
        );
        let result = OllamaCommand.execute("unset bogus", &mut ctx).await;
        assert!(
            matches!(result, CommandResult::Error(ref e) if e.contains("Unknown Ollama option"))
        );
    }

    #[test]
    fn ollama_options_report_uses_server_reported_defaults() {
        let _home = crate::keys::tests::TestHome::new();
        let host = "http://ollama-report-test.example:11434";
        let model = "report-test:model";
        clawde_core::config::record_ollama_model_defaults(
            host,
            model,
            clawde_core::config::OllamaModelDefaults {
                params: vec![
                    ("temperature".to_string(), "0.2".to_string()),
                    ("top_k".to_string(), "20".to_string()),
                    ("top_p".to_string(), "0.95".to_string()),
                    ("num_ctx".to_string(), "32768".to_string()),
                ],
                context_length: Some(262_144),
                capabilities: vec![
                    "completion".to_string(),
                    "tools".to_string(),
                    "thinking".to_string(),
                ],
                fetched_at: 0,
            },
        );
        let mut ctx = test_ctx();
        ctx.config.provider = Some("ollama".to_string());
        ctx.config.model = Some(model.to_string());
        ctx.config
            .provider_configs
            .entry("ollama".to_string())
            .or_default()
            .api_base = Some(format!("{host}/v1"));
        let defaults = clawde_core::config::cached_ollama_model_defaults_for(&ctx.config, model);
        let report = ollama_options_report(&ctx, defaults.as_ref());
        assert!(
            report.contains("context window: 32768 tokens (from Ollama model default (/api/show))"),
            "{report}"
        );
        let row = |key: &str| {
            report
                .lines()
                .find(|line| line.trim_start().starts_with(key))
                .unwrap_or_else(|| panic!("missing row {key} in:\n{report}"))
                .to_string()
        };
        for (key, value) in [("temperature", "0.2"), ("top_k", "20"), ("top_p", "0.95")] {
            let line = row(key);
            assert!(
                line.contains(value) && line.contains("model default"),
                "{key} row should show the server default: {line}"
            );
        }
    }
}
