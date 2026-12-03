use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ProviderId {
    Claude,
    Codex,
    OpenCode,
    Antigravity,
    GeminiApp,
    Mock,
}

impl ProviderId {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Antigravity => "antigravity",
            Self::GeminiApp => "gemini-app",
            Self::Mock => "mock",
        }
    }

    pub const fn display_name(&self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::OpenCode => "OpenCode",
            Self::Antigravity => "Antigravity",
            Self::GeminiApp => "Gemini for Mac",
            Self::Mock => "Mock (Test)",
        }
    }
}

impl std::fmt::Display for ProviderId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for ProviderId {
    type Err = crate::CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            "opencode" => Ok(Self::OpenCode),
            "antigravity" => Ok(Self::Antigravity),
            "gemini-app" => Ok(Self::GeminiApp),
            "mock" => Ok(Self::Mock),
            _ => Err(crate::CoreError::InvalidArgument(format!(
                "unknown provider '{s}'"
            ))),
        }
    }
}

impl Serialize for ProviderId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ProviderId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        value
            .parse::<Self>()
            .map_err(|_| serde::de::Error::custom(format!("unknown provider '{value}'")))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModelTier {
    Tier0FreeLocal,
    Tier1Fast,
    Tier2Review,
    Tier3Arch,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelSpec {
    pub provider: ProviderId,
    pub id: String,
    pub label: String,
    pub tier: ModelTier,
    pub effort_levels: Vec<String>,
    pub default_effort: Option<String>,
    pub is_local: bool,
    pub is_free: bool,
    #[serde(default)]
    pub context_window: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSelection {
    pub provider: ProviderId,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

impl Default for ModelSelection {
    fn default() -> Self {
        Self {
            provider: ProviderId::Claude,
            model: "claude-sonnet-5-5".to_string(),
            effort: Some("high".to_string()),
            agent: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum RuntimeMode {
    #[default]
    ApprovalRequired,
    AutoAcceptEdits,
    FullAccess,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum InteractionMode {
    #[default]
    Default,
    Plan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum FollowUpBehavior {
    #[default]
    Steer,
    Queue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum IsolationMode {
    #[default]
    Shared,
    Worktree,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: Uuid,
    pub title: String,
    pub workspace_root: PathBuf,
    pub default_model: Option<ModelSelection>,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub verify_command: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ThreadStatus {
    #[default]
    Idle,
    Running,
    WaitingForChildren,
    RateLimited,
    Completed,
    Failed,
    Interrupted,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Thread {
    pub id: Uuid,
    pub project_id: Uuid,
    pub parent_thread_id: Option<Uuid>,
    pub relationship: Option<String>,
    pub title: String,
    pub model_selection: ModelSelection,
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: InteractionMode,
    pub status: ThreadStatus,
    pub worktree_path: Option<PathBuf>,
    pub branch: Option<String>,
    pub provider_session_id: Option<String>,
    pub archived: bool,
    pub pinned: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunStatus {
    Queued,
    Running,
    RateLimited,
    Completed,
    Failed,
    Cancelled,
}

/// Token usage metrics collected for a single run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
}

/// Terminal outcome for a finished run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum RunOutcome {
    Completed,
    Failed { message: String },
    Cancelled,
}

/// Unified lifecycle phase for a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "kebab-case")]
pub enum RunPhase {
    Queued,
    Running,
    WaitingApproval,
    RateLimited,
    Terminal(RunOutcome),
}

impl RunPhase {
    pub fn from_status(status: RunStatus, error_message: Option<String>) -> Self {
        match status {
            RunStatus::Queued => Self::Queued,
            RunStatus::Running => Self::Running,
            RunStatus::RateLimited => Self::RateLimited,
            RunStatus::Completed => Self::Terminal(RunOutcome::Completed),
            RunStatus::Failed => Self::Terminal(RunOutcome::Failed {
                message: error_message.unwrap_or_default(),
            }),
            RunStatus::Cancelled => Self::Terminal(RunOutcome::Cancelled),
        }
    }

    pub fn to_status(&self) -> RunStatus {
        match self {
            Self::Queued => RunStatus::Queued,
            Self::Running | Self::WaitingApproval => RunStatus::Running,
            Self::RateLimited => RunStatus::RateLimited,
            Self::Terminal(RunOutcome::Completed) => RunStatus::Completed,
            Self::Terminal(RunOutcome::Failed { .. }) => RunStatus::Failed,
            Self::Terminal(RunOutcome::Cancelled) => RunStatus::Cancelled,
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Terminal(_))
    }

    pub fn can_transition(&self, next: &Self) -> bool {
        matches!(
            (self, next),
            (
                Self::Queued,
                Self::Running | Self::Terminal(RunOutcome::Cancelled | RunOutcome::Failed { .. }),
            ) | (
                Self::Running,
                Self::WaitingApproval | Self::RateLimited | Self::Terminal(_),
            ) | (
                Self::WaitingApproval,
                Self::Running | Self::Terminal(RunOutcome::Cancelled | RunOutcome::Failed { .. }),
            ) | (
                Self::RateLimited,
                Self::Queued | Self::Running | Self::Terminal(_),
            )
        )
    }
}

/// What initiated a queued or active run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunTrigger {
    #[default]
    UserMessage,
    Steer,
    SwarmWake,
    QuotaResume,
    VerifyAutoFix,
    Routine,
    Delegated,
    Compact,
}

impl RunTrigger {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UserMessage => "user_message",
            Self::Steer => "steer",
            Self::SwarmWake => "swarm_wake",
            Self::QuotaResume => "quota_resume",
            Self::VerifyAutoFix => "verify_auto_fix",
            Self::Routine => "routine",
            Self::Delegated => "delegated",
            Self::Compact => "compact",
        }
    }
}

impl std::fmt::Display for RunTrigger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for RunTrigger {
    type Err = crate::CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "user_message" => Ok(Self::UserMessage),
            "steer" => Ok(Self::Steer),
            "swarm_wake" => Ok(Self::SwarmWake),
            "quota_resume" => Ok(Self::QuotaResume),
            "verify_auto_fix" => Ok(Self::VerifyAutoFix),
            "routine" => Ok(Self::Routine),
            "delegated" => Ok(Self::Delegated),
            "compact" => Ok(Self::Compact),
            _ => Err(crate::CoreError::InvalidArgument(format!(
                "unknown run trigger '{s}'"
            ))),
        }
    }
}

/// Persisted provider/model rate-limit hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderHold {
    pub scope_key: String,
    pub provider: ProviderId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub until: DateTime<Utc>,
    pub reason: String,
}

/// Persisted execution record for a scheduled or manually triggered routine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutineRunRecord {
    pub id: Uuid,
    pub routine_id: String,
    pub trigger_source: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Run {
    pub id: Uuid,
    pub thread_id: Uuid,
    pub ordinal: i64,
    pub provider: ProviderId,
    pub model: String,
    pub effort: Option<String>,
    pub status: RunStatus,
    pub prompt: String,
    pub provider_session_id: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_creation_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub duration_ms: Option<u64>,
    pub error_message: Option<String>,
    pub started_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnItemKind {
    UserMessage,
    AssistantMessage,
    Reasoning,
    ToolCall,
    ToolResult,
    CommandExecution,
    FileChange,
    Subagent,
    Handoff,
    SystemNotice,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnItem {
    pub id: Uuid,
    pub thread_id: Uuid,
    pub run_id: Uuid,
    pub ordinal: i64,
    pub kind: TurnItemKind,
    pub summary: Option<String>,
    pub payload: Value,
    pub raw_bytes: usize,
    pub compressed_bytes: Option<usize>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Attachment {
    pub id: Uuid,
    pub thread_id: Option<Uuid>,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub blake3_hash: String,
    pub storage_path: PathBuf,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextHandoff {
    pub id: Uuid,
    pub source_thread_id: Uuid,
    pub target_thread_id: Uuid,
    pub from_model: ModelSelection,
    pub to_model: ModelSelection,
    pub summary: String,
    pub created_at: DateTime<Utc>,
}

/// Structured handoff payload for compact inter-agent reporting (`swarm_post_message`, `thread_fork`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuredHandoff {
    pub status: String,
    #[serde(default)]
    pub facts: Vec<String>,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default)]
    pub uncertainties: Vec<String>,
    #[serde(default)]
    pub files: Vec<String>,
    pub next_action: String,
}

impl StructuredHandoff {
    pub fn validate(&self) -> crate::CoreResult<()> {
        if self.status.trim().is_empty() {
            return Err(crate::CoreError::InvalidArgument(
                "handoff.status is required".into(),
            ));
        }
        if self.next_action.trim().is_empty() {
            return Err(crate::CoreError::InvalidArgument(
                "handoff.next_action is required".into(),
            ));
        }
        if self.facts.is_empty() && self.evidence.is_empty() {
            return Err(crate::CoreError::InvalidArgument(
                "handoff must include at least one fact or evidence entry".into(),
            ));
        }
        for (field, items) in [
            ("facts", &self.facts),
            ("evidence", &self.evidence),
            ("uncertainties", &self.uncertainties),
            ("files", &self.files),
        ] {
            if items.iter().any(|item| item.trim().is_empty()) {
                return Err(crate::CoreError::InvalidArgument(format!(
                    "handoff.{field} entries must not be empty"
                )));
            }
        }
        Ok(())
    }

    pub fn format_compact(&self) -> String {
        let mut lines = vec![format!("status: {}", self.status.trim())];
        if !self.facts.is_empty() {
            let joined = self
                .facts
                .iter()
                .map(|s| s.trim())
                .collect::<Vec<_>>()
                .join("; ");
            lines.push(format!("facts: {joined}"));
        }
        if !self.evidence.is_empty() {
            let joined = self
                .evidence
                .iter()
                .map(|s| s.trim())
                .collect::<Vec<_>>()
                .join("; ");
            lines.push(format!("evidence: {joined}"));
        }
        if !self.uncertainties.is_empty() {
            let joined = self
                .uncertainties
                .iter()
                .map(|s| s.trim())
                .collect::<Vec<_>>()
                .join("; ");
            lines.push(format!("uncertainties: {joined}"));
        }
        if !self.files.is_empty() {
            let joined = self
                .files
                .iter()
                .map(|s| s.trim())
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!("files: {joined}"));
        }
        lines.push(format!("next_action: {}", self.next_action.trim()));
        lines.join("\n")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DelegationSpec {
    pub parent_thread_id: Uuid,
    pub title: String,
    pub task: String,
    pub model_selection: ModelSelection,
    pub isolation: IsolationMode,
    pub base_ref: Option<String>,
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: InteractionMode,
}

impl DelegationSpec {
    pub fn validate_permissions(&self, parent: &Thread) -> crate::CoreResult<()> {
        if self.runtime_mode > parent.runtime_mode {
            return Err(crate::CoreError::InvalidArgument(
                "delegated runtime_mode exceeds the parent thread's permissions".into(),
            ));
        }
        if parent.interaction_mode == InteractionMode::Plan
            && self.interaction_mode == InteractionMode::Default
        {
            return Err(crate::CoreError::InvalidArgument(
                "a plan thread can only delegate in plan mode".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingRequestKind {
    ToolApproval,
    UserQuestion,
}

impl PendingRequestKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ToolApproval => "tool_approval",
            Self::UserQuestion => "user_question",
        }
    }
}

impl std::fmt::Display for PendingRequestKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingRequest {
    pub id: Uuid,
    pub thread_id: Uuid,
    pub run_id: Uuid,
    pub kind: PendingRequestKind,
    pub title: String,
    pub payload: Value,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingResponse {
    pub request_id: Uuid,
    pub approved: bool,
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrchModelStat {
    pub provider: ProviderId,
    pub model: String,
    pub total_runs: u64,
    pub completed_runs: u64,
    pub failed_runs: u64,
    pub success_rate: f64,
    pub avg_duration_ms: f64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_cache_read_tokens: u64,
    pub total_cache_creation_tokens: u64,
    pub total_reasoning_tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbStats {
    pub db_size_bytes: u64,
    pub threads_count: u64,
    pub runs_count: u64,
    pub turn_items_count: u64,
    pub raw_payload_bytes: u64,
    pub stored_payload_bytes: u64,
    pub compression_ratio: f64,
    pub dedup_blobs_count: u64,
    pub attachments_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub thread_id: Uuid,
    pub thread_title: String,
    pub item_id: Option<Uuid>,
    pub snippet: String,
    pub rank: f64,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UndoTier {
    /// Docs, tests, or localized changes that can ship on green.
    OneClick,
    /// Shared helpers, auth, schema/config, or wide diffs — green + trace + second opinion recommended.
    Cleanup,
    /// Migrations, secrets, deploy/infra, or destructive SQL — requires explicit human sign-off.
    NoUndo,
}

impl UndoTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OneClick => "one-click",
            Self::Cleanup => "cleanup",
            Self::NoUndo => "no-undo",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffRiskReport {
    pub tier: UndoTier,
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(default)]
    pub flagged_paths: Vec<String>,
}

/// Deterministic Undo-price classification for a set of changed files.
pub fn classify_diff_risk(files: &[DiffFile]) -> DiffRiskReport {
    if files.is_empty() {
        return DiffRiskReport {
            tier: UndoTier::OneClick,
            reasons: Vec::new(),
            flagged_paths: Vec::new(),
        };
    }

    let mut tier = UndoTier::OneClick;
    let mut reasons = Vec::new();
    let mut flagged_paths = Vec::new();
    let mut push_reason = |reason: &str| {
        if !reasons.iter().any(|existing: &String| existing == reason) {
            reasons.push(reason.to_owned());
        }
    };
    let mut push_path = |path: &str| {
        if !flagged_paths
            .iter()
            .any(|existing: &String| existing == path)
        {
            flagged_paths.push(path.to_owned());
        }
    };

    let mut non_doc_lines: usize = 0;
    for file in files {
        let norm = file.path.replace('\\', "/");
        let lower = norm.to_ascii_lowercase();
        let file_name = lower.rsplit('/').next().unwrap_or(&lower);
        let is_test_or_doc = is_doc_or_test_path(&lower, file_name);

        if is_no_undo_path(&lower, file_name) {
            tier = UndoTier::NoUndo;
            push_reason(
                "migration / secrets / deploy-infra path touched (human sign-off required)",
            );
            push_path(&norm);
            continue;
        }
        if !is_test_or_doc && lower.ends_with(".sql") && has_destructive_sql_addition(&file.patch) {
            tier = UndoTier::NoUndo;
            push_reason("destructive SQL statement added (human sign-off required)");
            push_path(&norm);
            continue;
        }
        if is_cleanup_path(&lower, file_name) {
            if tier < UndoTier::Cleanup {
                tier = UndoTier::Cleanup;
            }
            push_reason(
                "auth / schema / manifest / store boundary changed (second-opinion review recommended)",
            );
            push_path(&norm);
        } else if !is_test_or_doc && file.status_kind() == DiffFileStatus::Deleted {
            if tier < UndoTier::Cleanup {
                tier = UndoTier::Cleanup;
            }
            push_reason("non-test source file deleted");
            push_path(&norm);
        }

        if !is_test_or_doc {
            non_doc_lines = non_doc_lines
                .saturating_add(file.additions)
                .saturating_add(file.deletions);
        }
    }

    if tier < UndoTier::Cleanup && (files.len() >= 8 || non_doc_lines >= 400) {
        tier = UndoTier::Cleanup;
        push_reason("broad multi-file or large diff (second-opinion review recommended)");
    }

    DiffRiskReport {
        tier,
        reasons,
        flagged_paths,
    }
}

fn has_path_segment(lower: &str, needle: &str) -> bool {
    lower.split('/').any(|seg| seg == needle)
}

fn is_doc_or_test_path(lower: &str, file_name: &str) -> bool {
    lower.ends_with(".md")
        || lower.ends_with(".txt")
        || has_path_segment(lower, "docs")
        || has_path_segment(lower, "tests")
        || has_path_segment(lower, "__tests__")
        || file_name.starts_with("test_")
        || file_name.ends_with("_test.rs")
        || file_name.ends_with(".test.ts")
        || file_name.ends_with(".test.js")
        || file_name.ends_with(".spec.ts")
        || file_name.ends_with(".spec.js")
        || file_name == "tests.rs"
}

fn is_no_undo_path(lower: &str, file_name: &str) -> bool {
    // Migrations
    if has_path_segment(lower, "migrations")
        || lower.contains("alembic/versions/")
        || lower.contains("prisma/migrations/")
        || (file_name.starts_with("migration") && file_name.ends_with(".sql"))
        || file_name.contains(".migration.")
    {
        return true;
    }
    // Secrets / keys / env files (excluding templates)
    let is_env_template = file_name.ends_with(".example")
        || file_name.ends_with(".sample")
        || file_name.ends_with(".template");
    if (!is_env_template && (file_name == ".env" || file_name.starts_with(".env.")))
        || file_name.ends_with(".pem")
        || file_name.ends_with(".key")
        || file_name.ends_with(".p12")
        || file_name.starts_with("id_rsa")
        || file_name.starts_with("id_ed25519")
        || file_name.starts_with("secrets.")
        || file_name.starts_with("credentials.")
    {
        return true;
    }
    // Deploy / infra / system install hooks
    if has_path_segment(lower, "terraform")
        || has_path_segment(lower, "k8s")
        || has_path_segment(lower, "helm")
        || has_path_segment(lower, "deploy")
        || has_path_segment(lower, "launchagents")
        || lower.starts_with(".github/workflows/")
        || lower.contains("/.github/workflows/")
        || file_name.ends_with(".tf")
        || file_name.ends_with(".plist")
        || file_name == "dockerfile"
        || file_name.starts_with("docker-compose")
        || lower.starts_with("scripts/install-")
        || lower.starts_with("scripts/deploy")
        || lower.starts_with("scripts/release")
    {
        return true;
    }
    false
}

fn is_cleanup_path(lower: &str, file_name: &str) -> bool {
    if is_doc_or_test_path(lower, file_name) {
        return false;
    }
    let sensitive_stem = [
        "auth",
        "security",
        "privacy",
        "permission",
        "oauth",
        "jwt",
        "crypto",
        "rbac",
    ];
    if sensitive_stem
        .iter()
        .any(|kw| file_name.contains(kw) || has_path_segment(lower, kw))
    {
        return true;
    }
    if file_name == "schema.sql"
        || file_name == "schema.prisma"
        || lower.starts_with("crates/store/")
        || has_path_segment(lower, "db")
    {
        return true;
    }
    matches!(
        file_name,
        "cargo.toml"
            | "cargo.lock"
            | "package.json"
            | "package-lock.json"
            | "pnpm-lock.yaml"
            | "pyproject.toml"
            | "go.mod"
            | "makefile"
    )
}

fn has_destructive_sql_addition(patch: &str) -> bool {
    for line in patch.lines() {
        let Some(added) = line.strip_prefix('+') else {
            continue;
        };
        if added.starts_with("++") {
            continue;
        }
        let upper = added.to_ascii_uppercase();
        if upper.contains("DROP TABLE")
            || upper.contains("DROP COLUMN")
            || upper.contains("TRUNCATE ")
            || upper.contains("DELETE FROM")
        {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffFileStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    Untracked,
    Other(String),
}

impl DiffFileStatus {
    pub fn from_git_status(status: &str) -> Self {
        let trimmed = status.trim();
        if trimmed.eq_ignore_ascii_case("A") || trimmed.eq_ignore_ascii_case("added") {
            Self::Added
        } else if trimmed.eq_ignore_ascii_case("M") || trimmed.eq_ignore_ascii_case("modified") {
            Self::Modified
        } else if trimmed.eq_ignore_ascii_case("D") || trimmed.eq_ignore_ascii_case("deleted") {
            Self::Deleted
        } else if trimmed.eq_ignore_ascii_case("??") || trimmed.eq_ignore_ascii_case("untracked") {
            Self::Untracked
        } else if trimmed.starts_with('R') || trimmed.eq_ignore_ascii_case("renamed") {
            Self::Renamed
        } else if trimmed.starts_with('C') || trimmed.eq_ignore_ascii_case("copied") {
            Self::Copied
        } else {
            Self::Other(status.to_owned())
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffFile {
    pub path: String,
    pub status: String,
    pub additions: usize,
    pub deletions: usize,
    pub patch: String,
}

impl DiffFile {
    pub fn status_kind(&self) -> DiffFileStatus {
        DiffFileStatus::from_git_status(&self.status)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffSummary {
    pub workspace_path: PathBuf,
    pub git_managed: bool,
    pub branch: Option<String>,
    pub clean: bool,
    pub total_additions: usize,
    pub total_deletions: usize,
    pub files: Vec<DiffFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<DiffRiskReport>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthMethod {
    LocalOnly,
    Bearer,
    Tailscale,
    CloudflareAccess,
    InternalMcp,
}

impl AuthMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LocalOnly => "local-only",
            Self::Bearer => "bearer",
            Self::Tailscale => "tailscale",
            Self::CloudflareAccess => "cloudflare-access",
            Self::InternalMcp => "internal-mcp",
        }
    }
}

impl std::fmt::Display for AuthMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthIdentity {
    pub subject: String,
    pub email: Option<String>,
    pub method: AuthMethod,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderHealth {
    pub provider: ProviderId,
    pub available: bool,
    pub binary_path: Option<PathBuf>,
    pub version: Option<String>,
    pub models: Vec<ModelSpec>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessPolicy {
    #[default]
    Auto,
    Freehand,
    Standard,
}

impl HarnessPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Freehand => "freehand",
            Self::Standard => "standard",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessKind {
    Freehand,
    #[default]
    Standard,
}

impl HarnessKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Freehand => "freehand",
            Self::Standard => "standard",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpToolProfile {
    #[default]
    Base,
    Worker,
    Orchestrator,
}

impl McpToolProfile {
    pub const BASE_TOOLS: &'static [&'static str] =
        &["code_index", "code_slice", "code_grep", "code_diff"];

    pub const WORKER_TOOLS: &'static [&'static str] = &[
        "swarm_status",
        "swarm_post_message",
        "swarm_read_board",
        "code_index",
        "code_slice",
        "code_grep",
        "code_diff",
    ];

    pub const ORCHESTRATOR_TOOLS: &'static [&'static str] = &[
        "orchestrator_capabilities",
        "pause_all",
        "swarm_status",
        "swarm_add_worker",
        "swarm_post_message",
        "swarm_read_board",
        "swarm_kill_worker",
        "delegate_task",
        "task_status",
        "task_cancel",
        "task_diff",
        "task_merge",
        "thread_list",
        "thread_read",
        "thread_send",
        "thread_fork",
        "orch_stats",
        "code_index",
        "code_slice",
        "code_grep",
        "code_diff",
        "compaction_econ",
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Worker => "worker",
            Self::Orchestrator => "orchestrator",
        }
    }

    pub fn allowed_tools(self) -> &'static [&'static str] {
        match self {
            Self::Base => Self::BASE_TOOLS,
            Self::Worker => Self::WORKER_TOOLS,
            Self::Orchestrator => Self::ORCHESTRATOR_TOOLS,
        }
    }

    pub fn allows_tool(self, name: &str) -> bool {
        self.allowed_tools().contains(&name)
    }

    /// Internal t3rs MCP tools pre-approved when approvals are relayed.
    /// Derived from the same canonical profile table as tool listing and authorization.
    pub fn preapproved_tools(self, mode: RuntimeMode) -> Vec<&'static str> {
        match self {
            Self::Base => Self::BASE_TOOLS.to_vec(),
            Self::Worker => Self::WORKER_TOOLS.to_vec(),
            Self::Orchestrator => Self::ORCHESTRATOR_TOOLS
                .iter()
                .copied()
                .filter(|&name| {
                    name != "pause_all"
                        && (name != "task_merge" || mode == RuntimeMode::AutoAcceptEdits)
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpInjectionSpec {
    pub binary_path: PathBuf,
    pub server_url: String,
    pub internal_token: String,
    pub thread_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cua_binary_path: Option<PathBuf>,
    #[serde(default)]
    pub computer_use_enabled: bool,
    #[serde(default)]
    pub tool_profile: McpToolProfile,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_selection_roundtrip() {
        let sel = ModelSelection {
            provider: ProviderId::Codex,
            model: "gpt-6-luna".into(),
            effort: Some("high".into()),
            agent: None,
        };
        let json = serde_json::to_string(&sel).unwrap();
        let back: ModelSelection = serde_json::from_str(&json).unwrap();
        assert_eq!(sel, back);
    }

    #[test]
    fn provider_id_serialization_is_canonical_and_strict() {
        assert_eq!(
            serde_json::to_string(&ProviderId::OpenCode).unwrap(),
            "\"opencode\""
        );
        assert_eq!(ProviderId::OpenCode.as_str(), "opencode");
        assert_eq!(
            serde_json::from_str::<ProviderId>("\"opencode\"").unwrap(),
            ProviderId::OpenCode
        );
        assert_eq!(
            serde_json::to_string(&ProviderId::Antigravity).unwrap(),
            "\"antigravity\""
        );
        assert_eq!(
            serde_json::from_str::<ProviderId>("\"antigravity\"").unwrap(),
            ProviderId::Antigravity
        );
        for rejected in ["\"open-code\"", "\"future-provider\""] {
            let err = serde_json::from_str::<ProviderId>(rejected)
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("unknown provider"),
                "unexpected error for {rejected}: {err}"
            );
        }
    }

    #[test]
    fn run_phase_transitions_and_run_trigger_roundtrip() {
        assert!(RunPhase::Queued.can_transition(&RunPhase::Running));
        assert!(RunPhase::Queued.can_transition(&RunPhase::Terminal(RunOutcome::Cancelled)));
        assert!(!RunPhase::Queued.can_transition(&RunPhase::Terminal(RunOutcome::Completed)));
        assert!(RunPhase::Running.can_transition(&RunPhase::WaitingApproval));
        assert!(RunPhase::Running.can_transition(&RunPhase::RateLimited));
        assert!(RunPhase::Running.can_transition(&RunPhase::Terminal(RunOutcome::Completed)));
        assert!(RunPhase::WaitingApproval.can_transition(&RunPhase::Running));
        assert!(RunPhase::RateLimited.can_transition(&RunPhase::Queued));
        assert!(!RunPhase::Terminal(RunOutcome::Completed).can_transition(&RunPhase::Running));
        assert!(RunPhase::Terminal(RunOutcome::Completed).is_terminal());

        for trigger in [
            RunTrigger::UserMessage,
            RunTrigger::Steer,
            RunTrigger::SwarmWake,
            RunTrigger::QuotaResume,
            RunTrigger::VerifyAutoFix,
            RunTrigger::Routine,
            RunTrigger::Delegated,
            RunTrigger::Compact,
        ] {
            let json = serde_json::to_string(&trigger).unwrap();
            assert_eq!(serde_json::from_str::<RunTrigger>(&json).unwrap(), trigger);
            assert_eq!(trigger.as_str().parse::<RunTrigger>().unwrap(), trigger);
        }
    }

    #[test]
    fn classify_diff_risk_tiers_by_undo_price() {
        let one_click = classify_diff_risk(&[DiffFile {
            path: "README.md".into(),
            status: "M".into(),
            additions: 5,
            deletions: 2,
            patch: String::new(),
        }]);
        assert_eq!(one_click.tier, UndoTier::OneClick);
        assert!(one_click.flagged_paths.is_empty());

        let cleanup_auth = classify_diff_risk(&[DiffFile {
            path: "crates/server/src/auth.rs".into(),
            status: "M".into(),
            additions: 12,
            deletions: 4,
            patch: String::new(),
        }]);
        assert_eq!(cleanup_auth.tier, UndoTier::Cleanup);
        assert_eq!(
            cleanup_auth.flagged_paths,
            vec!["crates/server/src/auth.rs"]
        );

        let no_undo_migration = classify_diff_risk(&[
            DiffFile {
                path: "README.md".into(),
                status: "M".into(),
                additions: 1,
                deletions: 0,
                patch: String::new(),
            },
            DiffFile {
                path: "db/migrations/0012_drop_legacy.sql".into(),
                status: "A".into(),
                additions: 3,
                deletions: 0,
                patch: "+DROP TABLE legacy_runs;\n".into(),
            },
        ]);
        assert_eq!(no_undo_migration.tier, UndoTier::NoUndo);
        assert_eq!(
            no_undo_migration.flagged_paths,
            vec!["db/migrations/0012_drop_legacy.sql"]
        );

        let no_undo_sql = classify_diff_risk(&[DiffFile {
            path: "crates/store/src/schema.sql".into(),
            status: "M".into(),
            additions: 1,
            deletions: 0,
            patch: "+ALTER TABLE runs DROP COLUMN legacy;\n".into(),
        }]);
        assert_eq!(no_undo_sql.tier, UndoTier::NoUndo);

        let env_example = classify_diff_risk(&[DiffFile {
            path: ".env.example".into(),
            status: "M".into(),
            additions: 1,
            deletions: 0,
            patch: String::new(),
        }]);
        assert_eq!(env_example.tier, UndoTier::OneClick);

        let real_env = classify_diff_risk(&[DiffFile {
            path: ".env.production".into(),
            status: "M".into(),
            additions: 1,
            deletions: 0,
            patch: String::new(),
        }]);
        assert_eq!(real_env.tier, UndoTier::NoUndo);
    }

    #[test]
    fn mcp_tool_profile_tiers_and_preapproved_lists_stay_in_sync() {
        assert_eq!(McpToolProfile::default(), McpToolProfile::Base);
        assert_eq!(McpToolProfile::Base.allowed_tools().len(), 4);
        assert_eq!(McpToolProfile::Worker.allowed_tools().len(), 7);
        assert_eq!(McpToolProfile::Orchestrator.allowed_tools().len(), 22);
        assert!(!McpToolProfile::Worker.allows_tool("compaction_econ"));
        assert!(!McpToolProfile::Base.allows_tool("delegate_task"));
        assert!(McpToolProfile::Base.allows_tool("code_grep"));
        assert!(McpToolProfile::Orchestrator.allows_tool("compaction_econ"));

        assert!(serde_json::from_str::<McpToolProfile>("\"full\"").is_err());
        assert_eq!(
            serde_json::to_string(&McpToolProfile::Orchestrator).unwrap(),
            "\"orchestrator\""
        );
        assert_eq!(
            McpToolProfile::Base
                .preapproved_tools(RuntimeMode::ApprovalRequired)
                .len(),
            4
        );
        assert_eq!(
            McpToolProfile::Worker
                .preapproved_tools(RuntimeMode::AutoAcceptEdits)
                .len(),
            7
        );
        assert_eq!(
            McpToolProfile::Orchestrator
                .preapproved_tools(RuntimeMode::ApprovalRequired)
                .len(),
            20
        );
        assert_eq!(
            McpToolProfile::Orchestrator
                .preapproved_tools(RuntimeMode::AutoAcceptEdits)
                .len(),
            21
        );
    }

    #[test]
    fn harness_policy_and_kind_defaults_and_serde_roundtrip() {
        assert_eq!(HarnessPolicy::default(), HarnessPolicy::Auto);
        assert_eq!(HarnessKind::default(), HarnessKind::Standard);
        for (policy, wire) in [
            (HarnessPolicy::Auto, "\"auto\""),
            (HarnessPolicy::Freehand, "\"freehand\""),
            (HarnessPolicy::Standard, "\"standard\""),
        ] {
            assert_eq!(serde_json::to_string(&policy).unwrap(), wire);
            assert_eq!(serde_json::from_str::<HarnessPolicy>(wire).unwrap(), policy);
        }
        for (kind, wire) in [
            (HarnessKind::Freehand, "\"freehand\""),
            (HarnessKind::Standard, "\"standard\""),
        ] {
            assert_eq!(serde_json::to_string(&kind).unwrap(), wire);
            assert_eq!(serde_json::from_str::<HarnessKind>(wire).unwrap(), kind);
        }
    }

    #[test]
    fn structured_handoff_validates_and_formats_compactly() {
        let valid = StructuredHandoff {
            status: "done".into(),
            facts: vec!["Added annotations".into(), "Wired cache".into()],
            evidence: vec!["cargo test -p t3-mcp passed".into()],
            uncertainties: vec!["None".into()],
            files: vec!["crates/mcp/src/lib.rs".into()],
            next_action: "Request review".into(),
        };
        valid.validate().unwrap();
        let compact = valid.format_compact();
        assert!(compact.contains("status: done"));
        assert!(compact.contains("facts: Added annotations; Wired cache"));
        assert!(compact.contains("evidence: cargo test -p t3-mcp passed"));
        assert!(compact.contains("uncertainties: None"));
        assert!(compact.contains("files: crates/mcp/src/lib.rs"));
        assert!(compact.contains("next_action: Request review"));

        let missing_evidence = StructuredHandoff {
            status: "done".into(),
            facts: vec![],
            evidence: vec![],
            uncertainties: vec![],
            files: vec![],
            next_action: "merge".into(),
        };
        assert!(missing_evidence.validate().is_err());

        let empty_status = StructuredHandoff {
            status: "   ".into(),
            facts: vec!["fact".into()],
            evidence: vec![],
            uncertainties: vec![],
            files: vec![],
            next_action: "merge".into(),
        };
        assert!(empty_status.validate().is_err());
    }

    #[test]
    fn swarm_worker_role_defaults_to_worker_and_roundtrips() {
        assert_eq!(SwarmWorkerRole::default(), SwarmWorkerRole::Worker);
        assert_eq!(SwarmWorkerRole::Worker.as_str(), "worker");
        assert_eq!(SwarmWorkerRole::Reviewer.as_str(), "reviewer");
        let spec: SwarmWorkerSpec =
            serde_json::from_str(r#"{"name":"coder","brief":"implement"}"#).unwrap();
        assert_eq!(spec.role, SwarmWorkerRole::Worker);
        let rev: SwarmWorkerSpec =
            serde_json::from_str(r#"{"name":"auditor","brief":"review","role":"reviewer"}"#)
                .unwrap();
        assert_eq!(rev.role, SwarmWorkerRole::Reviewer);
    }

    #[test]
    fn finite_enums_preserve_wire_json_compatibility() {
        for (role, wire) in [
            (SwarmRole::Coordinator, "\"coordinator\""),
            (SwarmRole::Worker, "\"worker\""),
            (SwarmRole::Reviewer, "\"reviewer\""),
        ] {
            assert_eq!(serde_json::to_string(&role).unwrap(), wire);
            assert_eq!(serde_json::from_str::<SwarmRole>(wire).unwrap(), role);
            assert_eq!(role.as_str().parse::<SwarmRole>().unwrap(), role);
        }
        for (state, wire) in [
            (SwarmMemberState::Waiting, "\"waiting\""),
            (SwarmMemberState::Working, "\"working\""),
            (SwarmMemberState::Killed, "\"killed\""),
        ] {
            assert_eq!(serde_json::to_string(&state).unwrap(), wire);
            assert_eq!(
                serde_json::from_str::<SwarmMemberState>(wire).unwrap(),
                state
            );
            assert_eq!(state.as_str().parse::<SwarmMemberState>().unwrap(), state);
        }
        for (kind, wire) in [
            (PendingRequestKind::ToolApproval, "\"tool_approval\""),
            (PendingRequestKind::UserQuestion, "\"user_question\""),
        ] {
            assert_eq!(serde_json::to_string(&kind).unwrap(), wire);
            assert_eq!(
                serde_json::from_str::<PendingRequestKind>(wire).unwrap(),
                kind
            );
        }
        for (method, wire) in [
            (AuthMethod::LocalOnly, "\"local-only\""),
            (AuthMethod::Bearer, "\"bearer\""),
            (AuthMethod::Tailscale, "\"tailscale\""),
            (AuthMethod::CloudflareAccess, "\"cloudflare-access\""),
            (AuthMethod::InternalMcp, "\"internal-mcp\""),
        ] {
            assert_eq!(serde_json::to_string(&method).unwrap(), wire);
            assert_eq!(serde_json::from_str::<AuthMethod>(wire).unwrap(), method);
        }
        assert_eq!(
            DiffFileStatus::from_git_status("D"),
            DiffFileStatus::Deleted
        );
        assert_eq!(
            DiffFileStatus::from_git_status("??"),
            DiffFileStatus::Untracked
        );
        assert_eq!(
            DiffFileStatus::from_git_status("R100"),
            DiffFileStatus::Renamed
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmRole {
    Coordinator,
    #[default]
    Worker,
    Reviewer,
}

impl SwarmRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Coordinator => "coordinator",
            Self::Worker => "worker",
            Self::Reviewer => "reviewer",
        }
    }
}

impl std::fmt::Display for SwarmRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for SwarmRole {
    type Err = crate::CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "coordinator" => Ok(Self::Coordinator),
            "worker" => Ok(Self::Worker),
            "reviewer" => Ok(Self::Reviewer),
            _ => Err(crate::CoreError::InvalidArgument(format!(
                "unknown swarm role '{s}'"
            ))),
        }
    }
}

impl From<SwarmWorkerRole> for SwarmRole {
    fn from(role: SwarmWorkerRole) -> Self {
        match role {
            SwarmWorkerRole::Worker => Self::Worker,
            SwarmWorkerRole::Reviewer => Self::Reviewer,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmMemberState {
    #[default]
    Waiting,
    Working,
    Killed,
}

impl SwarmMemberState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Working => "working",
            Self::Killed => "killed",
        }
    }
}

impl std::fmt::Display for SwarmMemberState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for SwarmMemberState {
    type Err = crate::CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "waiting" => Ok(Self::Waiting),
            "working" => Ok(Self::Working),
            "killed" => Ok(Self::Killed),
            _ => Err(crate::CoreError::InvalidArgument(format!(
                "unknown swarm member state '{s}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmMember {
    pub board_id: Uuid,
    pub name: String,
    pub thread_id: Uuid,
    pub provider: ProviderId,
    pub model: String,
    pub effort: Option<String>,
    pub state: SwarmMemberState,
    pub role: SwarmRole,
    pub last_read_seq: i64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmMessage {
    pub seq: i64,
    pub board_id: Uuid,
    pub sender: String,
    pub text: String,
    pub mentions: Vec<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmBoardSnapshot {
    pub board_id: Uuid,
    pub coordinator_thread_id: Uuid,
    pub title: String,
    pub members: Vec<SwarmMember>,
    /// Recent messages. Use the board reader to retrieve earlier messages.
    pub messages: Vec<SwarmMessage>,
    pub head_seq: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmWorkerRole {
    #[default]
    Worker,
    Reviewer,
}

impl SwarmWorkerRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Worker => "worker",
            Self::Reviewer => "reviewer",
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct SwarmWorkerSpec {
    pub name: String,
    pub brief: String,
    pub provider: Option<ProviderId>,
    pub model: Option<String>,
    pub effort: Option<String>,
    #[serde(default)]
    pub isolation: IsolationMode,
    #[serde(default)]
    pub role: SwarmWorkerRole,
}
