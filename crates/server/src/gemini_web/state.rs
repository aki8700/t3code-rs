//! Domain model, state machine, URL parsing, and error classification for Gemini Web.

use serde::Deserialize;
use t3_core::{CoreError, CoreResult, ModelSelection, ProviderId};

/// Supported Gemini Web models exposed in T3's model picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeminiWebModel {
    Auto,
    Hydrogen,
    Neon,
    Carbon,
}

impl GeminiWebModel {
    pub fn parse(raw: &str) -> CoreResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" | "自動モード" | "自動" => Ok(Self::Auto),
            "hydrogen" | "4 hydrogen" | "gemini 4 hydrogen" | "fast" | "flash" | "高速" => {
                Ok(Self::Hydrogen)
            }
            "neon" | "4 neon" | "gemini 4 neon" | "thinking" | "思考" | "思考モード" => {
                Ok(Self::Neon)
            }
            "carbon" | "4 carbon" | "gemini 4 carbon" | "pro" => Ok(Self::Carbon),
            other => Err(CoreError::InvalidArgument(format!(
                "unsupported Gemini Web model '{other}'; expected one of: auto, hydrogen, neon, carbon"
            ))),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Hydrogen => "hydrogen",
            Self::Neon => "neon",
            Self::Carbon => "carbon",
        }
    }

    /// Labels (Japanese & English) used to match the Gemini Web mode menu item.
    pub const fn menu_matchers(self) -> &'static [&'static str] {
        match self {
            Self::Auto => &["自動モード", "Auto"],
            Self::Hydrogen => &["Hydrogen", "高速", "Fast", "Flash"],
            Self::Neon => &["Neon", "思考", "Thinking"],
            Self::Carbon => &["Carbon", "Pro"],
        }
    }
}

/// Supported Gemini Web thinking levels (`思考レベル` submenu).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeminiWebEffort {
    Low,
    Standard,
    High,
}

impl GeminiWebEffort {
    pub fn parse(raw: &str) -> CoreResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "low" | "低" => Ok(Self::Low),
            "standard" | "medium" | "標準" => Ok(Self::Standard),
            "high" | "高" => Ok(Self::High),
            other => Err(CoreError::InvalidArgument(format!(
                "unsupported Gemini Web effort '{other}'; expected one of: low, standard, high"
            ))),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Standard => "standard",
            Self::High => "high",
        }
    }

    /// First-line labels (Japanese & English) used to match the thinking-level submenu item.
    pub const fn menu_matchers(self) -> &'static [&'static str] {
        match self {
            Self::Low => &["低", "Low"],
            Self::Standard => &["標準", "Standard", "Medium"],
            Self::High => &["高", "High"],
        }
    }
}

/// Validates a `ModelSelection` targeting `ProviderId::GeminiWeb`.
pub fn validate_selection(
    selection: &ModelSelection,
) -> CoreResult<(GeminiWebModel, Option<GeminiWebEffort>)> {
    if selection.provider != ProviderId::GeminiWeb {
        return Err(CoreError::InvalidArgument(format!(
            "expected provider gemini-web, got {}",
            selection.provider.as_str()
        )));
    }
    let model = GeminiWebModel::parse(&selection.model)?;
    let effort = match selection
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(GeminiWebEffort::parse(raw)?),
        None => None,
    };
    Ok((model, effort))
}

/// Lifecycle stage of a Gemini Web turn, surfaced in structured block/DOM errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnStage {
    Opening,
    SelectingModel,
    Submitting,
    ReconcilingSubmission,
    StreamingResponse,
    RunningTool,
    Completed,
    Blocked,
    Stopped,
}

impl TurnStage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Opening => "opening",
            Self::SelectingModel => "selecting_model",
            Self::Submitting => "submitting",
            Self::ReconcilingSubmission => "reconciling_submission",
            Self::StreamingResponse => "streaming_response",
            Self::RunningTool => "running_tool",
            Self::Completed => "completed",
            Self::Blocked => "blocked",
            Self::Stopped => "stopped",
        }
    }

    pub const fn ja_label(self) -> &'static str {
        match self {
            Self::Opening => "ページ読込",
            Self::SelectingModel => "モデル選択",
            Self::Submitting => "送信",
            Self::ReconcilingSubmission => "送信状態照合",
            Self::StreamingResponse => "回答取得",
            Self::RunningTool => "ローカルツール実行",
            Self::Completed => "完了",
            Self::Blocked => "停止判定",
            Self::Stopped => "中断",
        }
    }
}

