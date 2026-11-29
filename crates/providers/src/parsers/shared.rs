use super::UsageFields;
use serde_json::Value;
use t3_core::{
    protocol::StreamEvent,
    types::{ProviderId, TurnItemKind},
};

pub(super) fn kind(value: &Value) -> &str {
    string(value, "type").unwrap_or("")
}

pub(super) fn string<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value.get(field).and_then(Value::as_str)
}

pub(super) fn first_string<'a>(value: &'a Value, fields: &[&str]) -> Option<&'a str> {
    fields.iter().find_map(|field| string(value, field))
}

pub(super) fn chunk_text(value: &Value) -> Option<&str> {
    first_string(
        value,
        &["text", "thinking", "reasoning", "content", "delta"],
    )
    .or_else(|| first_string(&value["delta"], &["text", "thinking", "content"]))
}

pub(super) fn push_delta(out: &mut Vec<StreamEvent>, text: Option<&str>, reasoning: bool) -> bool {
    let Some(text) = text.filter(|text| !text.is_empty()) else {
        return false;
    };
    let text = text.to_owned();
    out.push(if reasoning {
        StreamEvent::ReasoningDelta { text }
    } else {
        StreamEvent::AssistantDelta { text }
    });
    true
}

pub(super) fn push_item(out: &mut Vec<StreamEvent>, kind: TurnItemKind, value: &Value) {
    out.push(StreamEvent::Item {
        kind,
        summary: first_string(value, &["name", "tool", "command", "title", "path"])
            .map(str::to_owned),
        payload: value.clone(),
    });
}

pub(super) fn token_counts(value: &Value) -> Option<(u64, u64)> {
    let input = ["input_tokens", "input", "inputTokens", "promptTokenCount"]
        .into_iter()
        .find_map(|key| value[key].as_u64());
    let output = [
        "output_tokens",
        "output",
        "outputTokens",
        "candidatesTokenCount",
    ]
    .into_iter()
    .find_map(|key| value[key].as_u64());
    (input.is_some() || output.is_some()).then_some((input.unwrap_or(0), output.unwrap_or(0)))
}

pub(super) fn count(value: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_u64))
}

pub(super) fn usage_fields(value: &Value) -> Option<UsageFields> {
    let (cache_read_tokens, cache_creation_tokens) = cache_counts(value);
    let reasoning_tokens = count(
        value,
        &[
            "reasoning_tokens",
            "reasoning_output_tokens",
            "thinking_tokens",
        ],
    )
    .or_else(|| {
        value
            .pointer("/output_tokens_details/thinking_tokens")
            .and_then(Value::as_u64)
    })
    .or_else(|| {
        value
            .pointer("/outputTokensDetails/thinkingTokens")
            .and_then(Value::as_u64)
    });
    let fields = UsageFields {
        input_tokens: count(
            value,
            &["input_tokens", "input", "inputTokens", "promptTokenCount"],
        ),
        cache_read_tokens,
        cache_creation_tokens,
        output_tokens: count(
            value,
            &[
                "output_tokens",
                "output",
                "outputTokens",
                "candidatesTokenCount",
            ],
        ),
        reasoning_tokens,
    };
    fields.has_any().then_some(fields)
}
pub(super) fn cache_counts(value: &Value) -> (Option<u64>, Option<u64>) {
    let read = [
        "cache_read_input_tokens",
        "cached_input_tokens",
        "cacheReadInputTokens",
        "cachedContentTokenCount",
        "cache_read",
    ]
    .into_iter()
    .find_map(|key| value[key].as_u64())
    .or_else(|| value.pointer("/cache/read").and_then(Value::as_u64));
    let write = [
        "cache_creation_input_tokens",
        "cache_write_input_tokens",
        "cacheCreationInputTokens",
        "cache_write",
    ]
    .into_iter()
    .find_map(|key| value[key].as_u64())
    .or_else(|| value.pointer("/cache/write").and_then(Value::as_u64));
    (read, write)
}

pub(super) fn has_cache_tokens(value: &Value) -> bool {
    let (read, write) = cache_counts(value);
    read.is_some() || write.is_some()
}

