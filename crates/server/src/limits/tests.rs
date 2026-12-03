use std::fs;

use chrono::{TimeZone, Utc};
use serde_json::json;
use uuid::Uuid;

use super::{
    LimitSource, LimitStatus, parse_claude_usage_response, parse_codex_rate_limits_response,
    read_codex_session_log_limits,
};

#[test]
fn parses_claude_get_usage_windows_and_plan() {
    let now = Utc.with_ymd_and_hms(2026, 11, 25, 6, 0, 0).unwrap();
    let resp = json!({
        "subtype": "success",
        "request_id": "t3_limits",
        "response": {
            "subscription_type": "pro",
            "rate_limits_available": true,
            "rate_limits": {
                "five_hour": {
                    "utilization": 50,
                    "resets_at": "2026-11-25T08:00:00.459482+00:00"
                },
                "seven_day": {
                    "utilization": 57.4,
                    "resets_at": "2026-11-27T00:00:00.459503+00:00"
                },
                "model_scoped": [
                    {
                        "display_name": "Sonnet",
                        "utilization": 12.0,
                        "resets_at": "2026-11-27T00:00:00Z"
                    }
                ],
                "spend": {
                    "enabled": true,
                    "used": { "amount_minor": 2500, "currency": "USD", "exponent": 2 },
                    "limit": { "amount_minor": 10000, "currency": "USD", "exponent": 2 }
                }
            }
        }
    });
    let parsed = parse_claude_usage_response(&resp, now);
    assert_eq!(parsed.status, LimitStatus::Ok);
    assert_eq!(parsed.plan.as_deref(), Some("Pro"));
    assert_eq!(parsed.source, LimitSource::ClaudeCli);
    assert_eq!(parsed.windows.len(), 4);
    assert_eq!(parsed.windows[0].id, "five_hour");
    assert_eq!(parsed.windows[0].remaining_percent, 50.0);
    assert_eq!(parsed.windows[1].remaining_percent, 42.6);
    assert_eq!(parsed.windows[2].id, "seven_day_sonnet");
    assert_eq!(parsed.windows[3].used_percent, 25.0);
}

#[test]
fn parses_codex_app_server_rate_limits_and_reset_credits() {
    let now = Utc.with_ymd_and_hms(2026, 11, 25, 6, 0, 0).unwrap();
    let result = json!({
        "ordinaryUsageAllowed": false,
        "rateLimits": {
            "limitId": "codex",
            "primary": { "usedPercent": 100, "windowDurationMins": 300, "resetsAt": 1795593846 },
            "secondary": { "usedPercent": 80, "windowDurationMins": 10080, "resetsAt": 1795702939 },
            "planType": "plus"
        },
        "rateLimitResetCredits": {
            "availableCount": 3,
            "credits": [
                { "id": "c1", "status": "used", "expiresAt": 1795000000 },
                { "id": "c2", "status": "available", "expiresAt": 1796163165 },
                { "id": "c3", "status": "available", "expiresAt": 1796071038 }
            ]
        }
    });
    let parsed = parse_codex_rate_limits_response(&result, now);
    assert_eq!(parsed.status, LimitStatus::Ok);
    assert_eq!(parsed.plan.as_deref(), Some("ChatGPT Plus Subscription"));
    assert_eq!(parsed.source, LimitSource::CodexAppServer);
    assert_eq!(parsed.windows.len(), 2);
    assert_eq!(parsed.windows[0].remaining_percent, 0.0);
    assert_eq!(parsed.windows[1].remaining_percent, 20.0);
    let credits = parsed.reset_credits.expect("reset credits");
    assert_eq!(credits.available_count, 3);
    assert_eq!(
        credits.next_expires_at.as_deref(),
        Some("2026-11-30T20:37:18Z")
    );
}

#[test]
fn falls_back_to_codex_session_jsonl_rate_limits() {
    let dir = std::env::temp_dir().join(format!("t3-limits-test-{}", Uuid::new_v4()));
    let sess = dir.join(".codex/sessions/2026/11/25");
    fs::create_dir_all(&sess).unwrap();
    let path = sess.join("rollout.jsonl");
    let lines = [
        json!({
            "timestamp": "2026-11-25T03:04:05Z",
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "rate_limits": {
                    "limit_id": "codex",
                    "plan_type": "plus",
                    "primary": { "used_percent": 25.0, "window_minutes": 300, "resets_at": 1795593843 },
                    "secondary": { "used_percent": 64.0, "window_minutes": 10080, "resets_at": 1795702939 }
                }
            }
        })
        .to_string(),
        json!({
            "timestamp": "2026-11-25T05:12:32Z",
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "rate_limits": {
                    "limit_id": "premium",
                    "plan_type": "plus",
                    "primary": null,
                    "secondary": null
                }
            }
        })
        .to_string(),
    ]
    .join("\n");
    fs::write(&path, lines).unwrap();

    let now = Utc.with_ymd_and_hms(2026, 11, 25, 6, 0, 0).unwrap();
    let parsed = read_codex_session_log_limits(&dir, now).expect("codex log fallback");
    assert_eq!(parsed.source, LimitSource::CodexSessionLog);
    assert_eq!(parsed.plan.as_deref(), Some("ChatGPT Plus Subscription"));
    assert_eq!(parsed.windows.len(), 2);
    assert_eq!(parsed.windows[0].remaining_percent, 75.0);
    assert_eq!(parsed.windows[1].remaining_percent, 36.0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn runtime_limit_overlays_active_entries() {
    let cache = super::UsageLimitsCache::default();
    let base = super::UsageLimitsResponse {
        checked_at: "2026-11-25T06:00:00Z".into(),
        providers: vec![super::ProviderUsageLimits {
            provider: "claude".into(),
            label: "Claude Code".into(),
            plan: None,
            status: LimitStatus::Unavailable,
            source: LimitSource::None,
            checked_at: "2026-11-25T06:00:00Z".into(),
            message: None,
            reset_credits: None,
            windows: Vec::new(),
        }],
    };
    cache.record_runtime_limit(t3_core::ProviderId::Claude, Some(600), "429 rate limited");
    let overlaid = cache.overlay_runtime(base);
    assert_eq!(overlaid.providers[0].status, LimitStatus::Ok);
    assert_eq!(overlaid.providers[0].source, LimitSource::Runtime);
    assert_eq!(overlaid.providers[0].windows.len(), 1);
}
