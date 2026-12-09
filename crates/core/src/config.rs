use crate::types::{FollowUpBehavior, HarnessPolicy, ModelSelection, ProviderId};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use thiserror::Error;
use url::Url;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("Cloudflare Access auth requires non-empty team_domain and audience")]
    InvalidCloudflareAccess,
    #[error("Cloudflare Access JWKS requires HTTPS or an explicit HTTP loopback URL")]
    InvalidJwksUrl,
    #[error("Tailscale auth requires at least one explicit --tailscale-login")]
    EmptyTailscaleAllowlist,
    #[error("Bearer auth requires a non-empty token of at least 16 bytes")]
    InvalidBearerToken,
    #[error("Non-loopback bind ({host}) is not allowed with auth mode '{mode}'")]
    UnsafeBindForAuth { host: String, mode: String },
    #[error("Invalid runtime setting '{field}': {reason}")]
    InvalidRuntimeSetting { field: &'static str, reason: String },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "kebab-case")]
pub enum AuthConfig {
    /// Only accepts connections from loopback (127.0.0.1 / ::1).
    #[default]
    LocalOnly,
    /// Requires `Authorization: Bearer <token>` or `?token=<token>` (for WS).
    Bearer { token: String },
    /// Validates `Tailscale-User-Login` header, strictly from loopback proxy only.
    Tailscale {
        #[serde(default)]
        allowed_logins: Vec<String>,
    },
    /// Validates Cloudflare Access RS256 JWT from `Cf-Access-Jwt-Assertion` header
    /// or `CF_Authorization` cookie using team JWKS endpoint.
    CloudflareAccess {
        /// e.g. "myteam.cloudflareaccess.com"
        team_domain: String,
        /// Cloudflare Access Application Audience (AUD) tag
        audience: String,
        /// Optional email allowlist; empty means any valid email in the Access policy
        #[serde(default)]
        allowed_emails: Vec<String>,
        /// Optional override JWKS URL (for tests / custom certs endpoint)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        jwks_url_override: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderBinaryConfig {
    pub claude_bin: PathBuf,
    pub codex_bin: PathBuf,
    pub opencode_bin: PathBuf,
    #[serde(default = "default_antigravity_bin")]
    pub antigravity_bin: PathBuf,
    /// Optional path to the SwiftCUA `cua` CLI binary for macOS Computer Use MCP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cua_bin: Option<PathBuf>,
}

fn default_antigravity_bin() -> PathBuf {
    PathBuf::from("/opt/homebrew/bin/agy")
}

impl Default for ProviderBinaryConfig {
    fn default() -> Self {
        Self {
            claude_bin: PathBuf::from("/opt/homebrew/bin/claude"),
            codex_bin: PathBuf::from("/opt/homebrew/bin/codex"),
            opencode_bin: PathBuf::from("/opt/homebrew/bin/opencode"),
            antigravity_bin: default_antigravity_bin(),
            cua_bin: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageConfig {
    /// Compress TurnItem JSON payloads larger than this threshold (bytes).
    pub zstd_threshold_bytes: usize,
    /// zstd compression level (1..=19, default 3 for fast laptop speed).
    pub zstd_level: i32,
    /// Hard truncate single raw tool output blobs above this size (bytes) before compression.
    pub max_payload_bytes: usize,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            zstd_threshold_bytes: 4096,
            zstd_level: 3,
            max_payload_bytes: 4 * 1024 * 1024,
        }
    }
}

pub const MAX_VERIFY_AUTO_FIXES: u32 = 10;
pub const MAX_RATE_LIMIT_RETRIES: u32 = 2;

fn default_verify_max_auto_fixes() -> u32 {
    2
}

/// Safe subset of `ServerConfig` that may be mutated live at runtime via the API/UI.
/// Security-critical fields (`auth`, `host`, `port`, `data_dir`, `providers`, `storage`,
/// `enabled_providers`) are intentionally excluded and require editing `config.toml` + restart.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RuntimeSettings {
    pub default_model: ModelSelection,
    pub follow_up_behavior: FollowUpBehavior,
    pub auto_resume_limited_threads: bool,
    pub rate_limit_max_retries: u32,
    pub fallback_models: Vec<ModelSelection>,
    pub verify_max_auto_fixes: u32,
    pub auto_compact_enabled: bool,
    #[serde(default)]
    pub harness_policy: HarnessPolicy,
    /// Opt-in per-run T3 MCP injection for the Antigravity CLI.
    pub antigravity_mcp_enabled: bool,
}

impl Default for RuntimeSettings {
    fn default() -> Self {
        Self {
            default_model: ModelSelection::default(),
            follow_up_behavior: FollowUpBehavior::Steer,
            auto_resume_limited_threads: true,
            rate_limit_max_retries: 2,
            fallback_models: Vec::new(),
            verify_max_auto_fixes: default_verify_max_auto_fixes(),
            auto_compact_enabled: false,
            harness_policy: HarnessPolicy::Auto,
            antigravity_mcp_enabled: false,
        }
    }
}

/// Partial update payload for `RuntimeSettings`. Only `Some(...)` fields are modified.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct RuntimeSettingsPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<ModelSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_up_behavior: Option<FollowUpBehavior>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_resume_limited_threads: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_max_retries: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_models: Option<Vec<ModelSelection>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_max_auto_fixes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_policy: Option<HarnessPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antigravity_mcp_enabled: Option<bool>,
}

impl RuntimeSettings {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.default_model.model.trim().is_empty() {
            return Err(ConfigError::InvalidRuntimeSetting {
                field: "default_model.model",
                reason: "must not be empty".into(),
            });
        }
        for (idx, fallback) in self.fallback_models.iter().enumerate() {
            if fallback.model.trim().is_empty() {
                return Err(ConfigError::InvalidRuntimeSetting {
                    field: "fallback_models",
                    reason: format!("entry {idx} model must not be empty"),
                });
            }
        }
        if self.verify_max_auto_fixes > MAX_VERIFY_AUTO_FIXES {
            return Err(ConfigError::InvalidRuntimeSetting {
                field: "verify_max_auto_fixes",
                reason: format!("must be <= {MAX_VERIFY_AUTO_FIXES}"),
            });
        }
        if self.rate_limit_max_retries > MAX_RATE_LIMIT_RETRIES {
            return Err(ConfigError::InvalidRuntimeSetting {
                field: "rate_limit_max_retries",
                reason: format!("must be <= {MAX_RATE_LIMIT_RETRIES}"),
            });
        }
        Ok(())
    }

    /// Atomically applies `patch` after validating all updated fields.
    /// On error, `self` is left completely unchanged.
    pub fn apply_patch(&mut self, patch: RuntimeSettingsPatch) -> Result<(), ConfigError> {
        let mut candidate = self.clone();
        if let Some(default_model) = patch.default_model {
            candidate.default_model = default_model;
        }
        if let Some(follow_up_behavior) = patch.follow_up_behavior {
            candidate.follow_up_behavior = follow_up_behavior;
        }
        if let Some(auto_resume_limited_threads) = patch.auto_resume_limited_threads {
            candidate.auto_resume_limited_threads = auto_resume_limited_threads;
        }
        if let Some(rate_limit_max_retries) = patch.rate_limit_max_retries {
            candidate.rate_limit_max_retries = rate_limit_max_retries;
        }
        if let Some(fallback_models) = patch.fallback_models {
            candidate.fallback_models = fallback_models;
        }
        if let Some(verify_max_auto_fixes) = patch.verify_max_auto_fixes {
            candidate.verify_max_auto_fixes = verify_max_auto_fixes;
        }
        if let Some(auto_compact_enabled) = patch.auto_compact_enabled {
            candidate.auto_compact_enabled = auto_compact_enabled;
        }
        if let Some(harness_policy) = patch.harness_policy {
            candidate.harness_policy = harness_policy;
        }
        if let Some(antigravity_mcp_enabled) = patch.antigravity_mcp_enabled {
            candidate.antigravity_mcp_enabled = antigravity_mcp_enabled;
        }
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub data_dir: PathBuf,
    pub auth: AuthConfig,
    pub providers: ProviderBinaryConfig,
    pub storage: StorageConfig,
    pub default_model: ModelSelection,
    pub follow_up_behavior: FollowUpBehavior,
    pub auto_resume_limited_threads: bool,
    pub rate_limit_max_retries: u32,
    pub enabled_providers: Vec<ProviderId>,
    /// Ordered fallback models to try after a hard rate limit or quota exhaustion.
    #[serde(default)]
    pub fallback_models: Vec<ModelSelection>,
    /// Maximum automatic fix attempts when a project's verify command fails.
    #[serde(default = "default_verify_max_auto_fixes")]
    pub verify_max_auto_fixes: u32,
    /// Opt-in automatic context compaction before turns when utilization and economics qualify.
    #[serde(default)]
    pub auto_compact_enabled: bool,
    /// Dual-harness policy (`auto`, `freehand`, or `standard`).
    #[serde(default)]
    pub harness_policy: HarnessPolicy,
    /// Opt-in SwiftCUA macOS Computer Use MCP injection (`cua mcp`) for supported providers.
    #[serde(default)]
    pub computer_use_enabled: bool,
    /// Opt-in T3 MCP injection for Antigravity CLI runs.
    #[serde(default)]
    pub antigravity_mcp_enabled: bool,
    /// An absolute path to a local task-board helper that emits a JSON snapshot.
    #[serde(default)]
    pub task_board_helper: Option<PathBuf>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        let data_dir = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".t3-rs");
        Self {
            host: "127.0.0.1".to_string(),
            port: 3774,
            data_dir,
            auth: AuthConfig::LocalOnly,
            providers: ProviderBinaryConfig::default(),
            storage: StorageConfig::default(),
            default_model: ModelSelection::default(),
            follow_up_behavior: FollowUpBehavior::Steer,
            auto_resume_limited_threads: true,
            rate_limit_max_retries: 2,
            enabled_providers: vec![
                ProviderId::Claude,
                ProviderId::Codex,
                ProviderId::Antigravity,
                ProviderId::OpenCode,
            ],
            fallback_models: Vec::new(),
            verify_max_auto_fixes: default_verify_max_auto_fixes(),
            auto_compact_enabled: false,
            harness_policy: HarnessPolicy::Auto,
            computer_use_enabled: false,
            antigravity_mcp_enabled: false,
            task_board_helper: None,
        }
    }
}