/// Structured reason why Gemini Web automation could not proceed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockedReason {
    LoginRequired { detail: String },
    BrowserPrompt { prompt_kind: String, detail: String },
    UsageLimit { detail: String },
    StillResponding { detail: String },
    DomChanged { stage: TurnStage, detail: String },
    BrowserUnavailable { detail: String },
}

/// Gemini's short burst throttle, shown while the 5-hour and weekly quota still has room.
const THROTTLE_RETRY_SECS: i64 = 120;

impl BlockedReason {
    /// How long to hold before an automatic retry, for a transient throttle only.
    pub fn retry_after(&self) -> Option<chrono::Duration> {
        let Self::UsageLimit { detail } = self else {
            return None;
        };
        (detail.contains("リクエスト数が多すぎ")
            || detail.to_ascii_lowercase().contains("too many requests"))
        .then(|| chrono::Duration::seconds(THROTTLE_RETRY_SECS))
    }

    /// Gemini answers a follow-up in a conversation created a few minutes ago with
    /// error 1211 and puts the prompt back in the composer; it is accepted later.
    pub fn follow_up_rejected(&self) -> bool {
        matches!(self, Self::DomChanged { detail, .. } if detail.contains("(1211)") || detail.contains("（1211）"))
    }

    pub const fn error_code(&self) -> &'static str {
        match self {
            Self::LoginRequired { .. } => "gemini_web_login_required",
            Self::BrowserPrompt { .. } => "gemini_web_browser_prompt",
            Self::UsageLimit { .. } => "gemini_web_usage_limit",
            Self::StillResponding { .. } => "gemini_web_still_responding",
            Self::DomChanged { .. } => "gemini_web_dom_changed",
            Self::BrowserUnavailable { .. } => "gemini_web_browser_unavailable",
        }
    }

    pub fn user_message(&self) -> String {
        match self {
            Self::LoginRequired { detail } => format!(
                "Gemini Web のログイン待ちで停止しました。Ego Lite のブラウザで Google アカウントへログインしてから再実行してください。({detail})"
            ),
            Self::BrowserPrompt {
                prompt_kind,
                detail,
            } => format!(
                "Gemini Web がブラウザの確認待ち（{prompt_kind}）で停止しました。Ego Lite で許可またはブロックを選択してから再実行してください。({detail})"
            ),
            Self::UsageLimit { detail } if self.retry_after().is_some() => format!(
                "Gemini Web が短時間の送信回数を制限しました。利用上限ではないため、約{}分後に自動で再開します。({detail})",
                THROTTLE_RETRY_SECS / 60
            ),
            Self::UsageLimit { detail } => format!(
                "Gemini Web の利用上限に達したため停止しました。しばらく待ってから再実行してください。({detail})"
            ),
            Self::StillResponding { detail } => format!(
                "Gemini Web が別の回答を生成中のため送信を保留しました。完了または停止後に再実行してください。({detail})"
            ),
            Self::DomChanged { stage, detail } => format!(
                "Gemini Web の画面要素が見つからないか UI が変更されました（段階: {} / {}）。詳細: {detail}",
                stage.ja_label(),
                stage.as_str()
            ),
            Self::BrowserUnavailable { detail } => {
                format!("Ego Lite (`ego-browser`) を起動または操作できませんでした。詳細: {detail}")
            }
        }
    }
}

