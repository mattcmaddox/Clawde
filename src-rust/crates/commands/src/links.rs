// Session link commands: `/links`.
//
// Extracted from lib.rs (issue #232). Behavior-preserving move.

use super::*;
use async_trait::async_trait;

pub struct LinksCommand;

/// Detect URLs in plain text. Mirrors the styling regex in tui::messages::markdown
/// so the user sees the same links the renderer highlights.
fn links_url_regex() -> &'static regex::Regex {
    static URL_RE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r"(?:https?|ftp)://\S+|www\.\S+").expect("links URL regex")
    });
    &URL_RE
}

fn strip_trailing_punct(url: &str) -> String {
    let mut s = url.to_string();
    while let Some(c) = s.chars().last() {
        if matches!(
            c,
            '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '}' | '\'' | '"' | '>'
        ) {
            s.pop();
        } else {
            break;
        }
    }
    s
}

/// Walk messages (oldest → newest), pulling text out of each block and
/// returning unique URLs in *most-recent-first* order.
fn extract_session_urls(messages: &[Message]) -> Vec<String> {
    let re = links_url_regex();
    let mut ordered: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    for msg in messages {
        let text: String = match &msg.content {
            clawde_core::types::MessageContent::Text(t) => t.clone(),
            clawde_core::types::MessageContent::Blocks(blocks) => blocks
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        };
        for m in re.find_iter(&text) {
            let url = strip_trailing_punct(m.as_str());
            if !url.is_empty() && seen.insert(url.clone()) {
                ordered.push(url);
            }
        }
    }
    // Most-recent first.
    ordered.reverse();
    ordered
}

#[async_trait]
impl SlashCommand for LinksCommand {
    fn name(&self) -> &str {
        "links"
    }
    fn aliases(&self) -> Vec<&str> {
        vec!["link"]
    }
    fn description(&self) -> &str {
        "List URLs in this session and open them in your browser"
    }
    fn arg_completions(&self, _partial: &str) -> Vec<ArgCompletion> {
        vec![
            ArgCompletion {
                value: "list".into(),
                description: "Print a numbered list of all URLs".into(),
                available: true,
            },
            ArgCompletion {
                value: "last".into(),
                description: "Open the most recent URL".into(),
                available: true,
            },
        ]
    }
    fn help(&self) -> &str {
        "Usage: /links [N | last | list]\n\n\
         /links            Open the most recent URL in your browser.\n\
         /links list       Print a numbered list of URLs (most recent first).\n\
         /links <N>        Open the Nth URL from /links list.\n\
         /links last       Same as /links (open most recent).\n\n\
         URLs are detected in user/assistant message text."
    }

