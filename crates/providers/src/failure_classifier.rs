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
        let normalized_code = normalize(error_code.unwrap_or_default());
        let normalized_message = normalize(message);
        let normalized = if normalized_code.is_empty() {
            normalized_message.clone()
        } else if normalized_message.is_empty() {
            normalized_code.clone()
        } else {
            format!("{normalized_code} {normalized_message}")
        };
        if is_usage_limit(&normalized, provider.clone()) {
            FailureClass::UsageLimit
        } else if is_auth_failure(&normalized_code, &normalized_message, &normalized) {
            FailureClass::Auth
        } else if is_capacity_failure(&normalized_code, &normalized_message, &normalized, provider)
        {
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
        let normalized = normalize(message);
        if is_local_os_error(&normalized) {
            return FailureClass::HarnessError;
        }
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

fn is_local_os_error(message: &str) -> bool {
    [
        "(os error ",
        "disk quota",
        "filesystem quota",
        "file system quota",
        "edquot",
        "eacces",
        "eperm",
        "enoent",
        "no such file or directory",
        "could not start ",
        "failed to spawn ",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

fn contains_word(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut offset = 0;
    while let Some(pos) = haystack[offset..].find(needle) {
        let start = offset + pos;
        let end = start + needle.len();
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        offset = end;
    }
    false
}

fn has_http_status(normalized_code: &str, normalized_message: &str, status: &str) -> bool {
    if contains_word(normalized_code, status) {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "http",
        "http/1.0",
        "http/1.1",
        "http/2",
        "status",
        "status:",
        "status code",
        "status code:",
        "statuscode",
        "statuscode:",
        "api error",
        "apierror",
        "http error",
        "error",
        "error:",
        "response",
        "returned",
    ];
    PREFIXES
        .iter()
        .any(|prefix| contains_word(normalized_message, &format!("{prefix} {status}")))
}

fn is_usage_limit(message: &str, provider: ProviderId) -> bool {
    if is_local_os_error(message) {
        return false;
    }
    let lower_camel_usage_limit =
        provider == ProviderId::Codex && message.contains("usagelimitexceeded");
    lower_camel_usage_limit
        || [
            "usage limit",
            "weekly limit",
            "weekly usage",
            "weekly quota",
            "monthly limit",
            "monthly quota",
            "daily limit",
            "daily quota",
            "individual quota",
            "account quota",
            "api quota",
            "token quota",
            "plan quota",
            "quota reached",
            "quota exceeded",
            "quota exhausted",
            "quota limit",
            "hit your limit",
            "exceeded your plan",
            "out of quota",
            "insufficient quota",
        ]
        .iter()
        .any(|needle| message.contains(needle))
}

fn is_auth_failure(normalized_code: &str, normalized_message: &str, message: &str) -> bool {
    if is_local_os_error(message) {
        return false;
    }
    has_http_status(normalized_code, normalized_message, "401")
        || has_http_status(normalized_code, normalized_message, "403")
        || [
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
}

fn is_capacity_failure(
    normalized_code: &str,
    normalized_message: &str,
    message: &str,
    provider: ProviderId,
) -> bool {
    (provider == ProviderId::Claude && message.contains("api error 429"))
        || has_http_status(normalized_code, normalized_message, "429")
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

    #[test]
    fn failure_classifier_avoids_false_positives_on_local_os_errors_and_bare_numbers() {
        for message in [
            "CLI process: Permission denied (os error 13)",
            "Disk quota exceeded",
            "Disk quota exceeded (os error 122)",
            "failed to connect to 127.0.0.1:4030",
            "child process pid 14290 terminated",
            "failed to read weekly_report.md",
            "failed to bind local port 403",
            "parse error on line 401",
            "exit status 1429",
        ] {
            assert_eq!(
                FailureClassifier::classify_harness_failure(ProviderId::Claude, message, None),
                FailureClass::HarnessError,
                "{message}"
            );
        }

        assert_eq!(
            FailureClassifier::classify_provider_failure(
                ProviderId::Claude,
                "HTTP 401 Unauthorized",
                None
            ),
            FailureClass::Auth
        );
        assert_eq!(
            FailureClassifier::classify_provider_failure(
                ProviderId::Claude,
                "request failed with status 403",
                None
            ),
            FailureClass::Auth
        );
        assert_eq!(
            FailureClassifier::classify_provider_failure(
                ProviderId::Codex,
                "HTTP/1.1 429 retry later",
                None
            ),
            FailureClass::Capacity
        );
        assert_eq!(
            FailureClassifier::classify_provider_failure(
                ProviderId::Codex,
                "Weekly usage limit reached",
                None
            ),
            FailureClass::UsageLimit
        );
    }
}
