use super::{
    LimitSource, LimitStatus, ProviderUsageLimits, SESSION_MINS, WEEK_MINS, WindowKind,
    make_window, normalize_iso, prepare_probe_cmd, unavailable,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::time::Duration;
use t3_core::{ProviderId, ServerConfig};
use tokio::io::AsyncWriteExt;

#[derive(Deserialize)]
struct Reading {
    weekly: bool,
    used: f64,
    reset: Option<String>,
}

pub(super) async fn probe(config: &ServerConfig, now: DateTime<Utc>) -> ProviderUsageLimits {
    let mut result = unavailable(
        ProviderId::GeminiWeb,
        now,
        "Gemini の使用量を取得できません。Ego Browser で Gemini にログインし、設定の「使用量上限」を確認してください。",
    );
    result.label = "Gemini Apps（Web／Mac）".into();
    result.source = LimitSource::GeminiApps;
    let Some(bin) = config.resolved_ego_browser_bin() else {
        result.message = Some("上限の取得には Ego Browser が必要です。".into());
        return result;
    };
    let output = tokio::time::timeout(Duration::from_secs(22), async {
        // ego-browser prints the script's console.log output on stderr.
        let mut child = prepare_probe_cmd(&bin)
            .arg("nodejs")
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(include_bytes!("gemini_usage.js")).await?;
        }
        child.wait_with_output().await
    })
    .await;
    let Ok(Ok(output)) = output else {
        return result;
    };
    if !output.status.success() {
        return result;
    }
    let text = [output.stdout, output.stderr].concat();
    let Some(rows) = parse_readings(&String::from_utf8_lossy(&text)) else {
        return result;
    };
    for row in rows {
        if !(0.0..=100.0).contains(&row.used) {
            continue;
        }
        let (id, kind, label, mins) = if row.weekly {
            ("weekly", WindowKind::Weekly, "週間", WEEK_MINS)
        } else {
            ("session", WindowKind::Session, "5時間", SESSION_MINS)
        };
        if !result.windows.iter().any(|w| w.id == id) {
            result.windows.push(make_window(
                id.into(),
                kind,
                label.into(),
                row.used,
                Some(mins),
                row.reset.as_deref().and_then(normalize_iso),
            ));
        }
    }
    if !result.windows.is_empty() {
        result.status = LimitStatus::Ok;
        result.message = None;
    }
    result
}

fn parse_readings(text: &str) -> Option<Vec<Reading>> {
    let data = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("T3_GEMINI_QUOTA="))?;
    serde_json::from_str(data).ok()
}

#[cfg(test)]
mod tests {
    use super::parse_readings;

    #[test]
    fn parses_quota_line_among_rpc_noise() {
        let rows = parse_readings(
            "rpc: connected\n  T3_GEMINI_QUOTA=[{\"weekly\":false,\"used\":1,\"reset\":\"2026-12-07T11:50:00.000Z\"},{\"weekly\":true,\"used\":30,\"reset\":null}]\n",
        )
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(!rows[0].weekly && rows[0].used == 1.0);
        assert!(rows[1].weekly && rows[1].reset.is_none());
        assert!(parse_readings("no marker").is_none());
    }
}
