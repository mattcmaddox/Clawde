//! Progressive tool disclosure.
//!
//! The first request advertises only core tools plus any custom/MCP tools.
//! Advanced built-ins stay off the wire until the model discovers them through
//! `ToolSearch`; the transcript remembers that discovery, so later turns and
//! later prompts keep the tool advertised without extra state.

use std::collections::HashSet;

use clawde_core::types::{ContentBlock, Message, Role, ToolResultContent};
use clawde_tools::Tool;

/// Tool names advertised for the next request.
pub(crate) fn advertised_tool_names(
    tools: &[Box<dyn Tool>],
    messages: &[Message],
    defer_advanced: bool,
) -> HashSet<String> {
    let mut names: HashSet<String> = tools
        .iter()
        .filter(|tool| !defer_advanced || !tool.advanced())
        .map(|tool| tool.name().to_string())
        .collect();
    if !defer_advanced {
        return names;
    }
    let known: HashSet<String> = tools.iter().map(|tool| tool.name().to_string()).collect();
    names.extend(discovered_tool_names(messages, &known));
    names
}

/// Tool names surfaced by an earlier `ToolSearch` result in the transcript.
pub(crate) fn discovered_tool_names(
    messages: &[Message],
    known: &HashSet<String>,
) -> HashSet<String> {
    let mut search_ids: HashSet<String> = HashSet::new();
    for message in messages {
        if message.role != Role::Assistant {
            continue;
        }
        for block in message.content_blocks() {
            if let ContentBlock::ToolUse { id, name, .. } = block {
                if name == "ToolSearch" {
                    search_ids.insert(id.clone());
                }
            }
        }
    }
    let mut found = HashSet::new();
    if search_ids.is_empty() {
        return found;
    }
    for message in messages {
        for block in message.content_blocks() {
            let ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } = block
            else {
                continue;
            };
            if is_error.unwrap_or(false) || !search_ids.contains(&tool_use_id) {
                continue;
            }
            let text = match content {
                ToolResultContent::Text(text) => text,
                ToolResultContent::Blocks(blocks) => {
                    let Some(ContentBlock::Text { text }) = blocks.first() else {
                        continue;
                    };
                    text.clone()
                }
            };
            let text = text.as_str();
            for line in text.lines() {
                let trimmed = line.trim().trim_start_matches(['-', '*', ' ']);
                if let Some((name, _)) = trimmed.split_once(": ") {
                    let name = name.trim();
                    if known.contains(name) {
                        found.insert(name.to_string());
                    }
                }
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use clawde_core::types::{Message, MessageContent};
    use serde_json::json;

    fn search_history(query: &str, result: &str) -> Vec<Message> {
        vec![
            Message::user("list the lint status"),
            Message {
                role: Role::Assistant,
                content: MessageContent::Blocks(vec![ContentBlock::ToolUse {
                    id: "tu-1".to_string(),
                    name: "ToolSearch".to_string(),
                    input: json!({ "query": query }),
                    thought_signature: None,
                }]),
                uuid: None,
                cost: None,
                snapshot_patch: None,
                turn_meta: None,
            },
            Message::user_blocks(vec![ContentBlock::ToolResult {
                tool_use_id: "tu-1".to_string(),
                content: ToolResultContent::Text(result.to_string()),
                is_error: None,
            }]),
        ]
    }

    #[test]
    fn tool_search_results_activate_known_tools_only() {
        let tools = clawde_tools::all_tools();
        let known: HashSet<String> = tools.iter().map(|tool| tool.name().to_string()).collect();
        let messages = search_history(
            "select:RunLints,NotATool",
            "RunLints: run linters\nUnknown: nothing",
        );
        let found = discovered_tool_names(&messages, &known);
        assert!(found.contains("RunLints"));
        assert!(!found.contains("Unknown"));
    }

    #[test]
    fn first_request_advertises_core_only_until_discovery() {
        let tools = clawde_tools::all_tools();
        let messages = vec![Message::user("fix the bug")];
        let names = advertised_tool_names(&tools, &messages, true);
        assert!(names.contains("Bash"));
        assert!(names.contains("Read"));
        assert!(names.contains("ToolSearch"));
        assert!(!names.contains("RunLints"));

        let messages = search_history("select:RunLints", "RunLints: run linters");
        let names = advertised_tool_names(&tools, &messages, true);
        assert!(names.contains("RunLints"));

        let names = advertised_tool_names(&tools, &messages, false);
        assert!(names.contains("RunLints"));
    }
}