pub(super) fn push_context_usage(
    provider: ProviderId,
    value: &Value,
    out: &mut Vec<StreamEvent>,
) -> bool {
    let counts = token_counts(value);
    let (cache_read, cache_write) = cache_counts(value);
    if counts.is_none() && cache_read.is_none() && cache_write.is_none() {
        return false;
    }
    let (raw_input, output_tokens) = counts.unwrap_or((0, 0));
    let cache_read_tokens = cache_read.unwrap_or(0);
    let cache_write_tokens = cache_write.unwrap_or(0);
    let (input_tokens, context_tokens) = match provider {
        ProviderId::Antigravity if value["promptTokenCount"].is_u64() => {
            // Gemini `promptTokenCount` already includes `cachedContentTokenCount`.
            let fresh = raw_input.saturating_sub(cache_read_tokens);
            let ctx = raw_input
                .saturating_add(cache_write_tokens)
                .saturating_add(output_tokens);
            (fresh, ctx)
        }
        _ => {
            let ctx = raw_input
                .saturating_add(cache_read_tokens)
                .saturating_add(cache_write_tokens)
                .saturating_add(output_tokens);
            (raw_input, ctx)
        }
    };
    if context_tokens == 0 {
        return false;
    }
    out.push(StreamEvent::ContextUsage {
        context_tokens,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
    });
    true
}

pub(super) fn push_usage(out: &mut Vec<StreamEvent>, provider: ProviderId, value: &Value) {
    if let Some(fields) = usage_fields(value) {
        push_usage_fields(out, provider, fields);
    }
}

pub(super) fn push_usage_fields(
    out: &mut Vec<StreamEvent>,
    provider: ProviderId,
    fields: UsageFields,
) {
    if !fields.has_any() {
        return;
    }
    let input_tokens = fields.input_tokens.map(|input| {
        if provider == ProviderId::Claude {
            input
                .saturating_add(fields.cache_read_tokens.unwrap_or(0))
                .saturating_add(fields.cache_creation_tokens.unwrap_or(0))
        } else {
            input
        }
    });
    out.push(StreamEvent::Usage {
        input_tokens,
        cache_read_tokens: fields.cache_read_tokens,
        cache_creation_tokens: fields.cache_creation_tokens,
        output_tokens: fields.output_tokens,
        reasoning_tokens: fields.reasoning_tokens,
    });
}

pub(super) fn stream_json_result(provider: ProviderId, event: &Value, out: &mut Vec<StreamEvent>) {
    push_usage(
        out,
        provider,
        event
            .get("usage")
            .filter(|usage| usage_fields(usage).is_some())
            .or_else(|| event.get("stats"))
            .unwrap_or(&Value::Null),
    );
    complete_json_result(event, out);
}

pub(super) fn stream_json_result_without_usage(event: &Value, out: &mut Vec<StreamEvent>) {
    complete_json_result(event, out);
}

pub(super) fn complete_json_result(event: &Value, out: &mut Vec<StreamEvent>) {
    let failed = ["subtype", "status"].into_iter().any(|field| {
        string(event, field).is_some_and(|name| {
            name.starts_with("error") || matches!(name, "failed" | "rate_limited")
        })
    });
    if failed || event["is_error"].as_bool() == Some(true) || !event["error"].is_null() {
        out.push(error_event(event));
    } else {
        out.push(StreamEvent::Completed {
            final_text: first_string(event, &["result", "text", "response"]).map(str::to_owned),
        });
    }
}