/// Snapshot returned by Ego Lite DOM probes.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct PageProbe {
    #[serde(default)]
    pub task_space_id: Option<i64>,
    #[serde(default)]
    pub page_label: Option<String>,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub login_detected: bool,
    #[serde(default)]
    pub usage_limit_text: Option<String>,
    #[serde(default)]
    pub responding: bool,
    #[serde(default)]
    pub has_editor: bool,
    #[serde(default)]
    pub user_turns: usize,
    #[serde(default)]
    pub last_user_text: String,
    #[serde(default)]
    pub model_turns: usize,
    #[serde(default)]
    pub latest_model_text: String,
    /// Raw text of each code block in the latest response. Gemini drops the
    /// fence language (`t3-tool`) from the rendered text, so tool calls are read here.
    #[serde(default)]
    pub latest_code_blocks: Vec<String>,
    #[serde(default)]
    pub current_mode: Option<String>,
    #[serde(default)]
    pub dom_issue: Option<String>,
}

/// Inspects a `PageProbe` before submitting a new turn to catch blocking states early.
pub fn check_probe_ready(stage: TurnStage, probe: &PageProbe) -> Option<BlockedReason> {
    if probe.login_detected || probe.url.contains("accounts.google.com") {
        return Some(BlockedReason::LoginRequired {
            detail: format!("url={}", probe.url),
        });
    }
    if let Some(limit) = probe
        .usage_limit_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(BlockedReason::UsageLimit {
            detail: limit.to_owned(),
        });
    }
    if probe.responding {
        return Some(BlockedReason::StillResponding {
            detail: format!("url={}", probe.url),
        });
    }
    if !probe.has_editor {
        let detail = probe
            .dom_issue
            .clone()
            .unwrap_or_else(|| format!("composer editor missing at {}", probe.url));
        return Some(BlockedReason::DomChanged { stage, detail });
    }
    None
}

/// Classifies an Ego Lite subprocess failure or JS error into a `BlockedReason`.
pub fn classify_ego_error(stage: TurnStage, raw: &str) -> BlockedReason {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();

    if lower.contains("a browser permission prompt")
        || lower.contains("stopforusercontrol")
        || lower.contains("user now controls this task space")
        || lower.contains("takeovertaskspace")
        || lower.contains("agentdelegatedtouser")
        || lower.contains("permission prompt")
    {
        let prompt_kind = extract_prompt_kind(&lower).unwrap_or_else(|| "user_control".to_owned());
        return BlockedReason::BrowserPrompt {
            prompt_kind,
            detail: first_line(trimmed),
        };
    }

    if lower.contains("accounts.google.com")
        || lower.contains("servicelogin")
        || lower.contains("sign in")
        || trimmed.contains("ログイン")
    {
        return BlockedReason::LoginRequired {
            detail: first_line(trimmed),
        };
    }

    if lower.contains("usage limit")
        || lower.contains("rate limit")
        || lower.contains("quota")
        || lower.contains("reached your limit")
        || trimmed.contains("利用上限")
        || trimmed.contains("上限に達しました")
    {
        return BlockedReason::UsageLimit {
            detail: first_line(trimmed),
        };
    }

    if lower.contains("enoent")
        || lower.contains("no such file")
        || lower.contains("connection refused")
        || lower.contains("failed to spawn")
        || lower.contains("ego-browser")
            && (lower.contains("not found") || lower.contains("cannot connect"))
    {
        return BlockedReason::BrowserUnavailable {
            detail: first_line(trimmed),
        };
    }

    BlockedReason::DomChanged {
        stage,
        detail: first_line(trimmed),
    }
}

fn extract_prompt_kind(lower: &str) -> Option<String> {
    let marker = "permission prompt for ";
    let rest = lower.split_once(marker)?.1;
    let kind: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    (!kind.is_empty()).then_some(kind)
}

fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("unknown error")
        .chars()
        .take(240)
        .collect()
}

/// Extracts the Gemini Web conversation id from URLs like `https://gemini.google.com/app/<id>`.
pub fn parse_conversation_id(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    if !host.eq_ignore_ascii_case("gemini.google.com") {
        return None;
    }
    let segments: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    let app_pos = segments.iter().position(|&seg| seg == "app")?;
    let id = segments.get(app_pos + 1).copied()?;
    if id.is_empty() {
        return None;
    }
    Some(id.to_owned())
}

