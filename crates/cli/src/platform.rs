use crate::error::{CliError, CliResult};
use std::path::PathBuf;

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
        return Err(CliError::Config(
            "hostname must be a fully qualified DNS name".into(),
        ));
    }
    println!(
        "ingress:\n  - hostname: \"{hostname}\"\n    service: http://127.0.0.1:{port}\n  - service: http_status:404"
    );
    println!(
        "\n# Zero Trust Access\n# - Create a self-hosted Access application for {hostname}.\n# - Add an Allow policy for the intended identities.\n# - Enable the application for the entire hostname, including /ws.\n# - Start t3d with --auth cloudflare-access --cf-team-domain <team-domain>\n#   --cf-audience <application-audience> --port {port}."
    );
    Ok(())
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
