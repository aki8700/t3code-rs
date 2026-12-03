use crate::{
    args::{AuthMode, ServeArgs},
    error::{CliError, CliResult},
};
use std::path::Path;
use t3_core::{AuthConfig, ModelSelection, ProviderId, ServerConfig};

impl ServeArgs {
    pub(super) fn into_config(self) -> CliResult<ServerConfig> {
        let mut cfg = read_config(self.config.as_deref())?;
        if let Some(host) = self.host {
            cfg.host = host;
        }
        if let Some(port) = self.port {
            cfg.port = port;
        }
        if let Some(dir) = self.data_dir {
            cfg.data_dir = dir;
        }
        if let Some(helper) = self.task_board_helper {
            cfg.task_board_helper = Some(helper);
        }
        let mode = self.auth.unwrap_or(match cfg.auth {
            AuthConfig::LocalOnly => AuthMode::LocalOnly,
            AuthConfig::Bearer { .. } => AuthMode::Bearer,
            AuthConfig::Tailscale { .. } => AuthMode::Tailscale,
            AuthConfig::CloudflareAccess { .. } => AuthMode::CloudflareAccess,
        });
        cfg.auth = match (mode, cfg.auth) {
            (AuthMode::LocalOnly, _) => AuthConfig::LocalOnly,
            (AuthMode::Bearer, existing) => {
                let token = self
                    .bearer_token
                    .or(match existing {
                        AuthConfig::Bearer { token } => Some(token),
                        _ => None,
                    })
                    .unwrap_or_default();
                AuthConfig::Bearer { token }
            }
            (AuthMode::Tailscale, existing) => {
                let allowed_logins = match existing {
                    AuthConfig::Tailscale { allowed_logins } if self.tailscale_login.is_empty() => {
                        allowed_logins
                    }
                    _ => self.tailscale_login,
                };
                AuthConfig::Tailscale { allowed_logins }
            }
            (AuthMode::CloudflareAccess, existing) => {
                let (team_domain, audience, allowed_emails, jwks_url_override) = match existing {
                    AuthConfig::CloudflareAccess {
                        team_domain,
                        audience,
                        allowed_emails,
                        jwks_url_override,
                    } => (team_domain, audience, allowed_emails, jwks_url_override),
                    _ => Default::default(),
                };
                AuthConfig::CloudflareAccess {
                    team_domain: self.cf_team_domain.unwrap_or(team_domain),
                    audience: self.cf_audience.unwrap_or(audience),
                    allowed_emails: if self.cf_allowed_email.is_empty() {
                        allowed_emails
                    } else {
                        self.cf_allowed_email
                    },
                    jwks_url_override,
                }
            }
        };
        if self.enable_mock && !cfg.enabled_providers.contains(&ProviderId::Mock) {
            cfg.enabled_providers.push(ProviderId::Mock);
            if self.config.is_none() {
                cfg.runtime.default_model = ModelSelection {
                    provider: ProviderId::Mock,
                    model: "mock".into(),
                    effort: None,
                    agent: None,
                };
            }
        }
        Ok(cfg)
    }
}

pub(super) fn read_config(path: Option<&Path>) -> CliResult<ServerConfig> {
    let defaults = ServerConfig::default();
    let Some(path) = path else {
        return Ok(defaults);
    };
    let mut config = toml::Value::try_from(defaults)?;
    let text = std::fs::read_to_string(path)?;
    let provided = text.parse::<toml::Value>().map_err(|_| {
        CliError::Config(format!("invalid TOML configuration in {}", path.display()))
    })?;
    merge(&mut config, provided);
    config
        .try_into()
        .map_err(|_| CliError::Config(format!("invalid server settings in {}", path.display())))
}

pub(super) fn merge(base: &mut toml::Value, overlay: toml::Value) {
    match (base, overlay) {
        (toml::Value::Table(base), toml::Value::Table(overlay)) => {
            for (key, value) in overlay {
                if let Some(old) = base.get_mut(&key) {
                    merge(old, value);
                } else {
                    base.insert(key, value);
                }
            }
        }
        (base, overlay) => *base = overlay,
    }
}

#[cfg(test)]
pub(super) fn write_config_safely(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && (meta.file_type().is_symlink() || !meta.file_type().is_file())
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "refusing to overwrite non-regular config file",
        ));
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, bytes)
}
