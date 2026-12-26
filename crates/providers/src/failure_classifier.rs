use std::collections::HashMap;

use t3_core::types::ProviderId;

pub(crate) const TOOL_FAILURE_LOOP_ERROR_CODE: &str = "tool_failure_loop";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FailureClass {
    UsageLimit,
    Capacity,
    Auth,
    ProviderError,
    HarnessError,
    ToolFailureLoop,
    Transient,
    Unknown,
}

impl FailureClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UsageLimit => "usage_limit",
            Self::Capacity => "capacity",
            Self::Auth => "auth",
            Self::ProviderError => "provider_error",
            Self::HarnessError => "harness_error",
            Self::ToolFailureLoop => "tool_failure_loop",
            Self::Transient => "transient",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClassHoldRule {
    pub allowed_fails: u32,
    pub window_secs: u64,
    pub hold_secs: u64,
}

#[derive(Debug, Clone, Default)]
pub struct HoldPolicy {
    pub overrides: HashMap<FailureClass, ClassHoldRule>,
}

impl HoldPolicy {
    pub fn resolve(&self, class: FailureClass) -> ClassHoldRule {
        if let Some(rule) = self.overrides.get(&class) {
            return *rule;
        }
        let (allowed_fails, window_secs, hold_secs) = match class {
            FailureClass::Auth => (1, 0, 600),
            FailureClass::UsageLimit => (1, 0, 1800),
            FailureClass::Capacity => (3, 300, 120),
            FailureClass::ProviderError
            | FailureClass::HarnessError
            | FailureClass::ToolFailureLoop
            | FailureClass::Transient
            | FailureClass::Unknown => (5, 300, 60),
        };
        ClassHoldRule {
            allowed_fails,
            window_secs,
            hold_secs,
        }
    }
}

/// Unified failure classifier for provider CLI streams, rate limits, and harness errors.
pub struct FailureClassifier;

impl FailureClassifier {
    /// Classifies an error emitted by a provider's CLI event stream.
    pub fn classify_provider_failure(
        provider: ProviderId,
        message: &str,
        error_code: Option<&str>,
    ) -> FailureClass {
        if error_code == Some(TOOL_FAILURE_LOOP_ERROR_CODE) {
            return FailureClass::ToolFailureLoop;
        }
        match error_code {
            Some("gemini_web_login_required") => return FailureClass::Auth,
            Some("gemini_web_usage_limit") => return FailureClass::UsageLimit,
            Some("gemini_web_browser_prompt" | "gemini_web_still_responding") => {
                return FailureClass::ProviderError;
            }
            Some("gemini_web_dom_changed" | "gemini_web_browser_unavailable") => {
                return FailureClass::HarnessError;
            }
            _ => {}
        }
        let normalized = format!(
            "{} {}",
            normalize(error_code.unwrap_or_default()),
            normalize(message)
        );
        if is_usage_limit(&normalized, provider.clone()) {
            FailureClass::UsageLimit
        } else if is_auth_failure(&normalized) {
            FailureClass::Auth
        } else if is_capacity_failure(&normalized, provider) {
            FailureClass::Capacity
        } else {
            FailureClass::ProviderError
        }
    }

    /// A normalized rate-limit event is transient capacity unless its message signals account quota.
    pub fn classify_rate_limit(
        provider: ProviderId,
        message: &str,
        error_code: Option<&str>,
    ) -> FailureClass {
        match Self::classify_provider_failure(provider, message, error_code) {
            class @ (FailureClass::UsageLimit | FailureClass::Auth) => class,
            _ => FailureClass::Capacity,
        }
    }

    /// Classifies driver/runtime failures that did not arrive as provider error events.
    pub fn classify_harness_failure(
        provider: ProviderId,
        message: &str,
        error_code: Option<&str>,
    ) -> FailureClass {
        match Self::classify_provider_failure(provider, message, error_code) {
            class @ (FailureClass::Auth | FailureClass::UsageLimit | FailureClass::Capacity) => {
                class
            }
            _ => FailureClass::HarnessError,
        }
    }

    pub fn format_run_error(class: FailureClass, message: &str, reset_at: Option<&str>) -> String {
        let mut formatted = format!("{}: {message}", class.as_str());
        if let Some(reset_at) = reset_at.filter(|reset_at| !reset_at.trim().is_empty()) {
            formatted.push_str(" (reset_at: ");
            formatted.push_str(reset_at);
            formatted.push(')');
        }
        formatted
    }

