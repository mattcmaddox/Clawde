// Per-model sampling defaults.
//
// Adapted from OpenCodeRust crates/opencode-provider/src/transform.rs
// (`temperature_for_model`, `top_p_for_model`, `top_k_for_model`;
// https://github.com/ChrisFeldmeier/OpenCodeRust,
//  commit 618c4b920c52af19231ce93ec5259afc2f40185a, MIT; see NOTICE).

use crate::provider_types::ProviderRequest;

/// Sampling defaults for one model family.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ModelSampling {
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub top_k: Option<u32>,
}

/// Sampling defaults selected by model id.
///
/// Explicit request values always win; this table only supplies defaults for
/// models whose provider docs or donor tables name a specific value.
pub fn sampling_for_model(model_id: &str) -> ModelSampling {
    let id = model_id.to_lowercase();

    let temperature = if id.contains("qwen") {
        Some(0.55)
    } else if id.contains("claude") {
        None
    } else if id.contains("gemini")
        || id.contains("glm-4.6")
        || id.contains("glm-4.7")
        || id.contains("minimax-m2")
    {
        Some(1.0)
    } else if id.contains("kimi-k2") {
        if id.contains("thinking") || id.contains("k2.") || id.contains("k2p") {
            Some(1.0)
        } else {
            Some(0.6)
        }
    } else {
        None
    };

    let top_p = if id.contains("qwen") {
        Some(1.0)
    } else if id.contains("minimax-m2")
        || id.contains("kimi-k2.5")
        || id.contains("kimi-k2p5")
        || id.contains("gemini")
    {
        Some(0.95)
    } else {
        None
    };

    let top_k = if id.contains("minimax-m2") {
        if id.contains("m2.1") {
            Some(40)
        } else {
            Some(20)
        }
    } else if id.contains("gemini") {
        Some(64)
    } else {
        None
    };

    ModelSampling {
        temperature,
        top_p,
        top_k,
    }
}

/// Fill unset sampling fields from the model table, preserving explicit
/// request values.
pub fn apply_default_sampling(request: &mut ProviderRequest) {
    let sampling = sampling_for_model(&request.model);
    if request.temperature.is_none() {
        request.temperature = sampling.temperature;
    }
    if request.top_p.is_none() {
        request.top_p = sampling.top_p;
    }
    if request.top_k.is_none() {
        request.top_k = sampling.top_k;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qwen_sampling_matches_table() {
        let sampling = sampling_for_model("qwen/qwen3-coder");
        assert_eq!(sampling.temperature, Some(0.55));
        assert_eq!(sampling.top_p, Some(1.0));
        assert_eq!(sampling.top_k, None);
    }

    #[test]
    fn claude_and_plain_models_keep_no_defaults() {
        assert_eq!(
            sampling_for_model("claude-sonnet-4-6"),
            ModelSampling::default()
        );
        assert_eq!(sampling_for_model("gpt-4o"), ModelSampling::default());
    }

    #[test]
    fn gemini_sampling_matches_table() {
        let sampling = sampling_for_model("google/gemini-3.5-flash-lite");
        assert_eq!(sampling.temperature, Some(1.0));
        assert_eq!(sampling.top_p, Some(0.95));
        assert_eq!(sampling.top_k, Some(64));
    }

    #[test]
    fn minimax_and_kimi_variants_match_table() {
        let minimax = sampling_for_model("minimax/MiniMax-M2");
        assert_eq!(minimax.temperature, Some(1.0));
        assert_eq!(minimax.top_p, Some(0.95));
        assert_eq!(minimax.top_k, Some(20));

        let minimax21 = sampling_for_model("minimax/MiniMax-M2.1");
        assert_eq!(minimax21.top_k, Some(40));

        let kimi = sampling_for_model("moonshot/kimi-k2");
        assert_eq!(kimi.temperature, Some(0.6));
        let kimi_thinking = sampling_for_model("moonshot/kimi-k2-thinking");
        assert_eq!(kimi_thinking.temperature, Some(1.0));
        let kimi_25 = sampling_for_model("moonshot/kimi-k2.5");
        assert_eq!(kimi_25.top_p, Some(0.95));

        assert_eq!(sampling_for_model("zai/glm-4.6").temperature, Some(1.0));
    }

    #[test]
    fn apply_default_sampling_preserves_explicit_values() {
        let mut request = ProviderRequest {
            model: "gemini-2.5-flash".to_string(),
            messages: vec![],
            system_prompt: None,
            tools: vec![],
            max_tokens: 128,
            temperature: Some(0.2),
            top_p: None,
            top_k: Some(5),
            stop_sequences: vec![],
            thinking: None,
            effort_level: None,
            provider_options: serde_json::json!({}),
            strict_route: false,
            routing_hints: Default::default(),
        };
        apply_default_sampling(&mut request);
        assert_eq!(request.temperature, Some(0.2));
        assert_eq!(request.top_p, Some(0.95));
        assert_eq!(request.top_k, Some(5));
    }
}