impl ServerConfig {
    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("state.sqlite")
    }

    pub fn attachments_dir(&self) -> PathBuf {
        self.data_dir.join("attachments")
    }

    pub fn worktrees_dir(&self) -> PathBuf {
        self.data_dir.join("worktrees")
    }

    pub fn runtime_settings_path(&self) -> PathBuf {
        self.data_dir.join("runtime_settings.json")
    }

    pub fn runtime_settings(&self) -> RuntimeSettings {
        RuntimeSettings {
            default_model: self.default_model.clone(),
            follow_up_behavior: self.follow_up_behavior,
            auto_resume_limited_threads: self.auto_resume_limited_threads,
            rate_limit_max_retries: self.rate_limit_max_retries,
            fallback_models: self.fallback_models.clone(),
            verify_max_auto_fixes: self.verify_max_auto_fixes,
            auto_compact_enabled: self.auto_compact_enabled,
            harness_policy: self.harness_policy,
            antigravity_mcp_enabled: self.antigravity_mcp_enabled,
        }
    }

    pub fn apply_runtime_settings(&mut self, s: &RuntimeSettings) {
        self.default_model = s.default_model.clone();
        self.follow_up_behavior = s.follow_up_behavior;
        self.auto_resume_limited_threads = s.auto_resume_limited_threads;
        self.rate_limit_max_retries = s.rate_limit_max_retries;
        self.fallback_models = s.fallback_models.clone();
        self.verify_max_auto_fixes = s.verify_max_auto_fixes;
        self.auto_compact_enabled = s.auto_compact_enabled;
        self.harness_policy = s.harness_policy;
        self.antigravity_mcp_enabled = s.antigravity_mcp_enabled;
    }

    pub fn resolved_cua_bin(&self) -> Option<PathBuf> {
        if let Some(path) = &self.providers.cua_bin {
            return Some(path.clone());
        }
        let default_path = std::env::var_os("HOME")
            .map(PathBuf::from)?
            .join("Applications/SwiftCUA.app/Contents/MacOS/cua");
        default_path.exists().then_some(default_path)
    }

    pub fn is_loopback_host(&self) -> bool {
        matches!(self.host.as_str(), "127.0.0.1" | "::1" | "localhost")
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let validate_provider = |provider: &ProviderId| {
            if let ProviderId::Unknown(value) = provider {
                return Err(ConfigError::InvalidRuntimeSetting {
                    field: "provider",
                    reason: format!("unknown provider '{value}'"),
                });
            }
            Ok(())
        };
        validate_provider(&self.default_model.provider)?;
        for provider in &self.enabled_providers {
            validate_provider(provider)?;
        }
        for selection in &self.fallback_models {
            validate_provider(&selection.provider)?;
        }
        match &self.auth {
            AuthConfig::LocalOnly => {
                if !self.is_loopback_host() {
                    return Err(ConfigError::UnsafeBindForAuth {
                        host: self.host.clone(),
                        mode: "local-only".into(),
                    });
                }
            }
            AuthConfig::Tailscale { allowed_logins } => {
                if !self.is_loopback_host() {
                    return Err(ConfigError::UnsafeBindForAuth {
                        host: self.host.clone(),
                        mode: "tailscale".into(),
                    });
                }
                if allowed_logins.iter().all(|login| login.trim().is_empty()) {
                    return Err(ConfigError::EmptyTailscaleAllowlist);
                }
            }
            AuthConfig::Bearer { token } => {
                if token.trim().len() < 16
                    || token != token.trim()
                    || token.chars().any(char::is_control)
                {
                    return Err(ConfigError::InvalidBearerToken);
                }
            }
            AuthConfig::CloudflareAccess {
                team_domain,
                audience,
                jwks_url_override,
                ..
            } => {
                if validate_cloudflare_team_domain(team_domain).is_err()
                    || audience.trim().is_empty()
                {
                    return Err(ConfigError::InvalidCloudflareAccess);
                }
                if let Some(url) = jwks_url_override {
                    parse_jwks_override(url)?;
                }
            }
        }
        Ok(())
    }

    /// Returns the exact set of outbound URL prefixes permitted by this configuration.
    /// Strict zero-telemetry invariant: empty unless Cloudflare Access auth is enabled.
    pub fn allowed_outbound_urls(&self) -> Vec<String> {
        match &self.auth {
            AuthConfig::CloudflareAccess {
                team_domain,
                jwks_url_override,
                ..
            } => {
                if let Some(override_url) = jwks_url_override {
                    vec![override_url.clone()]
                } else {
                    let domain = team_domain
                        .trim_start_matches("https://")
                        .trim_start_matches("http://")
                        .trim_end_matches('/');
                    vec![format!("https://{domain}/cdn-cgi/access/certs")]
                }
            }
            _ => Vec::new(),
        }
    }
}

