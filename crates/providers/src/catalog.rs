use t3_core::types::{ModelSpec, ModelTier, ProviderId};

pub(crate) fn default_models(provider: ProviderId) -> Vec<ModelSpec> {
    use ModelTier::*;
    use ProviderId::*;

    let entries: &[(&str, ModelTier)] = match provider {
        Claude => &[
            ("claude-opus-5-5", Tier3Arch),
            ("claude-sonnet-5-5", Tier2Review),
            ("claude-haiku-5-5", Tier1Fast),
        ],
        Codex => &[
            ("gpt-6-luna", Tier1Fast),
            ("gpt-6.2-sol", Tier2Review),
            ("gpt-6.1-terra", Tier2Review),
            ("gpt-6.2-astra", Tier3Arch),
        ],
        OpenCode => &[
            ("opencode/deepseek-v4.1-flash-free", Tier0FreeLocal),
            ("opencode/flint-40b-free", Tier0FreeLocal),
            ("opencode/beam-free", Tier0FreeLocal),
            ("local/gemma4-31b", Tier0FreeLocal),
            ("win10-ds4p/ds4p-9b-heretic", Tier0FreeLocal),
            ("local-uncensored/uncensored-4b", Tier0FreeLocal),
        ],
        GeminiApp => &[
            ("hydrogen", Tier1Fast),
            ("argon", Tier2Review),
            ("neon", Tier3Arch),
        ],
        Antigravity => &[
            ("gemini-4-hydrogen-medium", Tier1Fast),
            ("gemini-4-carbon-medium", Tier2Review),
            ("gemini-4-neon-high", Tier3Arch),
            ("gemini-pro-orchestrator-neon", Tier3Arch),
        ],
        Mock => &[("mock-fast", Tier0FreeLocal)],
        _ => &[],
    };
    entries
        .iter()
        .map(|&(id, tier)| {
            let mut spec = model(provider.clone(), id, tier);
            if provider == Antigravity && id == "gemini-pro-orchestrator-neon" {
                spec.label = "Orchestrator (Neon)".into();
            }
            spec.is_free = tier == Tier0FreeLocal;
            spec.is_local = spec.is_free && !id.starts_with("opencode/");
            spec
        })
        .collect()
}

pub fn context_window_for(provider: ProviderId, model: &str) -> u64 {
    let lower = model.to_ascii_lowercase();
    match provider {
        ProviderId::Claude => {
            if lower.contains("haiku") {
                200_000
            } else {
                1_000_000
            }
        }
        ProviderId::Codex => {
            if lower.contains("astra")
                || lower.contains("sol")
                || lower.contains("terra")
                || lower.contains("luna")
                || lower.contains("gpt-5")
                || lower.contains("gpt-6")
            {
                400_000
            } else {
                200_000
            }
        }
        ProviderId::OpenCode => {
            if lower.contains("9b")
                || lower.contains("4b")
                || lower.contains("7b")
                || lower.contains("8b")
            {
                32_768
            } else {
                128_000
            }
        }
        ProviderId::GeminiApp => 0, // The app does not expose a context limit.
        ProviderId::Antigravity => 512_000,
        ProviderId::Mock => 200_000,
        _ => 0,
    }
}

fn model(provider: ProviderId, id: &str, tier: ModelTier) -> ModelSpec {
    let effort_levels: &[&str] = match provider {
        ProviderId::Claude => &["low", "medium", "high", "xhigh", "max"],
        ProviderId::Codex => &["low", "medium", "high", "xhigh"],
        ProviderId::OpenCode => &["low", "medium", "high", "max"],
        ProviderId::GeminiApp => &["low", "standard", "high", "app"],
        ProviderId::Antigravity => &[],
        ProviderId::Mock => &[],
        _ => &[],
    };
    ModelSpec {
        provider: provider.clone(),
        id: id.to_owned(),
        label: id.to_owned(),
        tier,
        effort_levels: effort_levels
            .iter()
            .map(|level| (*level).to_owned())
            .collect(),
        default_effort: None,
        is_local: false,
        is_free: false,
        context_window: context_window_for(provider, id),
    }
}