    async fn execute(&self, args: &str, ctx: &mut CommandContext) -> CommandResult {
        let urls = extract_session_urls(&ctx.messages);
        if urls.is_empty() {
            return CommandResult::Message("No URLs found in this session yet.".to_string());
        }

        let arg = args.trim();

        // /links list -> print numbered list, don't open anything.
        if arg.eq_ignore_ascii_case("list") {
            let mut out = format!("URLs in this session ({}):\n", urls.len());
            for (i, u) in urls.iter().enumerate() {
                out.push_str(&format!("  {}. {}\n", i + 1, u));
            }
            out.push_str("\nRun /links <N> to open one in your browser.");
            return CommandResult::Message(out);
        }

        // Resolve which URL to open.
        let target = if arg.is_empty() || arg.eq_ignore_ascii_case("last") {
            &urls[0]
        } else {
            match arg.parse::<usize>() {
                Ok(n) if (1..=urls.len()).contains(&n) => &urls[n - 1],
                Ok(_) => {
                    return CommandResult::Error(format!(
                        "Index out of range. There are {} URLs — try /links list.",
                        urls.len()
                    ));
                }
                Err(_) => {
                    return CommandResult::Error(
                        "Usage: /links [N | last | list]. Run /links list to see indices."
                            .to_string(),
                    );
                }
            }
        };

        match open::that(target) {
            Ok(_) => CommandResult::Message(format!("Opening {} in your browser…", target)),
            Err(e) => CommandResult::Error(format!(
                "Could not open {}: {}. Copy it manually:\n{}",
                target, e, target
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clawde_core::types::{ContentBlock, Message};
    use std::path::PathBuf;

    fn make_ctx(messages: Vec<Message>) -> CommandContext {
        CommandContext {
            config: clawde_core::config::Config::default(),
            cost_tracker: clawde_core::cost::CostTracker::new(),
            messages,
            working_dir: PathBuf::from("."),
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

    // ---- extract_session_urls (pure) --------------------------------------

    #[test]
    fn extract_urls_most_recent_first() {
        let messages = vec![
            Message::user("see https://example.com/one for details"),
            Message::assistant("and https://example.com/two here"),
        ];
        let urls = extract_session_urls(&messages);
        assert_eq!(
            urls,
            vec![
                "https://example.com/two".to_string(),
                "https://example.com/one".to_string()
            ]
        );
    }

    #[test]
    fn extract_urls_dedupes_and_strips_trailing_punct() {
        let messages = vec![
            Message::user("visit https://example.com/doc). and https://example.com/other,"),
            Message::assistant("revisit https://example.com/doc later"),
        ];
        let urls = extract_session_urls(&messages);
        // Trailing punctuation stripped; repeats collapsed. Order is
        // first-seen order reversed: doc was seen first (in m1), so it ends
        // up second after the reversal.
        assert_eq!(
            urls,
            vec![
                "https://example.com/other".to_string(),
                "https://example.com/doc".to_string()
            ]
        );
    }

    #[test]
    fn extract_urls_only_text_blocks() {
        let messages = vec![Message::assistant_blocks(vec![
            ContentBlock::Text {
                text: "see https://example.com/blocked".to_string(),
            },
            ContentBlock::ToolUse {
                id: "t1".to_string(),
                name: "Grep".to_string(),
                input: serde_json::json!({}),
                thought_signature: None,
            },
        ])];
        let urls = extract_session_urls(&messages);
        assert_eq!(urls, vec!["https://example.com/blocked".to_string()]);
    }

    // ---- /links execute (hermetic paths only; opening skips the browser) ---

    #[tokio::test]
    async fn links_list_prints_numbered_urls() {
        let mut ctx = make_ctx(vec![
            Message::user("a https://example.com/one"),
            Message::assistant("b https://example.com/two"),
        ]);
        match LinksCommand.execute("list", &mut ctx).await {
            CommandResult::Message(m) => {
                assert!(m.contains("URLs in this session (2):"), "{}", m);
                assert!(m.contains("1. https://example.com/two"), "{}", m);
                assert!(m.contains("2. https://example.com/one"), "{}", m);
                assert!(m.contains("Run /links <N>"), "{}", m);
            }
            other => panic!("expected Message, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn links_no_urls_is_informative() {
        let mut ctx = make_ctx(vec![Message::user("no links here")]);
        match LinksCommand.execute("list", &mut ctx).await {
            CommandResult::Message(m) => {
                assert!(m.contains("No URLs found"), "{}", m);
            }
            other => panic!("expected Message, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn links_out_of_range_index_errors() {
        let mut ctx = make_ctx(vec![Message::user("https://example.com/only")]);
        match LinksCommand.execute("5", &mut ctx).await {
            CommandResult::Error(e) => {
                assert!(e.contains("Index out of range"), "{}", e);
            }
            other => panic!("expected Error, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn links_non_numeric_arg_errors() {
        let mut ctx = make_ctx(vec![Message::user("https://example.com/only")]);
        match LinksCommand.execute("foo", &mut ctx).await {
            CommandResult::Error(e) => {
                assert!(e.contains("Usage: /links"), "{}", e);
            }
            other => panic!("expected Error, got {:?}", other),
        }
    }
}
