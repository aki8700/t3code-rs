use t3_core::types::{ModelSpec, ModelTier, ProviderId};

struct AntigravityVariant {
    label: &'static str,
    base_model: Option<&'static str>,
    effort_levels: &'static [&'static str],
    default_effort: Option<&'static str>,
}

fn antigravity_variant(id: &str) -> Option<AntigravityVariant> {
    match id {
        "gemini-4-hydrogen-medium" => Some(AntigravityVariant {
            label: "Gemini 4 Hydrogen",
            base_model: Some("gemini-4-hydrogen"),
            effort_levels: &["low", "medium", "high", "xhigh"],
            default_effort: Some("medium"),
        }),
        "gemini-4-carbon-medium" => Some(AntigravityVariant {
            label: "Gemini 4 Carbon",
            base_model: Some("gemini-4-carbon"),
            effort_levels: &["low", "medium", "high"],
            default_effort: Some("medium"),
        }),
        "gemini-4-neon-high" => Some(AntigravityVariant {
            label: "Gemini 4 Neon",
            base_model: Some("gemini-4-neon"),
            effort_levels: &["low", "medium", "high", "xhigh"],
            default_effort: Some("high"),
        }),
        "gemini-pro-orchestrator-neon" => Some(AntigravityVariant {
            label: "Orchestrator (Neon)",
            base_model: None,
            effort_levels: &[],
            default_effort: None,
        }),
        ORCHESTRATOR_HYDROGEN => Some(AntigravityVariant {
            label: "Orchestrator (Neon · Hydrogen)",
            base_model: None,
            effort_levels: &[],
            default_effort: None,
        }),
        _ => None,
    }
}

/// agy has no Hydrogen orchestrator: this runs the Neon orchestrator with a Hydrogen executor.
pub(crate) const ORCHESTRATOR_HYDROGEN: &str = "gemini-pro-orchestrator-neon-hydrogen";
pub(crate) const ORCHESTRATOR_NEON: &str = "gemini-pro-orchestrator-neon";

pub(crate) fn antigravity_base_model(id: &str) -> Option<&'static str> {
    antigravity_variant(id).and_then(|variant| variant.base_model)
}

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
            (ORCHESTRATOR_HYDROGEN, Tier2Review),
        ],
        Mock => &[("mock-fast", Tier0FreeLocal)],
        _ => &[],
    };
    entries
        .iter()
        .map(|&(id, tier)| {
            let mut spec = model(provider.clone(), id, tier);
            if provider == Antigravity
                && let Some(variant) = antigravity_variant(id)
                && variant.base_model.is_none()
            {
                spec.label = variant.label.into();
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
            if has_size_token(&lower, "9b")
                || has_size_token(&lower, "4b")
                || has_size_token(&lower, "7b")
                || has_size_token(&lower, "8b")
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

fn has_size_token(haystack: &str, token: &str) -> bool {
    haystack.match_indices(token).any(|(start, _)| {
        let prev = haystack[..start].chars().next_back();
        let next = haystack[start + token.len()..].chars().next();
        let prev_ok = prev.is_none_or(|ch| !ch.is_ascii_digit());
        let next_ok = next.is_none_or(|ch| !ch.is_ascii_alphanumeric());
        prev_ok && next_ok
    })
}

fn model(provider: ProviderId, id: &str, tier: ModelTier) -> ModelSpec {
    let (effort_levels, default_effort, label): (&[&str], Option<&str>, &str) = match provider {
        ProviderId::Claude => (&["low", "medium", "high", "xhigh", "max"], None, id),
        ProviderId::Codex => (&["low", "medium", "high", "xhigh"], None, id),
        ProviderId::OpenCode => (&["low", "medium", "high", "max"], None, id),
        ProviderId::GeminiApp => (&["low", "standard", "high", "app"], None, id),
        ProviderId::Antigravity => antigravity_variant(id).map_or((&[], None, id), |variant| {
            (variant.effort_levels, variant.default_effort, variant.label)
        }),
        ProviderId::Mock => (&[], None, id),
        _ => (&[], None, id),
    };
    ModelSpec {
        provider: provider.clone(),
        id: id.to_owned(),
        label: label.to_owned(),
        tier,
        effort_levels: effort_levels
            .iter()
            .map(|level| (*level).to_owned())
            .collect(),
        default_effort: default_effort.map(str::to_owned),
        is_local: false,
        is_free: false,
        context_window: context_window_for(provider, id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_context_window_uses_token_boundaries_for_small_models() {
        for small in [
            "local-uncensored/uncensored-4b",
            "local/mistral-7b-instruct",
            "local/llama3-8b",
            "win10-ds4p/ds4p-9b-heretic",
            "4b",
        ] {
            assert_eq!(
                context_window_for(ProviderId::OpenCode, small),
                32_768,
                "{small}"
            );
        }
        for large in [
            "local/qwen2.5-14b",
            "local/mistral-24b",
            "local/gemma3-27b",
            "local/model-128b",
            "local/model-4bit",
            "opencode/flint-40b-free",
            "local/gemma4-31b",
        ] {
            assert_eq!(
                context_window_for(ProviderId::OpenCode, large),
                128_000,
                "{large}"
            );
        }
    }
}
