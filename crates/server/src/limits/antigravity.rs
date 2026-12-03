use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use t3_core::ProviderId;

use super::{
    LimitSource, LimitStatus, ProviderUsageLimits, SESSION_MINS, UsageLimitWindow, WEEK_MINS,
    WindowKind, iso, make_window, provider_key, provider_label, unavailable,
};

#[cfg(unix)]
mod terminal;

const PANEL: &str = "Models & Quota";
const PANEL_FOOTER: &str = "Within each group, models share";

pub(super) async fn probe_antigravity(bin: &Path, now: DateTime<Utc>) -> ProviderUsageLimits {
    let provider = ProviderId::Antigravity;
    #[cfg(unix)]
    {
        let Some(bin) = super::cli::resolve_cli_bin(bin) else {
            return unavailable(provider, now, "Antigravity CLI（agy）が見つかりません");
        };
        if let Ok(Ok(capture)) = tokio::task::spawn_blocking(move || terminal::capture(&bin)).await
        {
            let checked = Utc::now();
            let windows = parse_terminal(&capture, checked);
            if !windows.is_empty() {
                return ProviderUsageLimits {
                    provider: provider_key(provider.clone()).into(),
                    label: provider_label(provider).into(),
                    plan: None,
                    status: LimitStatus::Ok,
                    source: LimitSource::AntigravityCli,
                    checked_at: iso(checked),
                    message: None,
                    reset_credits: None,
                    windows,
                };
            }
        }
    }
    #[cfg(not(unix))]
    let _ = bin;
    unavailable(
        provider,
        now,
        "Antigravity CLI の /usage から上限を取得できませんでした",
    )
}

fn parse_terminal(capture: &[u8], now: DateTime<Utc>) -> Vec<UsageLimitWindow> {
    let text = strip_terminal(capture);
    let Some((_, panel)) = text.rsplit_once(PANEL) else {
        return Vec::new();
    };
    let Some((panel, _)) = panel.split_once(PANEL_FOOTER) else {
        return Vec::new();
    };
    let mut windows = Vec::new();
    let mut group = None;
    let mut lines = panel
        .split(['\r', '\n'])
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .peekable();
    while let Some(line) = lines.next() {
        if line.ends_with(" MODELS")
            && line
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte == b' ')
        {
            group = match line {
                "GEMINI MODELS" => Some(("gemini", "Gemini")),
                "GEMINI PRO MODELS" => Some(("gemini-pro", "Gemini Pro")),
                "GEMINI FLASH MODELS" => Some(("gemini-flash", "Gemini Flash")),
                "CLAUDE AND GPT MODELS" => Some(("claude-gpt", "Claude / GPT")),
                _ => None,
            };
        }
        let Some((group_id, group_label)) = group else {
            continue;
        };
        let (suffix, kind, label, duration) = match line {
            "Weekly Limit Remaining" => ("weekly", WindowKind::Weekly, "週", WEEK_MINS),
            "Five Hour Limit Remaining" => ("session", WindowKind::Session, "5時間", SESSION_MINS),
            _ => continue,
        };
        let Some(remaining) = lines.peek().and_then(|line| parse_bar(line)) else {
            continue;
        };
        lines.next();
        let resets_at = lines
            .peek()
            .and_then(|line| line.strip_prefix("Refreshes in "))
            .and_then(parse_countdown)
            .and_then(|duration| now.checked_add_signed(duration))
            .map(iso);
        windows.push(make_window(
            format!("{group_id}:{suffix}"),
            kind,
            format!("{group_label} · {label}"),
            100.0 - remaining,
            Some(duration),
            resets_at,
        ));
    }
    windows
}

fn parse_bar(line: &str) -> Option<f64> {
    let (bar, remaining) = line.strip_prefix('[')?.split_once(']')?;
    if bar.is_empty() || !bar.chars().all(|ch| matches!(ch, '█' | '░')) {
        return None;
    }
    let remaining = remaining.trim().strip_suffix('%')?.parse::<f64>().ok()?;
    (0.0..=100.0).contains(&remaining).then_some(remaining)
}

fn parse_countdown(text: &str) -> Option<Duration> {
    let mut seconds = 0u32;
    for token in text.split_whitespace() {
        let unit = match token.as_bytes().last()? {
            b'd' => 86_400,
            b'h' => 3_600,
            b'm' => 60,
            b's' => 1,
            _ => return None,
        };
        let value = token[..token.len() - 1].parse::<u32>().ok()?;
        seconds = seconds.checked_add(value.checked_mul(unit)?)?;
    }
    (seconds > 0 && seconds <= WEEK_MINS * 60).then(|| Duration::seconds(i64::from(seconds)))
}

fn strip_terminal(input: &[u8]) -> String {
    let mut bytes = input.iter().copied();
    let mut output = Vec::with_capacity(input.len());
    while let Some(byte) = bytes.next() {
        if byte != 0x1b {
            if !byte.is_ascii_control() || matches!(byte, b'\r' | b'\n' | b'\t') {
                output.push(byte);
            }
            continue;
        }
        match bytes.next() {
            Some(b'[') => {
                bytes.by_ref().find(|byte| (0x40..=0x7e).contains(byte));
            }
            Some(b']') => {
                let mut escape = false;
                for byte in bytes.by_ref() {
                    if byte == 7 || escape && byte == b'\\' {
                        break;
                    }
                    escape = byte == 0x1b;
                }
            }
            Some(b'(' | b')') => {
                bytes.next();
            }
            _ => {}
        }
    }
    String::from_utf8_lossy(&output).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_model_group_limits_without_inventing_disabled_windows() {
        let capture = concat!(
            "\x1b[?1049hModels & Quota\r\nLoading quota summary...\r\n",
            "\x1b[2JModels & Quota\r\nGEMINI MODELS\r\n",
            " Weekly Limit Remaining\r\n[██\x1b[32m░░\x1b[0m] 42%\r\n",
            "Refreshes in 6d 5h 24m\r\nFive Hour Limit Remaining\r\n[████] 100%\r\n",
            "Quota available\r\nCLAUDE AND GPT MODELS\r\nWeekly Limit Remaining\r\n",
            "[░░░░] 0%\r\nRefreshes in 2d 1h 35m\r\nFive Hour Limit Remaining\r\n",
            "Disabled: You have hit your weekly limit\r\n│Within each group, models share a limit\r\n"
        );
        let now = "2030-11-30T01:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let windows = parse_terminal(capture.as_bytes(), now);
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0].id, "gemini:weekly");
        assert_eq!(windows[0].remaining_percent, 42.0);
        assert_eq!(
            windows[0].resets_at.as_deref(),
            Some("2030-12-06T06:24:00Z")
        );
        assert_eq!(windows[1].id, "gemini:session");
        assert_eq!(windows[1].remaining_percent, 100.0);
        assert_eq!(windows[1].resets_at, None);
        assert_eq!(windows[2].id, "claude-gpt:weekly");
        assert_eq!(windows[2].remaining_percent, 0.0);
        assert_eq!(
            windows[2].resets_at.as_deref(),
            Some("2030-12-02T02:35:00Z")
        );
    }

    #[test]
    fn ignores_incomplete_panels_and_invalid_values() {
        let now = Utc::now();
        assert!(parse_terminal(b"Models & Quota: Loading quota summary...", now).is_empty());
        assert_eq!(parse_bar("[██] 150%"), None);
        assert_eq!(parse_bar("[status] 50%"), None);
        assert_eq!(parse_countdown("9999999999d"), None);
        assert_eq!(parse_countdown("unknown"), None);
    }
}
