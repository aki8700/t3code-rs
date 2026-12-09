use crate::auth::cloudflare_endpoint;
use t3_core::{
    AuthConfig, FORBIDDEN_TELEMETRY_DOMAINS, PrivacyAuditReport, ServerConfig, TELEMETRY_ENABLED,
};
use url::Url;

pub(crate) fn forbidden_telemetry_domain(host: &str) -> Option<&'static str> {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    FORBIDDEN_TELEMETRY_DOMAINS
        .iter()
        .copied()
        .find(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
}

pub fn audit_privacy(config: &ServerConfig) -> PrivacyAuditReport {
    let mut notes = Vec::new();
    if let Err(error) = config.validate() {
        notes.push(error.to_string());
    }
    let auth_mode = match &config.auth {
        AuthConfig::LocalOnly => "local-only",
        AuthConfig::Bearer { .. } => "bearer",
        AuthConfig::Tailscale { .. } => "tailscale",
        AuthConfig::CloudflareAccess {
            team_domain,
            jwks_url_override,
            ..
        } => {
            if let Err(error) = cloudflare_endpoint(team_domain, jwks_url_override.as_deref()) {
                notes.push(error.to_string());
            }
            "cloudflare-access"
        }
    };

    let allowed_outbound_urls = config.allowed_outbound_urls();
    for raw_url in &allowed_outbound_urls {
        if let Ok(parsed) = Url::parse(raw_url)
            && let Some(host) = parsed.host_str()
            && let Some(domain) = forbidden_telemetry_domain(host)
        {
            notes.push(format!(
                "outbound URL {raw_url} targets forbidden telemetry domain {domain}"
            ));
        }
    }

    PrivacyAuditReport {
        telemetry_enabled: TELEMETRY_ENABLED,
        reads_provider_credentials: false,
        allowed_outbound_urls,
        auth_mode: auth_mode.into(),
        bind_host: config.host.clone(),
        passed: notes.is_empty() && !TELEMETRY_ENABLED,
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_privacy_fails_when_outbound_url_targets_forbidden_telemetry_domain() {
        let cfg = ServerConfig {
            auth: AuthConfig::CloudflareAccess {
                team_domain: "team.cloudflareaccess.com".into(),
                audience: "aud".into(),
                allowed_emails: vec![],
                jwks_url_override: Some("https://eu.posthog.com/cdn-cgi/access/certs".into()),
            },
            ..Default::default()
        };
        let report = audit_privacy(&cfg);
        assert!(!report.passed);
        assert!(
            report
                .notes
                .iter()
                .any(|note| note.contains("forbidden telemetry domain posthog.com"))
        );
    }

    #[test]
    fn audit_privacy_passes_for_valid_cloudflare_team_domain() {
        let cfg = ServerConfig {
            auth: AuthConfig::CloudflareAccess {
                team_domain: "team.cloudflareaccess.com".into(),
                audience: "aud".into(),
                allowed_emails: vec![],
                jwks_url_override: None,
            },
            ..Default::default()
        };
        let report = audit_privacy(&cfg);
        assert!(report.passed, "unexpected notes: {:?}", report.notes);
    }
}
