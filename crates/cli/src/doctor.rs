use crate::{config::read_config, error::CliResult};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};
use t3_core::{ProviderHealth, ServerConfig};

#[derive(Debug, Clone, Serialize)]
pub(crate) struct DoctorCheck {
    pub(crate) name: String,
    pub(crate) ok: bool,
    pub(crate) detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct DoctorReport {
    pub(crate) ok: bool,
    pub(crate) data_dir: PathBuf,
    pub(crate) checks: Vec<DoctorCheck>,
    pub(crate) providers: Vec<ProviderHealth>,
}

pub(crate) async fn run_doctor(
    config_path: Option<&Path>,
    data_dir: Option<PathBuf>,
    json_output: bool,
) -> CliResult<ExitCode> {
    let mut cfg = read_config(config_path)?;
    if let Some(dir) = data_dir {
        cfg.data_dir = dir;
    }
    let report = collect_report(&cfg).await;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", format_report(&report));
    }
    Ok(if report.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

pub(crate) async fn collect_report(cfg: &ServerConfig) -> DoctorReport {
    let mut checks = vec![
        check_git(),
        check_data_dir(&cfg.data_dir),
        check_privacy(cfg),
    ];
    let providers = t3_server::provider_health(cfg).await;
    let available_count = providers.iter().filter(|p| p.available).count();
    checks.push(DoctorCheck {
        name: "providers".into(),
        ok: available_count > 0,
        detail: format!(
            "{available_count}/{} configured provider(s) available",
            providers.len()
        ),
    });

    // Core runtime checks (git, data_dir, privacy) determine overall exit status.
    let ok = checks
        .iter()
        .filter(|check| check.name != "providers")
        .all(|check| check.ok);

    DoctorReport {
        ok,
        data_dir: cfg.data_dir.clone(),
        checks,
        providers,
    }
}

fn check_git() -> DoctorCheck {
    match Command::new("git").arg("--version").output() {
        Ok(out) if out.status.success() => {
            let version = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            DoctorCheck {
                name: "git".into(),
                ok: true,
                detail: if version.is_empty() {
                    "git available".into()
                } else {
                    version
                },
            }
        }
        Ok(out) => DoctorCheck {
            name: "git".into(),
            ok: false,
            detail: format!("git exited with {}", out.status),
        },
        Err(err) => DoctorCheck {
            name: "git".into(),
            ok: false,
            detail: format!("git not found: {err}"),
        },
    }
}

pub(crate) fn check_data_dir(dir: &Path) -> DoctorCheck {
    if let Ok(meta) = std::fs::symlink_metadata(dir)
        && meta.file_type().is_symlink()
        && !dir.exists()
    {
        return DoctorCheck {
            name: "data_dir".into(),
            ok: false,
            detail: format!("broken symlink ({})", dir.display()),
        };
    }
    if dir.exists() {
        if dir.is_dir() {
            DoctorCheck {
                name: "data_dir".into(),
                ok: true,
                detail: format!("exists ({})", dir.display()),
            }
        } else {
            DoctorCheck {
                name: "data_dir".into(),
                ok: false,
                detail: format!("path is not a directory ({})", dir.display()),
            }
        }
    } else if let Some(ancestor) = dir.ancestors().skip(1).find(|p| p.exists()) {
        if !ancestor.is_dir() {
            DoctorCheck {
                name: "data_dir".into(),
                ok: false,
                detail: format!("parent path is not a directory ({})", ancestor.display()),
            }
        } else {
            DoctorCheck {
                name: "data_dir".into(),
                ok: true,
                detail: format!("will be created on first run ({})", dir.display()),
            }
        }
    } else {
        DoctorCheck {
            name: "data_dir".into(),
            ok: true,
            detail: format!("not yet created ({})", dir.display()),
        }
    }
}

fn check_privacy(cfg: &ServerConfig) -> DoctorCheck {
    let report = t3_server::audit_privacy(cfg);
    if report.passed {
        DoctorCheck {
            name: "privacy".into(),
            ok: true,
            detail: "privacy audit passed".into(),
        }
    } else {
        DoctorCheck {
            name: "privacy".into(),
            ok: false,
            detail: format!("privacy audit failed ({} note(s))", report.notes.len()),
        }
    }
}

pub(crate) fn format_report(report: &DoctorReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "t3d doctor: {}\n",
        if report.ok { "OK" } else { "ISSUES FOUND" }
    ));
    out.push_str(&format!("data_dir: {}\n\n", report.data_dir.display()));
    out.push_str("Checks:\n");
    for check in &report.checks {
        let badge = if check.ok { "PASS" } else { "FAIL" };
        out.push_str(&format!("  [{badge}] {}: {}\n", check.name, check.detail));
    }
    out.push_str("\nProviders:\n");
    for provider in &report.providers {
        let badge = if provider.available { "OK" } else { "MISSING" };
        let detail = provider
            .version
            .as_deref()
            .or(provider.error.as_deref())
            .unwrap_or("ready");
        out.push_str(&format!(
            "  [{badge}] {}: {detail}\n",
            provider.provider.as_str()
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use t3_core::ProviderId;

    #[tokio::test]
    async fn doctor_report_succeeds_with_mock_provider_and_formats_json_and_text() {
        let temp = std::env::temp_dir().join(format!("t3-doctor-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&temp).unwrap();
        let cfg = ServerConfig {
            data_dir: temp.clone(),
            enabled_providers: vec![ProviderId::Mock],
            ..ServerConfig::default()
        };

        let report = collect_report(&cfg).await;
        assert!(report.ok, "expected doctor ok: {report:?}");
        assert_eq!(report.providers.len(), 1);
        assert!(report.providers[0].available);

        let text = format_report(&report);
        assert!(text.contains("t3d doctor: OK"));
        assert!(text.contains("[OK] mock:"));

        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["ok"], true);
        assert_eq!(json["providers"][0]["provider"], "mock");

        let _ = std::fs::remove_dir_all(&temp);
    }
}