    pub fn format_worker_error(
        class: FailureClass,
        provider: ProviderId,
        model: &str,
        reset_at: Option<&str>,
        message: &str,
    ) -> String {
        format!(
            "{}: provider={} model={} reset_at={}; re-run on another provider. {}",
            class.as_str(),
            provider.as_str(),
            model,
            reset_at
                .filter(|value| !value.trim().is_empty())
                .unwrap_or("unknown"),
            message
        )
    }

    pub fn format_delegated_error(provider: ProviderId, model: &str, run_error: &str) -> String {
        let (class, provider_message) = [
            FailureClass::UsageLimit,
            FailureClass::Capacity,
            FailureClass::Auth,
            FailureClass::ProviderError,
            FailureClass::HarnessError,
            FailureClass::ToolFailureLoop,
        ]
        .into_iter()
        .find_map(|class| {
            run_error
                .strip_prefix(&format!("{}: ", class.as_str()))
                .map(|message| (class, message))
        })
        .unwrap_or_else(|| {
            (
                Self::classify_provider_failure(provider.clone(), run_error, None),
                run_error,
            )
        });
        let (message, reset_at) = provider_message
            .strip_suffix(')')
            .and_then(|message| message.rsplit_once(" (reset_at: "))
            .map_or((provider_message, None), |(message, reset_at)| {
                (message, Some(reset_at))
            });
        Self::format_worker_error(class, provider, model, reset_at, message)
    }
}

pub fn classify_provider_failure(
    provider: ProviderId,
    message: &str,
    error_code: Option<&str>,
) -> FailureClass {
    FailureClassifier::classify_provider_failure(provider, message, error_code)
}

pub fn classify_rate_limit(
    provider: ProviderId,
    message: &str,
    error_code: Option<&str>,
) -> FailureClass {
    FailureClassifier::classify_rate_limit(provider, message, error_code)
}

pub fn classify_harness_failure(
    provider: ProviderId,
    message: &str,
    error_code: Option<&str>,
) -> FailureClass {
    FailureClassifier::classify_harness_failure(provider, message, error_code)
}

pub fn format_run_error(class: FailureClass, message: &str, reset_at: Option<&str>) -> String {
    FailureClassifier::format_run_error(class, message, reset_at)
}

pub fn format_worker_error(
    class: FailureClass,
    provider: ProviderId,
    model: &str,
    reset_at: Option<&str>,
    message: &str,
) -> String {
    FailureClassifier::format_worker_error(class, provider, model, reset_at, message)
}

pub fn format_delegated_error(provider: ProviderId, model: &str, run_error: &str) -> String {
    FailureClassifier::format_delegated_error(provider, model, run_error)
}