pub(super) fn error_event(event: &Value) -> StreamEvent {
    let error = event.get("error").unwrap_or(event);
    let info = &event["rate_limit_info"];
    let message = error
        .as_str()
        .or_else(|| string(error, "message"))
        .or_else(|| string(&error["data"], "message"))
        .or_else(|| string(&error["data"]["error"], "message"))
        .or_else(|| first_string(event, &["message", "result"]))
        .map(str::to_owned)
        .or_else(|| {
            let errors: Vec<_> = event["errors"]
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .collect();
            (!errors.is_empty()).then(|| errors.join("\n"))
        })
        .or_else(|| first_string(error, &["code", "name", "type"]).map(str::to_owned))
        .unwrap_or_else(|| "provider reported an error".into());
    let rate_limit = [event, error, &error["data"], info]
        .into_iter()
        .any(|value| {
            ["code", "name", "type", "subtype", "status", "statusCode"]
                .into_iter()
                .any(|key| {
                    value[key].as_u64() == Some(429)
                        || string(value, key).is_some_and(is_rate_limit)
                })
        });
    let retry = [error, &error["data"], event, info]
        .into_iter()
        .find_map(retry_after);
    let reset_at = [error, &error["data"], event, info]
        .into_iter()
        .find_map(reset_at);
    let error_code = [error, &error["data"], event, info]
        .into_iter()
        .filter_map(error_code)
        .collect::<Vec<_>>();
    let error_code = (!error_code.is_empty()).then(|| error_code.join(" "));
    if rate_limit || is_rate_limit(&message) {
        StreamEvent::RateLimited {
            retry_after_secs: retry.unwrap_or(0),
            message,
            reset_at,
            error_code,
        }
    } else {
        StreamEvent::Failed {
            message,
            reset_at,
            error_code,
        }
    }
}

pub(super) fn error_code(value: &Value) -> Option<String> {
    let mut codes: Vec<_> = ["code", "name", "type"]
        .into_iter()
        .filter_map(|key| value[key].as_str())
        .filter(|code| {
            !matches!(
                code.to_ascii_lowercase().as_str(),
                "error"
                    | "failed"
                    | "result"
                    | "turn.failed"
                    | "turn.completed"
                    | "rate_limit"
                    | "rate_limited"
            )
        })
        .map(str::to_owned)
        .collect();
    codes.extend(
        ["statusCode", "status"]
            .into_iter()
            .filter_map(|key| value[key].as_i64().map(|status| status.to_string())),
    );
    (!codes.is_empty()).then(|| codes.join(" "))
}

pub(super) fn reset_at(value: &Value) -> Option<String> {
    [
        "reset_at",
        "resetAt",
        "resets_at",
        "resetsAt",
        "reset_time",
        "resetTime",
    ]
    .into_iter()
    .find_map(|key| {
        value[key]
            .as_str()
            .map(str::to_owned)
            .or_else(|| as_u64(&value[key]).map(|epoch| epoch.to_string()))
    })
}

pub(super) fn retry_after(value: &Value) -> Option<u64> {
    [
        "retry_after_secs",
        "retry_after",
        "retryAfter",
        "retry-after",
    ]
    .into_iter()
    .find_map(|key| as_u64(&value[key]))
    .or_else(|| as_u64(&value["retry_after_ms"]).map(|ms| ms.div_ceil(1000)))
    .or_else(|| {
        as_u64(&value["resetsAt"])
            .map(|epoch| epoch.saturating_sub(chrono::Utc::now().timestamp().max(0) as u64))
    })
}

pub(super) fn as_u64(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

pub(super) fn is_rate_limit(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    let normalized = lower.replace(['_', '-'], " ");
    matches!(
        normalized.as_str(),
        "429" | "resourceexhausted" | "ratelimiterror"
    ) || normalized.contains(" 429")
        || [
            "rate limit",
            "api error 429",
            "turn rate limit exceeded",
            "usage limit",
            "usagelimitexceeded",
            "too many requests",
            "at capacity",
            "capacity exceeded",
            "individual quota",
            "quota reached",
            "quota exceeded",
            "resource exhausted",
            "overloaded",
            "hit your limit",
            "http 429",
            "status 429",
        ]
        .iter()
        .any(|needle| normalized.contains(needle))
}

pub(crate) fn provider_error(
    message: String,
    reset_at: Option<String>,
    error_code: Option<String>,
) -> StreamEvent {
    if is_rate_limit(&message) || error_code.as_deref().is_some_and(is_rate_limit) {
        StreamEvent::RateLimited {
            retry_after_secs: 0,
            message,
            reset_at,
            error_code,
        }
    } else {
        StreamEvent::Failed {
            message,
            reset_at,
            error_code,
        }
    }
}
