use t3_core::types::ProviderId;

pub(crate) const TOOL_FAILURE_LOOP_ERROR_CODE: &str = "tool_failure_loop";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureClass {
    UsageLimit,
    Capacity,
    Auth,
    ProviderError,
    HarnessError,
    ToolFailureLoop,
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
        "http 401",
        "status 401",
        "401",
        "http 403",
        "status 403",
        "403",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

fn is_capacity_failure(message: &str, provider: ProviderId) -> bool {
    (provider == ProviderId::Claude && message.contains("api error 429"))
        || [
            "429",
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
    }
}
