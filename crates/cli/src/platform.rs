use crate::CliResult;
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    process::ExitCode,
};
use t3_core::ServerConfig;

pub(super) fn print_tunnel(hostname: &str, port: u16) -> CliResult<()> {
    if hostname.len() > 253
        || !hostname.contains('.')
        || hostname.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
        })
    {
        return Err("hostname must be a fully qualified DNS name".into());
    }
    println!(
        "ingress:\n  - hostname: \"{hostname}\"\n    service: http://127.0.0.1:{port}\n  - service: http_status:404"
    );
    println!(
        "\n# Zero Trust Access\n# - Create a self-hosted Access application for {hostname}.\n# - Add an Allow policy for the intended identities.\n# - Enable the application for the entire hostname, including /ws.\n# - Start t3d with --auth cloudflare-access --cf-team-domain <team-domain>\n#   --cf-audience <application-audience> --port {port}."
    );
    Ok(())
}

pub(super) fn setup_agy_mcp_args(
    executable: &Path,
    url: Option<&str>,
    remove: bool,
) -> Vec<String> {
    if remove {
        vec!["mcp".into(), "remove".into(), "t3rs".into()]
    } else {
        let mut args = vec![
            "mcp".into(),
            "add".into(),
            "t3rs".into(),
            executable.to_string_lossy().into_owned(),
            "--".into(),
            "mcp".into(),
        ];
        if let Some(server_url) = url {
            args.push("--url".into());
            args.push(server_url.into());
        }
        args
    }
}

pub(super) fn format_agy_mcp_command(args: &[String]) -> String {
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push("agy".to_string());
    for arg in args {
        if arg.chars().any(char::is_whitespace) {
            parts.push(format!("'{}'", arg.replace('\'', "'\\''")));
        } else {
            parts.push(arg.clone());
        }
    }
    parts.join(" ")
}

pub(super) async fn run_setup_agy_mcp(
    url: Option<String>,
    remove: bool,
    dry_run: bool,
) -> CliResult<ExitCode> {
    let executable = std::env::current_exe()?;
    let args = setup_agy_mcp_args(&executable, url.as_deref(), remove);
    let rendered = format_agy_mcp_command(&args);
    if dry_run {
        println!("{rendered}");
        return Ok(ExitCode::SUCCESS);
    }
    let status = match tokio::process::Command::new("agy")
        .args(&args)
        .env_remove("T3_BEARER_TOKEN")
        .env_remove("T3_MCP_TOKEN")
        .status()
        .await
    {
        Ok(status) => status,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let fallback = ServerConfig::default().providers.antigravity_bin;
            tokio::process::Command::new(&fallback)
                .args(&args)
                .env_remove("T3_BEARER_TOKEN")
                .env_remove("T3_MCP_TOKEN")
                .status()
                .await
                .map_err(|_| {
                    format!(
                        "could not execute `agy` (tried PATH and {})",
                        fallback.display()
                    )
                })?
        }
        Err(err) => return Err(err.into()),
    };
    if !status.success() {
        return Err(format!("`{rendered}` exited with {status}").into());
    }
    Ok(ExitCode::SUCCESS)
}

pub(super) fn print_plist(port: u16, config: Option<PathBuf>) -> CliResult<()> {
    let executable = std::env::current_exe()?;
    let mut args = vec![
        executable.to_string_lossy().into_owned(),
        "serve".into(),
        "--port".into(),
        port.to_string(),
    ];
    if let Some(path) = config {
        args.extend([
            "--config".into(),
            std::path::absolute(path)?.to_string_lossy().into_owned(),
        ]);
    }
    println!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>com.local.t3code-rs</string>
  <key>ProgramArguments</key>
  <array>"#
    );
    for arg in args {
        let escaped = arg
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        println!("    <string>{escaped}</string>");
    }
    println!(
        "  </array>\n  <key>RunAtLoad</key>\n  <true/>\n  <key>KeepAlive</key>\n  <true/>\n</dict>\n</plist>"
    );
    Ok(())
}
