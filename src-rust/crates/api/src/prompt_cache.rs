// Prompt-cache boundary handling for provider system prompts.
//
// The core prompt builder marks the cacheable prefix with
// `SYSTEM_PROMPT_DYNAMIC_BOUNDARY`. Anthropic-style providers split on the
// marker to attach ephemeral `cache_control`; every other provider strips the
// marker so it never reaches the wire.
//
// Adapted from OpenCodeRust crates/opencode-provider/src/transform.rs
// (`apply_caching`; https://github.com/ChrisFeldmeier/OpenCodeRust,
//  commit 618c4b920c52af19231ce93ec5259afc2f40185a, MIT; see NOTICE).

use crate::types::{CacheControl, SystemBlock, SystemPrompt};
use clawde_core::system_prompt::{split_system_prompt, SYSTEM_PROMPT_DYNAMIC_BOUNDARY};

/// Build an Anthropic system prompt from a plain string.
///
/// When the dynamic-boundary marker is present, the cacheable prefix becomes a
/// text block with `cache_control: ephemeral` and the dynamic suffix follows as
/// a plain text block. A prompt without a marker stays a plain `Text` value.
pub fn anthropic_system_prompt(prompt: &str) -> SystemPrompt {
    let Some((cached, dynamic)) = split_system_prompt(prompt) else {
        return SystemPrompt::Text(prompt.to_string());
    };
    let mut blocks = Vec::new();
    if !cached.is_empty() {
        blocks.push(SystemBlock {
            block_type: "text".to_string(),
            text: cached.to_string(),
            cache_control: Some(CacheControl::ephemeral()),
        });
    }
    if !dynamic.is_empty() {
        blocks.push(SystemBlock {
            block_type: "text".to_string(),
            text: dynamic.to_string(),
            cache_control: None,
        });
    }
    if blocks.is_empty() {
        SystemPrompt::Text(String::new())
    } else {
        SystemPrompt::Blocks(blocks)
    }
}

/// Adapt an existing system prompt for Anthropic-style providers.
///
/// Plain text is split on the boundary; structured blocks are preserved unless
/// a block still carries the marker, in which case the text is re-split.
pub fn anthropic_system_prompt_for(prompt: &SystemPrompt) -> SystemPrompt {
    match prompt {
        SystemPrompt::Text(text) => anthropic_system_prompt(text),
        SystemPrompt::Blocks(blocks) => {
            if blocks
                .iter()
                .any(|block| block.text.contains(SYSTEM_PROMPT_DYNAMIC_BOUNDARY))
            {
                let joined = blocks
                    .iter()
                    .map(|block| block.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                anthropic_system_prompt(&joined)
            } else {
                SystemPrompt::Blocks(blocks.clone())
            }
        }
    }
}

/// Flatten a system prompt to plain text with the boundary marker stripped.
pub fn system_prompt_text(prompt: &SystemPrompt) -> String {
    let raw = match prompt {
        SystemPrompt::Text(text) => text.clone(),
        SystemPrompt::Blocks(blocks) => blocks
            .iter()
            .map(|block| block.text.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    };
    clawde_core::system_prompt::strip_system_prompt_boundary(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOUNDARY: &str = clawde_core::system_prompt::SYSTEM_PROMPT_DYNAMIC_BOUNDARY;

    #[test]
    fn anthropic_prompt_splits_prefix_with_cache_control() {
        let prompt = format!("cached prefix\n\n{BOUNDARY}\ndynamic suffix");
        match anthropic_system_prompt(&prompt) {
            SystemPrompt::Blocks(blocks) => {
                assert_eq!(blocks.len(), 2);
                assert_eq!(blocks[0].text, "cached prefix");
                assert!(blocks[0]
                    .cache_control
                    .as_ref()
                    .is_some_and(|c| c.control_type == "ephemeral"));
                assert_eq!(blocks[1].text, "dynamic suffix");
                assert!(blocks[1].cache_control.is_none());
                let value = serde_json::to_value(SystemPrompt::Blocks(blocks)).unwrap();
                let arr = value.as_array().expect("blocks serialize as an array");
                assert_eq!(arr[0]["cache_control"]["type"], "ephemeral");
                assert!(arr[1].get("cache_control").is_none());
                assert!(!value.to_string().contains(BOUNDARY));
            }
            other => panic!("expected blocks, got {other:?}"),
        }
    }

    #[test]
    fn anthropic_prompt_without_marker_stays_text() {
        match anthropic_system_prompt("plain prompt") {
            SystemPrompt::Text(text) => assert_eq!(text, "plain prompt"),
            other => panic!("expected text, got {other:?}"),
        }
    }

    #[test]
    fn plain_text_strips_marker_and_keeps_both_sections() {
        let prompt = format!("cached prefix\n\n{BOUNDARY}\ndynamic suffix");
        let text = system_prompt_text(&SystemPrompt::Text(prompt));
        assert_eq!(text, "cached prefix\n\ndynamic suffix");
        assert!(!text.contains(BOUNDARY));

        let blocks = SystemPrompt::Blocks(vec![SystemBlock {
            block_type: "text".to_string(),
            text: format!("cached\n{BOUNDARY}\ndynamic"),
            cache_control: None,
        }]);
        let text = system_prompt_text(&blocks);
        assert_eq!(text, "cached\n\ndynamic");
        assert!(!text.contains(BOUNDARY));
    }

    #[test]
    fn anthropic_for_blocks_preserves_existing_blocks_without_marker() {
        let blocks = SystemPrompt::Blocks(vec![SystemBlock {
            block_type: "text".to_string(),
            text: "hello".to_string(),
            cache_control: None,
        }]);
        match anthropic_system_prompt_for(&blocks) {
            SystemPrompt::Blocks(out) => assert_eq!(out[0].text, "hello"),
            other => panic!("expected blocks, got {other:?}"),
        }
    }
}
