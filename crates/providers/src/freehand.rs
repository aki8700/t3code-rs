use t3_core::types::{HarnessKind, HarnessPolicy, ProviderId};

const FRONTIER_TOKENS: &[&str] = &["opus", "astra", "neon", "carbon"];

const EXCLUDED_TOKENS: &[&str] = &[
    "mini", "flash", "nano", "lite", "haiku", "sonnet", "luna", "sol", "terra", "hydrogen", "argon",
];

/// Classifies whether `(provider, model)` qualifies as a frontier model for Freehand execution.
///
/// `Mock`, `GeminiApp`, and unknown providers always return `false`.
/// Any model name containing an excluded tier token (`mini`, `flash`, `nano`, `lite`, `haiku`,
/// `sonnet`, `luna`, `sol`, `terra`, `hydrogen`, `argon`) returns `false` even if a frontier
/// token also appears.
pub fn is_frontier_model(provider: &ProviderId, model: &str) -> bool {
    if matches!(
        provider,
        ProviderId::Mock | ProviderId::GeminiApp | ProviderId::GeminiWeb | ProviderId::Unknown(_)
    ) {
        return false;
    }
    let normalized = model.to_ascii_lowercase();
    if EXCLUDED_TOKENS
        .iter()
        .any(|token| normalized.contains(token))
    {
        return false;
    }
    FRONTIER_TOKENS
        .iter()
        .any(|token| normalized.contains(token))
}

/// Resolves the effective [`HarnessKind`] for a turn given the configured [`HarnessPolicy`].
pub fn resolve_harness(policy: HarnessPolicy, provider: &ProviderId, model: &str) -> HarnessKind {
    match policy {
        HarnessPolicy::Freehand => HarnessKind::Freehand,
        HarnessPolicy::Standard => HarnessKind::Standard,
        HarnessPolicy::Auto => {
            if is_frontier_model(provider, model) {
                HarnessKind::Freehand
            } else {
                HarnessKind::Standard
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_frontier_and_non_frontier_models() {
        for (provider, model) in [
            (ProviderId::Claude, "claude-opus-4-6"),
            (ProviderId::Claude, "Claude-OPUS-5"),
            (ProviderId::Codex, "gpt-6-astra"),
            (ProviderId::OpenCode, "vendor/neon-pro"),
            (ProviderId::OpenCode, "vendor/carbon-2"),
        ] {
            assert!(
                is_frontier_model(&provider, model),
                "expected frontier for {provider:?} / {model}"
            );
        }

        for (provider, model) in [
            (ProviderId::Claude, "claude-sonnet-5-5"),
            (ProviderId::Claude, "claude-haiku-5-5"),
            (ProviderId::Codex, "gpt-6-luna"),
            (ProviderId::Codex, "gpt-6.2-sol"),
            (ProviderId::Codex, "gpt-6-terra"),
            (ProviderId::Codex, "gpt-5-mini"),
            (ProviderId::Codex, "gpt-5-nano"),
            (ProviderId::OpenCode, "opencode/deepseek-v4.1-flash-free"),
            (ProviderId::OpenCode, "vendor/model-lite"),
            (ProviderId::OpenCode, "vendor/hydrogen-1"),
            (ProviderId::OpenCode, "vendor/argon-1"),
            (ProviderId::Claude, "claude-opus-mini"),
            (ProviderId::Codex, "gpt-6-astra-lite"),
            (ProviderId::Mock, "claude-opus-4-6"),
            (ProviderId::GeminiApp, "neon"),
            (ProviderId::GeminiApp, "carbon"),
            (ProviderId::Unknown("custom".into()), "claude-opus-4-6"),
        ] {
            assert!(
                !is_frontier_model(&provider, model),
                "expected non-frontier for {provider:?} / {model}"
            );
        }
    }

    #[test]
    fn resolve_harness_respects_auto_freehand_and_standard_policies() {
        assert_eq!(
            resolve_harness(HarnessPolicy::Auto, &ProviderId::Claude, "claude-opus-4-6"),
            HarnessKind::Freehand
        );
        assert_eq!(
            resolve_harness(
                HarnessPolicy::Auto,
                &ProviderId::Claude,
                "claude-sonnet-5-5"
            ),
            HarnessKind::Standard
        );
        assert_eq!(
            resolve_harness(HarnessPolicy::Auto, &ProviderId::Mock, "claude-opus-4-6"),
            HarnessKind::Standard
        );
        assert_eq!(
            resolve_harness(
                HarnessPolicy::Freehand,
                &ProviderId::Claude,
                "claude-haiku-5-5"
            ),
            HarnessKind::Freehand
        );
        assert_eq!(
            resolve_harness(
                HarnessPolicy::Standard,
                &ProviderId::Claude,
                "claude-opus-4-6"
            ),
            HarnessKind::Standard
        );
    }
}