/// Normalizes a Gemini Web conversation URL by stripping query/fragment noise.
pub fn canonical_conversation_url(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let id = parse_conversation_id(url)?;
    let path = parsed.path();
    let base_prefix = path.split(&format!("/app/{id}")).next().unwrap_or("");
    Some(format!(
        "{}://{}{}/app/{id}",
        parsed.scheme(),
        parsed.host_str()?,
        base_prefix
    ))
}

/// Computes the newly appended text delta without panicking on UTF-8 boundaries.
pub fn compute_text_delta(previous: &str, current: &str) -> Option<String> {
    if current.is_empty() || current == previous {
        return None;
    }
    if let Some(suffix) = current.strip_prefix(previous) {
        return (!suffix.is_empty()).then(|| suffix.to_owned());
    }
    let common = previous
        .char_indices()
        .zip(current.char_indices())
        .take_while(|((_, a), (_, b))| a == b)
        .map(|((_, _), (idx, ch))| idx + ch.len_utf8())
        .last()
        .unwrap_or(0);
    (common < current.len()).then(|| current[common..].to_owned())
}

/// Outcome of reconciling an uncertain submission against the browser DOM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconcileVerdict {
    AlreadySubmitted {
        model_turns: usize,
        conversation_url: String,
    },
    NotSubmitted,
    Blocked(BlockedReason),
}