fn normalize(message: &str) -> String {
    message
        .to_ascii_lowercase()
        .replace(['_', '-'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_usage_limit(message: &str, provider: ProviderId) -> bool {
    let lower_camel_usage_limit =
        provider == ProviderId::Codex && message.contains("usagelimitexceeded");
    lower_camel_usage_limit
        || [
            "usage limit",
            "weekly",
            "individual quota",
            "quota reached",
            "quota exceeded",
            "weekly quota",
            "monthly quota",
            "hit your limit",
            "exceeded your plan",
            "out of quota",
        ]
        .iter()
        .any(|needle| message.contains(needle))
        || (message.contains("quota") && !message.contains("quota available"))
}

fn is_auth_failure(message: &str) -> bool {
    [
        "authentication",
        "auth error",
        "autherror",
        "unauthorized",
        "unauthenticated",
        "invalid api key",
        "invalidapikey",
        "api key",
        "apikey",
        "credential",
        "api key is invalid",
        "not authenticated",
        "not logged in",
        "login required",
        "token expired",
        "expired token",
        "access token expired",
        "forbidden",
        "permission denied",
        "access denied",
    ]
    .iter()
    .any(|needle| message.contains(needle))
        || has_number(message, &["401", "403"])
}

/// Matches a whole number, so that "port 4030" or "429ms" is not read as an HTTP status.
fn has_number(message: &str, numbers: &[&str]) -> bool {
    message
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| numbers.contains(&word))
}

fn is_capacity_failure(message: &str, provider: ProviderId) -> bool {
    (provider == ProviderId::Claude && message.contains("api error 429"))
        || has_number(message, &["429"])
        || [
            "rate limit",
            "too many requests",
            "resource exhausted",
            "overloaded",
            "at capacity",
            "capacity exceeded",
            "temporarily unavailable",
        ]
        .iter()
        .any(|needle| message.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_inside_longer_words_are_not_http_statuses() {
        for message in [
            "listening on port 4030",
            "took 429ms",
            "request 14010 failed",
        ] {
            assert!(!is_auth_failure(message), "{message}");
            assert!(
                !is_capacity_failure(message, ProviderId::Codex),
                "{message}"
            );
        }
        assert!(is_auth_failure("http 401: no"));
        assert!(is_auth_failure("error (403)"));
        assert!(is_capacity_failure("status=429", ProviderId::Codex));
    }

    #[test]
    fn hold_policy_uses_class_defaults_and_prefers_explicit_overrides() {
        let mut policy = HoldPolicy::default();
        for (class, allowed_fails, window_secs, hold_secs) in [
            (FailureClass::Auth, 1, 0, 600),
            (FailureClass::UsageLimit, 1, 0, 1800),
            (FailureClass::Capacity, 3, 300, 120),
            (FailureClass::Transient, 5, 300, 60),
            (FailureClass::Unknown, 5, 300, 60),
            (FailureClass::ProviderError, 5, 300, 60),
            (FailureClass::HarnessError, 5, 300, 60),
            (FailureClass::ToolFailureLoop, 5, 300, 60),
        ] {
            assert_eq!(
                policy.resolve(class),
                ClassHoldRule {
                    allowed_fails,
                    window_secs,
                    hold_secs,
                }
            );
        }
        let override_rule = ClassHoldRule {
            allowed_fails: 2,
            window_secs: 40,
            hold_secs: 10,
        };
        policy
            .overrides
            .insert(FailureClass::Capacity, override_rule);
        assert_eq!(policy.resolve(FailureClass::Capacity), override_rule);
        assert_eq!(policy.resolve(FailureClass::Auth).hold_secs, 600);
    }

    #[test]
    fn failure_classifier_covers_all_classes_and_formatting() {
        assert_eq!(
            FailureClassifier::classify_provider_failure(
                ProviderId::Claude,
                "repeated tool failure",
                Some(TOOL_FAILURE_LOOP_ERROR_CODE)
            ),
            FailureClass::ToolFailureLoop
        );
        assert_eq!(
            FailureClassifier::classify_rate_limit(
                ProviderId::Claude,
                "API Error 429 at capacity",
                Some("api_error_429")
            ),
            FailureClass::Capacity
        );
        assert_eq!(
            FailureClassifier::classify_rate_limit(
                ProviderId::Codex,
                "request failed",
                Some("usageLimitExceeded")
            ),
            FailureClass::UsageLimit
        );
        assert_eq!(
            FailureClassifier::classify_provider_failure(
                ProviderId::Claude,
                "invalid_api_key",
                None
            ),
            FailureClass::Auth
        );
        assert_eq!(
            FailureClassifier::classify_harness_failure(
                ProviderId::OpenCode,
                "unexpected EOF",
                None
            ),
            FailureClass::HarnessError
        );
        assert_eq!(
            FailureClassifier::classify_provider_failure(
                ProviderId::Codex,
                "unsupported model",
                None
            ),
            FailureClass::ProviderError
        );
        let run_err = FailureClassifier::format_run_error(
            FailureClass::UsageLimit,
            "Individual quota reached",
            Some("2026-11-27T03:00:00Z"),
        );
        assert_eq!(
            run_err,
            "usage_limit: Individual quota reached (reset_at: 2026-11-27T03:00:00Z)"
        );
        let delegated =
            FailureClassifier::format_delegated_error(ProviderId::Codex, "gpt-5", &run_err);
        assert!(delegated.contains("usage_limit: provider=codex model=gpt-5"));
        assert!(delegated.contains("reset_at=2026-11-27T03:00:00Z"));

        assert_eq!(
            FailureClassifier::classify_provider_failure(
                ProviderId::GeminiWeb,
                "login required",
                Some("gemini_web_login_required")
            ),
            FailureClass::Auth
        );
        assert_eq!(
            FailureClassifier::classify_provider_failure(
                ProviderId::GeminiWeb,
                "limit reached",
                Some("gemini_web_usage_limit")
            ),
            FailureClass::UsageLimit
        );
        assert_eq!(
            FailureClassifier::classify_provider_failure(
                ProviderId::GeminiWeb,
                "notification prompt",
                Some("gemini_web_browser_prompt")
            ),
            FailureClass::ProviderError
        );
        assert_eq!(
            FailureClassifier::classify_provider_failure(
                ProviderId::GeminiWeb,
                "dom changed",
                Some("gemini_web_dom_changed")
            ),
            FailureClass::HarnessError
        );
    }
}