fn validate_cloudflare_team_domain(team_domain: &str) -> Result<(), ConfigError> {
    if team_domain.is_empty() || team_domain.chars().any(char::is_whitespace) {
        return Err(ConfigError::InvalidCloudflareAccess);
    }
    let candidate = if team_domain.contains("://") {
        if !team_domain.starts_with("https://") {
            return Err(ConfigError::InvalidCloudflareAccess);
        }
        team_domain.to_owned()
    } else {
        format!("https://{team_domain}")
    };
    let url = Url::parse(&candidate).map_err(|_| ConfigError::InvalidCloudflareAccess)?;
    if url.scheme() != "https"
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || !(url.path().is_empty() || url.path() == "/")
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(ConfigError::InvalidCloudflareAccess);
    }
    Ok(())
}

pub fn parse_jwks_override(value: &str) -> Result<Url, ConfigError> {
    let url = Url::parse(value).map_err(|_| ConfigError::InvalidJwksUrl)?;
    if !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(ConfigError::InvalidJwksUrl);
    }
    if url.scheme() == "https" {
        return Ok(url);
    }
    // The URL parser normalizes alternate IPv4 spellings. Check the original authority.
    let literal_loopback = value.split_once("://").is_some_and(|(_, rest)| {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        ["localhost", "127.0.0.1", "[::1]"].iter().any(|host| {
            authority.eq_ignore_ascii_case(host)
                || authority.rsplit_once(':').is_some_and(|(name, port)| {
                    name.eq_ignore_ascii_case(host) && port.parse::<u16>().is_ok()
                })
        })
    });
    if url.scheme() == "http" && literal_loopback {
        Ok(url)
    } else {
        Err(ConfigError::InvalidJwksUrl)
    }
}

