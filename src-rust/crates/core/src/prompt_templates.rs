//! Model-family prompt templates.
//!
//! Six bucket templates selected by model id, rewritten for Clawde from the
//! donor prompt files in OpenCodeRust
//! `crates/opencode-session/src/prompt_templates/*`
//! (https://github.com/ChrisFeldmeier/OpenCodeRust,
//!  commit 618c4b920c52af19231ce93ec5259afc2f40185a, MIT; see NOTICE).
//! Donor branding and donor-specific runtime rules were removed.

/// A prompt-template family selected from a model id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptTemplate {
    /// Claude / Anthropic models.
    Claude,
    /// GPT-5 family (Responses-style models).
    Gpt5,
    /// Other GPT and o-series models.
    OpenAi,
    /// Gemini models.
    Gemini,
    /// Trinity models.
    Trinity,
    /// Default bucket for Qwen and unclassified models.
    General,
}

impl PromptTemplate {
    /// Select the template bucket for a model id.
    ///
    /// Matching follows the donor order: `gpt-5` before other `gpt-`/`o1`/`o3`
    /// models, then `gemini`, `claude`, `trinity`, and the general fallback.
    pub fn for_model(model_id: &str) -> Self {
        let id = model_id.to_lowercase();
        if id.contains("gpt-5") {
            Self::Gpt5
        } else if id.contains("gpt-") || id.contains("o1") || id.contains("o3") {
            Self::OpenAi
        } else if id.contains("gemini") {
            Self::Gemini
        } else if id.contains("claude") {
            Self::Claude
        } else if id.contains("trinity") {
            Self::Trinity
        } else {
            Self::General
        }
    }

    /// Family-specific operating guidance, stable for the whole session.
    pub fn text(self) -> &'static str {
        match self {
            Self::Claude => {
                "- Be direct and concise. State decisions and tradeoffs briefly.\n\
                 - Read a file before editing it, and prefer precise edits over rewrites.\n\
                 - Run independent tool calls together; give short progress updates.\n\
                 - Verify changed behavior with the smallest relevant check.\n\
                 - Ask before guessing when an ambiguity changes the result."
            }
            Self::Gpt5 => {
                "- Plan multi-step work before editing, then execute the plan in order.\n\
                 - Keep responses structured and short; separate facts from assumptions.\n\
                 - Use tools to inspect files, APIs, and command output instead of guessing.\n\
                 - Make small, verifiable changes and run the relevant check after each edit.\n\
                 - Do not claim a result you did not observe; name what remains unchecked."
            }
            Self::OpenAi => {
                "- Work autonomously until the task is solved; keep each tool call concrete.\n\
                 - Think through edge cases before editing, but keep replies concise.\n\
                 - Confirm facts with file reads, searches, and commands instead of memory.\n\
                 - Keep changes focused, then verify with the narrowest useful check.\n\
                 - Report what changed, what was checked, and what could not be verified."
            }
            Self::Gemini => {
                "- Keep an ordered plan for multi-step tasks and update it as work moves.\n\
                 - Use short headings and lists for complex findings; skip filler text.\n\
                 - Read referenced files before editing and use exact paths and symbols.\n\
                 - Prefer targeted edits over broad rewrites; run checks after changes.\n\
                 - Never invent paths, APIs, or outputs; confirm them with tools."
            }
            Self::Trinity => {
                "- Be concise and action-oriented: make the change, then verify it.\n\
                 - Inspect the workspace with tools instead of asking for facts you can find.\n\
                 - Follow existing repository patterns over new abstractions.\n\
                 - Keep edits minimal and explain only non-obvious decisions."
            }
            Self::General => {
                "- Follow repository conventions and read relevant files before editing.\n\
                 - Keep changes small and focused; use tools for facts instead of guessing.\n\
                 - Verify edits with the smallest relevant check and report what was unchecked.\n\
                 - Keep user-facing replies concise and direct."
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_buckets_in_donor_priority_order() {
        assert_eq!(
            PromptTemplate::for_model("openai/gpt-5-mini"),
            PromptTemplate::Gpt5
        );
        assert_eq!(PromptTemplate::for_model("gpt-4.1"), PromptTemplate::OpenAi);
        assert_eq!(PromptTemplate::for_model("o1-mini"), PromptTemplate::OpenAi);
        assert_eq!(
            PromptTemplate::for_model("google/gemini-2.5-flash"),
            PromptTemplate::Gemini
        );
        assert_eq!(
            PromptTemplate::for_model("claude-sonnet-4-6"),
            PromptTemplate::Claude
        );
        assert_eq!(
            PromptTemplate::for_model("trinity-mini"),
            PromptTemplate::Trinity
        );
        assert_eq!(
            PromptTemplate::for_model("qwen/qwen3-coder"),
            PromptTemplate::General
        );
        assert_eq!(
            PromptTemplate::for_model("unknown-model"),
            PromptTemplate::General
        );
    }

    #[test]
    fn every_bucket_has_nonempty_clawde_guidance() {
        for template in [
            PromptTemplate::Claude,
            PromptTemplate::Gpt5,
            PromptTemplate::OpenAi,
            PromptTemplate::Gemini,
            PromptTemplate::Trinity,
            PromptTemplate::General,
        ] {
            let text = template.text();
            assert!(!text.trim().is_empty());
            assert!(!text.to_lowercase().contains("opencode"));
            assert!(!text.to_lowercase().contains("ironcode"));
        }
    }
}