/// Determines whether a prompt was already delivered after an uncertain submit attempt.
pub fn evaluate_reconciliation(
    probe: &PageProbe,
    prompt_prefix: &str,
    baseline_user_turns: usize,
    baseline_model_turns: usize,
) -> ReconcileVerdict {
    if probe.login_detected || probe.url.contains("accounts.google.com") {
        return ReconcileVerdict::Blocked(BlockedReason::LoginRequired {
            detail: format!("url={}", probe.url),
        });
    }
    if let Some(limit) = probe
        .usage_limit_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return ReconcileVerdict::Blocked(BlockedReason::UsageLimit {
            detail: limit.to_owned(),
        });
    }

    let normalized_prefix: String = prompt_prefix
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let normalized_last_user: String = probe
        .last_user_text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let text_matches =
        !normalized_prefix.is_empty() && normalized_last_user.contains(&normalized_prefix);

    if probe.user_turns > baseline_user_turns
        || probe.model_turns > baseline_model_turns
        || probe.responding
        || text_matches
    {
        ReconcileVerdict::AlreadySubmitted {
            model_turns: probe.model_turns,
            conversation_url: probe.url.clone(),
        }
    } else {
        ReconcileVerdict::NotSubmitted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_gemini_follow_up_rejection() {
        let rejected = BlockedReason::DomChanged {
            stage: TurnStage::Submitting,
            detail: "Error: prompt was not sent: コンテンツを生成できませんでした。もう一度お試しください（1211）。".into(),
        };
        assert!(rejected.follow_up_rejected());
        let other = BlockedReason::DomChanged {
            stage: TurnStage::Submitting,
            detail: "send button not found or disabled".into(),
        };
        assert!(!other.follow_up_rejected());
    }

    #[test]
    fn burst_throttle_retries_soon_but_quota_limit_does_not() {
        let throttled = BlockedReason::UsageLimit {
            detail: "リクエスト数が多すぎます。しばらくしてからもう一度お試しください".into(),
        };
        assert_eq!(
            throttled.retry_after(),
            Some(chrono::Duration::seconds(120))
        );
        assert!(throttled.user_message().contains("自動で再開"));

        let quota = BlockedReason::UsageLimit {
            detail: "利用上限に達しました".into(),
        };
        assert_eq!(quota.retry_after(), None);
        assert!(quota.user_message().contains("利用上限に達した"));
    }

    #[test]
    fn parses_conversation_ids_and_canonicalizes_urls() {
        assert_eq!(
            parse_conversation_id("https://gemini.google.com/app/abc123?hl=ja#top").as_deref(),
            Some("abc123")
        );
        assert_eq!(
            parse_conversation_id("https://gemini.google.com/u/1/app/conv_xyz").as_deref(),
            Some("conv_xyz")
        );
        assert_eq!(parse_conversation_id("https://gemini.google.com/app"), None);
        assert_eq!(
            parse_conversation_id("https://accounts.google.com/ServiceLogin"),
            None
        );
        assert_eq!(
            canonical_conversation_url("https://gemini.google.com/app/abc123?foo=1").as_deref(),
            Some("https://gemini.google.com/app/abc123")
        );
    }

    #[test]
    fn classifies_ego_browser_prompt_and_dom_errors() {
        let notif = classify_ego_error(
            TurnStage::Submitting,
            "Error: A browser permission prompt for notifications has appeared.\nThe user now controls this task space.",
        );
        assert_eq!(notif.error_code(), "gemini_web_browser_prompt");
        assert!(notif.user_message().contains("notifications"));

        let login = classify_ego_error(
            TurnStage::Opening,
            "Navigated to https://accounts.google.com/ServiceLogin",
        );
        assert_eq!(login.error_code(), "gemini_web_login_required");

        let dom = classify_ego_error(TurnStage::SelectingModel, "button not found");
        assert_eq!(dom.error_code(), "gemini_web_dom_changed");
        assert!(dom.user_message().contains("モデル選択"));
    }

    #[test]
    fn computes_utf8_safe_text_deltas() {
        assert_eq!(
            compute_text_delta("", "こんにちは").as_deref(),
            Some("こんにちは")
        );
        assert_eq!(
            compute_text_delta("こんにちは", "こんにちは世界").as_deref(),
            Some("世界")
        );
        assert_eq!(compute_text_delta("同じ", "同じ"), None);
    }

    #[test]
    fn reconciliation_detects_already_submitted_and_avoids_duplicate_send() {
        let probe_sent = PageProbe {
            url: "https://gemini.google.com/app/c999".into(),
            has_editor: true,
            user_turns: 2,
            last_user_text: "テスト質問です".into(),
            model_turns: 1,
            responding: true,
            ..Default::default()
        };
        assert_eq!(
            evaluate_reconciliation(&probe_sent, "テスト質問", 1, 1),
            ReconcileVerdict::AlreadySubmitted {
                model_turns: 1,
                conversation_url: "https://gemini.google.com/app/c999".into(),
            }
        );

        let probe_unsent = PageProbe {
            url: "https://gemini.google.com/app".into(),
            has_editor: true,
            user_turns: 0,
            model_turns: 0,
            responding: false,
            ..Default::default()
        };
        assert_eq!(
            evaluate_reconciliation(&probe_unsent, "テスト質問", 0, 0),
            ReconcileVerdict::NotSubmitted
        );
    }

    #[test]
    fn parses_gemini_4_models_aliases_and_effort_levels() {
        assert_eq!(
            GeminiWebModel::parse("hydrogen").unwrap(),
            GeminiWebModel::Hydrogen
        );
        assert_eq!(
            GeminiWebModel::parse("fast").unwrap(),
            GeminiWebModel::Hydrogen
        );
        assert_eq!(GeminiWebModel::parse("neon").unwrap(), GeminiWebModel::Neon);
        assert_eq!(
            GeminiWebModel::parse("thinking").unwrap(),
            GeminiWebModel::Neon
        );
        assert_eq!(
            GeminiWebModel::parse("carbon").unwrap(),
            GeminiWebModel::Carbon
        );
        assert_eq!(
            GeminiWebModel::parse("pro").unwrap(),
            GeminiWebModel::Carbon
        );

        let sel = ModelSelection {
            provider: ProviderId::GeminiWeb,
            model: "neon".into(),
            effort: Some("standard".into()),
            agent: None,
        };
        assert_eq!(
            validate_selection(&sel).unwrap(),
            (GeminiWebModel::Neon, Some(GeminiWebEffort::Standard))
        );

        let bad_effort = ModelSelection {
            provider: ProviderId::GeminiWeb,
            model: "hydrogen".into(),
            effort: Some("turbo".into()),
            agent: None,
        };
        assert!(validate_selection(&bad_effort).is_err());
    }
}