/// Create missing directories with access limited to the current user.
pub fn create_private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_selections_decode_and_runtime_mcp_opt_in_defaults_off() {
        let selection: ModelSelection =
            serde_json::from_str(r#"{"provider":"antigravity","model":"legacy-model"}"#).unwrap();
        assert_eq!(selection.provider, ProviderId::Antigravity);
        assert_eq!(selection.provider.as_str(), "antigravity");

        let patch: RuntimeSettingsPatch = serde_json::from_str(
            r#"{"antigravity_mcp_enabled":true,"antigravity_quota_probe":true}"#,
        )
        .unwrap();
        assert_eq!(patch.antigravity_mcp_enabled, Some(true));
        assert_eq!(patch.rate_limit_max_retries, None);
        let mut settings = RuntimeSettings::default();
        assert!(!settings.antigravity_mcp_enabled);
        settings.apply_patch(patch).unwrap();
        assert!(settings.antigravity_mcp_enabled);
    }

    #[test]
    fn config_rejects_unknown_providers_and_accepts_antigravity() {
        let config = ServerConfig {
            enabled_providers: vec![ProviderId::Unknown("future-provider".into())],
            ..ServerConfig::default()
        };
        assert!(
            config
                .validate()
                .unwrap_err()
                .to_string()
                .contains("unknown provider")
        );

        let antigravity_config = ServerConfig {
            enabled_providers: vec![ProviderId::Antigravity],
            default_model: ModelSelection {
                provider: ProviderId::Antigravity,
                ..ModelSelection::default()
            },
            ..ServerConfig::default()
        };
        assert!(antigravity_config.validate().is_ok());
    }

    #[test]
    fn default_config_is_valid_and_zero_outbound() {
        let cfg = ServerConfig::default();
        assert!(cfg.validate().is_ok());
        assert!(cfg.allowed_outbound_urls().is_empty());
        assert!(cfg.enabled_providers.contains(&ProviderId::Antigravity));
        assert_eq!(
            cfg.providers.antigravity_bin,
            PathBuf::from("/opt/homebrew/bin/agy")
        );
    }

    #[test]
    fn provider_binary_config_defaults_antigravity_for_existing_configs() {
        let config: ProviderBinaryConfig = serde_json::from_str(
            r#"{"claude_bin":"claude","codex_bin":"codex","opencode_bin":"opencode"}"#,
        )
        .unwrap();
        assert_eq!(
            config.antigravity_bin,
            PathBuf::from("/opt/homebrew/bin/agy")
        );
    }

    #[test]
    fn tailscale_rejects_non_loopback_bind() {
        let cfg = ServerConfig {
            host: "0.0.0.0".into(),
            auth: AuthConfig::Tailscale {
                allowed_logins: vec![],
            },
            ..Default::default()
        };
        assert!(matches!(
            cfg.validate(),
            Err(ConfigError::UnsafeBindForAuth { .. })
        ));
    }

    #[test]
    fn cloudflare_access_allows_only_jwks_url() {
        let cfg = ServerConfig {
            auth: AuthConfig::CloudflareAccess {
                team_domain: "myteam.cloudflareaccess.com".into(),
                audience: "aud-123".into(),
                allowed_emails: vec!["me@example.com".into()],
                jwks_url_override: None,
            },
            ..Default::default()
        };
        assert!(cfg.validate().is_ok());
        assert_eq!(
            cfg.allowed_outbound_urls(),
            vec!["https://myteam.cloudflareaccess.com/cdn-cgi/access/certs"]
        );
    }

    #[test]
    fn jwks_override_requires_https_or_literal_http_loopback() {
        for (url, allowed) in [
            ("https://team.example.test/certs", true),
            ("http://localhost:8000/certs", true),
            ("http://127.0.0.1/certs", true),
            ("http://[::1]:8000/certs", true),
            ("http://team.example.test/certs", false),
            ("http://localhost.example.test/certs", false),
            ("http://127.0.0.2/certs", false),
            ("http://127.1/certs", false),
            ("http://localhost@example.test/certs", false),
            ("file:///certs", false),
        ] {
            let cfg = ServerConfig {
                auth: AuthConfig::CloudflareAccess {
                    team_domain: "team.example.test".into(),
                    audience: "fixture".into(),
                    allowed_emails: vec![],
                    jwks_url_override: Some(url.into()),
                },
                ..Default::default()
            };
            assert_eq!(cfg.validate().is_ok(), allowed, "{url}");
        }
    }

    #[test]
    fn omitted_tier4_fields_deserialize_to_defaults() {
        let mut json = serde_json::to_value(ServerConfig::default()).unwrap();
        let obj = json.as_object_mut().unwrap();
        obj.remove("fallback_models");
        obj.remove("verify_max_auto_fixes");

        let parsed: ServerConfig = serde_json::from_value(json).unwrap();
        assert!(parsed.fallback_models.is_empty());
        assert_eq!(parsed.verify_max_auto_fixes, 2);

        let defaults = ServerConfig::default();
        assert!(defaults.fallback_models.is_empty());
        assert_eq!(defaults.verify_max_auto_fixes, 2);
        assert!(!defaults.auto_compact_enabled);
        assert!(!parsed.auto_compact_enabled);
    }

    #[test]
    fn server_config_runtime_settings_roundtrip_preserves_immutable_fields() {
        let mut cfg = ServerConfig {
            host: "0.0.0.0".into(),
            port: 9001,
            data_dir: PathBuf::from("/tmp/custom-t3-data"),
            auth: AuthConfig::Bearer {
                token: "super-secret-token-123456".into(),
            },
            ..Default::default()
        };
        let orig_claude_bin = cfg.providers.claude_bin.clone();
        let orig_enabled = cfg.enabled_providers.clone();

        let mut rt = cfg.runtime_settings();
        assert_eq!(rt, RuntimeSettings::default());

        rt.apply_patch(RuntimeSettingsPatch {
            default_model: Some(ModelSelection {
                provider: ProviderId::Codex,
                model: "gpt-6.2-sol".into(),
                effort: Some("medium".into()),
                agent: None,
            }),
            follow_up_behavior: Some(FollowUpBehavior::Queue),
            auto_resume_limited_threads: Some(false),
            rate_limit_max_retries: Some(2),
            fallback_models: Some(vec![ModelSelection {
                provider: ProviderId::Claude,
                model: "claude-sonnet-5-5".into(),
                effort: None,
                agent: None,
            }]),
            verify_max_auto_fixes: Some(10),
            auto_compact_enabled: Some(true),
            harness_policy: Some(HarnessPolicy::Freehand),
            ..Default::default()
        })
        .unwrap();

        cfg.apply_runtime_settings(&rt);
        assert_eq!(cfg.runtime_settings(), rt);
        // Security-sensitive / static fields must remain completely untouched.
        assert_eq!(cfg.host, "0.0.0.0");
        assert_eq!(cfg.port, 9001);
        assert_eq!(cfg.data_dir, PathBuf::from("/tmp/custom-t3-data"));
        assert!(matches!(
            cfg.auth,
            AuthConfig::Bearer { ref token } if token == "super-secret-token-123456"
        ));
        assert_eq!(cfg.providers.claude_bin, orig_claude_bin);
        assert_eq!(cfg.enabled_providers, orig_enabled);
    }

    #[test]
    fn runtime_settings_apply_patch_validates_bounds_and_models_atomically() {
        let mut rt = RuntimeSettings::default();
        let initial = rt.clone();

        // verify_max_auto_fixes > 10 rejected atomically
        let err = rt
            .apply_patch(RuntimeSettingsPatch {
                verify_max_auto_fixes: Some(MAX_VERIFY_AUTO_FIXES + 1),
                ..Default::default()
            })
            .unwrap_err();
        assert!(matches!(
            err,
            ConfigError::InvalidRuntimeSetting {
                field: "verify_max_auto_fixes",
                ..
            }
        ));
        assert_eq!(rt, initial);

        // rate_limit_max_retries > 2 rejected atomically
        let err = rt
            .apply_patch(RuntimeSettingsPatch {
                rate_limit_max_retries: Some(MAX_RATE_LIMIT_RETRIES + 1),
                ..Default::default()
            })
            .unwrap_err();
        assert!(matches!(
            err,
            ConfigError::InvalidRuntimeSetting {
                field: "rate_limit_max_retries",
                ..
            }
        ));
        assert_eq!(rt, initial);

        // Empty / whitespace default_model.model rejected
        let err = rt
            .apply_patch(RuntimeSettingsPatch {
                default_model: Some(ModelSelection {
                    provider: ProviderId::Claude,
                    model: "   ".into(),
                    effort: None,
                    agent: None,
                }),
                ..Default::default()
            })
            .unwrap_err();
        assert!(matches!(
            err,
            ConfigError::InvalidRuntimeSetting {
                field: "default_model.model",
                ..
            }
        ));
        assert_eq!(rt, initial);

        // Empty fallback_models entry rejected
        let err = rt
            .apply_patch(RuntimeSettingsPatch {
                fallback_models: Some(vec![
                    ModelSelection {
                        provider: ProviderId::Codex,
                        model: "gpt-6.2-sol".into(),
                        effort: None,
                        agent: None,
                    },
                    ModelSelection {
                        provider: ProviderId::Codex,
                        model: "".into(),
                        effort: None,
                        agent: None,
                    },
                ]),
                ..Default::default()
            })
            .unwrap_err();
        assert!(matches!(
            err,
            ConfigError::InvalidRuntimeSetting {
                field: "fallback_models",
                ..
            }
        ));
        assert_eq!(rt, initial);
    }

    #[test]
    fn runtime_settings_json_defaults_missing_fields() {
        let parsed: RuntimeSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed, RuntimeSettings::default());
        assert_eq!(
            ServerConfig::default().runtime_settings_path(),
            ServerConfig::default()
                .data_dir
                .join("runtime_settings.json")
        );
    }

    #[test]
    fn bearer_token_rejects_whitespace_only_trimmed_or_control_tokens() {
        for (token, allowed) in [
            ("0123456789abcdef", true),
            ("super-secret-token-123456", true),
            ("test-bearer-token +!%", true),
            ("                ", false),
            ("  0123456789abcdef", false),
            ("0123456789abcdef  ", false),
            ("   short-token   ", false),
            ("0123456789abcde\t", false),
            ("01234567\n89abcdef", false),
            ("short-token", false),
        ] {
            let cfg = ServerConfig {
                auth: AuthConfig::Bearer {
                    token: token.into(),
                },
                ..Default::default()
            };
            assert_eq!(cfg.validate().is_ok(), allowed, "{token:?}");
        }
    }

    #[test]
    fn cloudflare_team_domain_rejects_empty_host_http_paths_and_whitespace() {
        for (team_domain, allowed) in [
            ("myteam.cloudflareaccess.com", true),
            ("https://myteam.cloudflareaccess.com", true),
            ("https://myteam.cloudflareaccess.com/", true),
            ("https://", false),
            ("http:///", false),
            ("http://evil.com", false),
            ("myteam.cloudflareaccess.com/evil", false),
            ("https://myteam.cloudflareaccess.com/evil", false),
            ("myteam.cloudflareaccess.com evil", false),
            (" myteam.cloudflareaccess.com", false),
            ("myteam.cloudflareaccess.com?foo=bar", false),
            ("user@myteam.cloudflareaccess.com", false),
        ] {
            let cfg = ServerConfig {
                auth: AuthConfig::CloudflareAccess {
                    team_domain: team_domain.into(),
                    audience: "aud-123".into(),
                    allowed_emails: vec![],
                    jwks_url_override: None,
                },
                ..Default::default()
            };
            assert_eq!(cfg.validate().is_ok(), allowed, "{team_domain:?}");
            if allowed {
                assert_eq!(
                    cfg.allowed_outbound_urls(),
                    vec!["https://myteam.cloudflareaccess.com/cdn-cgi/access/certs"]
                );
            }
        }
    }
}
