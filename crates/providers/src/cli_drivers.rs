use crate::{
    adapter::{CliAdapter, CliDriver},
    catalog,
    process::Input,
};
use serde_json::json;
use std::path::PathBuf;
use t3_core::{
    traits::{PromptPayload, TurnRequest},
    types::{
        Attachment, InteractionMode, McpInjectionSpec, McpToolProfile, ProviderId, RuntimeMode,
    },
};
use tokio::process::Command;

#[derive(Clone, Default)]
pub struct ClaudeAdapter;

impl CliAdapter for ClaudeAdapter {
    fn provider_id(&self) -> ProviderId {
        ProviderId::Claude
    }

    fn build_command(&self, cmd: &mut Command, req: &TurnRequest) -> Input {
        claude_args(cmd, req)
    }
}

#[derive(Clone, Default)]
pub struct CodexAdapter;

impl CliAdapter for CodexAdapter {
    fn provider_id(&self) -> ProviderId {
        ProviderId::Codex
    }

    fn build_command(&self, cmd: &mut Command, req: &TurnRequest) -> Input {
        codex_args(cmd, req)
    }
}

#[derive(Clone, Default)]
pub struct OpenCodeAdapter;

impl CliAdapter for OpenCodeAdapter {
    fn provider_id(&self) -> ProviderId {
        ProviderId::OpenCode
    }

    fn build_command(&self, cmd: &mut Command, req: &TurnRequest) -> Input {
        opencode_args(cmd, req)
    }
}

/// Local CLI driver for Claude.
pub type ClaudeDriver = CliDriver<ClaudeAdapter>;
/// Local CLI driver for Codex.
pub type CodexDriver = CliDriver<CodexAdapter>;
/// Local CLI driver for OpenCode.
pub type OpenCodeDriver = CliDriver<OpenCodeAdapter>;

impl ClaudeDriver {
    pub fn new(binary: impl Into<PathBuf>) -> Self {
        Self::with_adapter(binary, ClaudeAdapter)
    }
}

impl CodexDriver {
    pub fn new(binary: impl Into<PathBuf>) -> Self {
        Self::with_adapter(binary, CodexAdapter)
    }
}

impl OpenCodeDriver {
    pub fn new(binary: impl Into<PathBuf>) -> Self {
        Self::with_adapter(binary, OpenCodeAdapter)
    }
}

#[derive(Clone, Default)]
pub struct AntigravityAdapter;

impl CliAdapter for AntigravityAdapter {
    fn provider_id(&self) -> ProviderId {
        ProviderId::Antigravity
    }

    fn supports_mcp(&self) -> bool {
        false
    }

    fn build_command(&self, cmd: &mut Command, req: &TurnRequest) -> Input {
        antigravity_args(cmd, req)
    }
}

/// Local CLI driver for Antigravity.
pub type AntigravityDriver = CliDriver<AntigravityAdapter>;

impl AntigravityDriver {
    pub fn new(binary: impl Into<PathBuf>) -> Self {
        Self::with_adapter(binary, AntigravityAdapter)
    }
}

fn stream_json_args(cmd: &mut Command) {
    cmd.args([
        "-p",
        "--output-format",
        "stream-json",
        "--input-format",
        "stream-json",
    ]);
}

fn model_effort_args(cmd: &mut Command, req: &TurnRequest) {
    cmd.args(["--model", &req.model_selection.model]);
    if let Some(effort) = &req.model_selection.effort {
        cmd.args(["--effort", effort]);
    }
}

fn claude_args(cmd: &mut Command, req: &TurnRequest) -> Input {
    stream_json_args(cmd);
    cmd.args(["--verbose", "--include-partial-messages"]);
    model_effort_args(cmd, req);
    if let Some(session) = &req.resume_session_id {
        cmd.args(["--resume", session]);
    }
    // Plan stays without the stdio prompt: approving ExitPlanMode would leave plan mode
    // inside a run whose thread is still capped at Plan.
    let relay = match (req.interaction_mode, req.runtime_mode) {
        (InteractionMode::Plan, _) => {
            cmd.args(["--permission-mode", "plan"]);
            None
        }
        (_, RuntimeMode::FullAccess) => {
            cmd.arg("--dangerously-skip-permissions");
            None
        }
        (_, RuntimeMode::AutoAcceptEdits) => Some("acceptEdits"),
        (_, RuntimeMode::ApprovalRequired) => Some("default"),
    };
    if let Some(mode) = relay {
        // Without a prompt tool, `-p` denies every gated call silently instead of asking.
        cmd.args([
            "--permission-mode",
            mode,
            "--permission-prompt-tool",
            "stdio",
        ]);
        if let Some(spec) = &req.mcp_injection {
            cmd.arg("--allowedTools")
                .args(preapproved_t3rs_tools(req.runtime_mode, spec.tool_profile));
        }
    }
    if let Some(spec) = &req.mcp_injection {
        cmd.env("T3_MCP_TOKEN", &spec.internal_token);
        let mut servers = serde_json::Map::new();
        servers.insert(
            "t3rs".into(),
            json!({
                "command": spec.binary_path.to_string_lossy(),
                "args": mcp_args(spec),
                "env": { "T3_MCP_TOKEN": "${T3_MCP_TOKEN}" },
            }),
        );
        cmd.arg("--mcp-config")
            .arg(json!({ "mcpServers": servers }).to_string());
    }
    let content = match &req.prompt {
        PromptPayload::ClaudeSlash {
            command,
            context: Some(context),
        } if !context.is_empty() || !req.attachments.is_empty() => {
            // Claude resolves the slash invocation from the last text block. Earlier blocks
            // remain user context and stay outside the command's arguments.
            let context = prompt_with_paths(context, &req.attachments, false);
            json!([
                {"type": "text", "text": context.trim_start()},
                {"type": "text", "text": command}
            ])
        }
        _ => json!(prompt_with_paths(
            req.prompt.as_str(),
            &req.attachments,
            false
        )),
    };
    Input::StreamJson(content)
}

/// Internal tools that run without a prompt when approvals are relayed. The server caps
/// delegated children at the caller's modes, so these cannot raise a child above its parent.
/// `task_merge` writes into the parent workspace, so it is pre-approved only with edits.
fn preapproved_t3rs_tools(mode: RuntimeMode, profile: McpToolProfile) -> Vec<String> {
    profile
        .preapproved_tools(mode)
        .into_iter()
        .map(|tool| format!("mcp__t3rs__{tool}"))
        .collect()
}

fn codex_args(cmd: &mut Command, req: &TurnRequest) -> Input {
    cmd.arg("exec");
    // The sandbox option belongs to exec, including when resuming a session.
    match (req.interaction_mode, req.runtime_mode) {
        (InteractionMode::Plan, _) => cmd.args(["-s", "read-only"]),
        (_, RuntimeMode::AutoAcceptEdits) => cmd.args(["-s", "workspace-write"]),
        _ => cmd,
    };
    if let Some(session) = req
        .resume_session_id
        .as_deref()
        .filter(|session| is_safe_codex_session_id(session))
    {
        cmd.args(["resume", session]);
    } else if let Some(session) = req.resume_session_id.as_deref() {
        tracing::warn!(
            session,
            "ignoring unsafe codex resume_session_id that could be parsed as a CLI option"
        );
    }
    cmd.args([
        "--json",
        "-m",
        &req.model_selection.model,
        "--skip-git-repo-check",
    ]);
    if let Some(effort) = &req.model_selection.effort {
        cmd.args(["-c", &format!("model_reasoning_effort={}", json!(effort))]);
    }
    for attachment in &req.attachments {
        if attachment.mime_type.starts_with("image/") {
            cmd.arg("-i").arg(&attachment.storage_path);
        }
    }
    if req.runtime_mode == RuntimeMode::FullAccess && req.interaction_mode != InteractionMode::Plan
    {
        cmd.arg("--dangerously-bypass-approvals-and-sandbox");
    }
    if let Some(spec) = &req.mcp_injection {
        cmd.env("T3_MCP_TOKEN", &spec.internal_token);
        cmd.args([
            "-c",
            &format!(
                "mcp_servers.t3rs.command={}",
                json!(spec.binary_path.to_string_lossy())
            ),
            "-c",
            &format!("mcp_servers.t3rs.args={}", json!(mcp_args(spec))),
            "-c",
            r#"mcp_servers.t3rs.env_vars=["T3_MCP_TOKEN"]"#,
        ]);
    }
    cmd.arg("-");
    Input::Text(prompt_with_paths(
        req.prompt.as_str(),
        &req.attachments,
        true,
    ))
}

fn opencode_args(cmd: &mut Command, req: &TurnRequest) -> Input {
    cmd.args([
        "run",
        "--format",
        "json",
        "--thinking",
        "--print-logs",
        "--log-level",
        "ERROR",
        "-m",
        &req.model_selection.model,
    ]);
    if let Some(effort) = &req.model_selection.effort {
        cmd.args(["--variant", effort]);
    }
    if let Some(agent) = match req.interaction_mode {
        InteractionMode::Plan => Some("plan"),
        InteractionMode::Default => req.model_selection.agent.as_deref(),
    } {
        cmd.args(["--agent", agent]);
    }
    cmd.arg("--dir").arg(&req.workspace_dir);
    if req.runtime_mode == RuntimeMode::FullAccess && req.interaction_mode != InteractionMode::Plan
    {
        cmd.arg("--auto");
    }
    if let Some(session) = &req.resume_session_id {
        cmd.args(["-s", session]);
    }
    for attachment in &req.attachments {
        cmd.arg("-f").arg(&attachment.storage_path);
    }
    if let Some(spec) = &req.mcp_injection {
        let mut cmd_vec = vec![spec.binary_path.to_string_lossy().into_owned()];
        cmd_vec.extend(mcp_args(spec));
        cmd.env("T3_MCP_TOKEN", &spec.internal_token);
        let mut mcp = serde_json::Map::new();
        mcp.insert(
            "t3rs".into(),
            json!({
                "type": "local",
                "command": cmd_vec,
                "environment": {
                    "T3_MCP_TOKEN": "{env:T3_MCP_TOKEN}",
                },
            }),
        );
        cmd.env("OPENCODE_CONFIG_CONTENT", json!({ "mcp": mcp }).to_string());
    }
    cmd.args(["--", req.prompt.as_str()]);
    Input::None
}

fn antigravity_args(cmd: &mut Command, req: &TurnRequest) -> Input {
    cmd.args(["--output-format", "stream-json"]);
    if req.model_selection.model == catalog::ORCHESTRATOR_HYDROGEN {
        cmd.args([
            "--model",
            catalog::ORCHESTRATOR_NEON,
            "--settings",
            r#"{"orchestrator":{"executor":"Gemini 4 Hydrogen (Medium)"}}"#,
        ]);
    } else if req.model_selection.model == catalog::ORCHESTRATOR_NEON {
        cmd.args(["--model", &req.model_selection.model]);
    } else if let Some(effort) = &req.model_selection.effort {
        let base_model = catalog::antigravity_base_model(&req.model_selection.model);
        if let Some(base_model) = base_model {
            cmd.args(["--model", base_model, "--effort", effort]);
        } else {
            model_effort_args(cmd, req);
        }
    } else {
        model_effort_args(cmd, req);
    }
    if let Some(spec) = &req.mcp_injection {
        cmd.env("T3_SERVER_URL", &spec.server_url);
        cmd.env("T3_THREAD_ID", spec.thread_id.to_string());
        if !spec.internal_token.is_empty() {
            cmd.env("T3_MCP_TOKEN", &spec.internal_token);
        } else {
            cmd.env_remove("T3_MCP_TOKEN");
        }
    } else {
        cmd.env_remove("T3_SERVER_URL");
        cmd.env_remove("T3_THREAD_ID");
        cmd.env_remove("T3_MCP_TOKEN");
    }
    match (req.interaction_mode, req.runtime_mode) {
        (InteractionMode::Plan, _) => cmd.args(["--mode", "plan"]),
        (_, RuntimeMode::AutoAcceptEdits) => cmd.args(["--mode", "accept-edits"]),
        (_, RuntimeMode::FullAccess) => {
            cmd.args(["--mode", "auto", "--dangerously-skip-permissions"])
        }
        (_, RuntimeMode::ApprovalRequired) => cmd.args(["--mode", "default"]),
    };
    if let Some(session) = &req.resume_session_id {
        cmd.args(["--conversation", session]);
    }
    let prompt = prompt_with_paths(req.prompt.as_str(), &req.attachments, false);
    if prompt.starts_with('-') {
        cmd.arg(format!("--print={prompt}"));
    } else {
        cmd.arg("--print").arg(prompt);
    }
    Input::None
}

fn is_safe_codex_session_id(session: &str) -> bool {
    let trimmed = session.trim();
    !trimmed.is_empty() && !trimmed.starts_with('-') && !session.chars().any(char::is_control)
}

fn mcp_args(spec: &McpInjectionSpec) -> Vec<String> {
    vec![
        "mcp".into(),
        "--url".into(),
        spec.server_url.clone(),
        "--thread-id".into(),
        spec.thread_id.to_string(),
    ]
}

fn prompt_with_paths(prompt: &str, attachments: &[Attachment], omit_images: bool) -> String {
    let mut prompt = prompt.to_owned();
    for (index, attachment) in attachments
        .iter()
        .filter(|attachment| !omit_images || !attachment.mime_type.starts_with("image/"))
        .enumerate()
    {
        if index == 0 {
            prompt.push_str("\n\nAttachments (file paths):");
        }
        prompt.push_str("\n- ");
        prompt.push_str(&attachment.storage_path.to_string_lossy());
    }
    prompt
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_request;
    use t3_core::traits::ProviderDriver;
    use uuid::Uuid;

    fn request(provider: ProviderId) -> TurnRequest {
        let mut req = test_request(provider);
        req.resume_session_id = Some("existing session".into());
        req.model_selection.effort = Some("high".into());
        req.workspace_dir = "/workspace with spaces".into();
        for (path, mime) in [
            ("/attachments/picture.png", "image/png"),
            ("/attachments/notes.txt", "text/plain"),
        ] {
            req.attachments.push(Attachment {
                id: Uuid::new_v4(),
                thread_id: Some(req.thread_id),
                filename: path.rsplit('/').next().unwrap().into(),
                mime_type: mime.into(),
                size_bytes: 0,
                blake3_hash: String::new(),
                storage_path: path.into(),
                created_at: chrono::Utc::now(),
            });
        }
        req.mcp_injection = Some(McpInjectionSpec {
            binary_path: "/test tools/t3d".into(),
            server_url: "http://127.0.0.1:3780".into(),
            internal_token: "fixture-token".into(),
            thread_id: Uuid::nil(),
            cua_binary_path: None,
            computer_use_enabled: false,
            tool_profile: McpToolProfile::Orchestrator,
        });
        req
    }

    fn args(cmd: &Command) -> Vec<String> {
        cmd.as_std()
            .get_args()
            .map(|arg| arg.to_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn antigravity_uses_cli_1520_streaming_and_print_flags() {
        let req = request(ProviderId::Antigravity);
        let mut cmd = Command::new("agy");
        assert!(matches!(antigravity_args(&mut cmd, &req), Input::None));
        assert_eq!(
            args(&cmd),
            [
                "--output-format",
                "stream-json",
                "--model",
                "test-model",
                "--effort",
                "high",
                "--mode",
                "default",
                "--conversation",
                "existing session",
                "--print",
                "hello\n\nAttachments (file paths):\n- /attachments/picture.png\n- /attachments/notes.txt",
            ]
        );

        let mut full_access = req;
        full_access.runtime_mode = RuntimeMode::FullAccess;
        let mut cmd = Command::new("agy");
        antigravity_args(&mut cmd, &full_access);
        let args = args(&cmd);
        assert!(args.windows(2).any(|args| args == ["--mode", "auto"]));
        assert!(
            args.iter()
                .any(|arg| arg == "--dangerously-skip-permissions")
        );
        assert!(
            !args
                .iter()
                .any(|arg| arg == "--input-format" || arg == "-p")
        );
    }

    #[test]
    fn antigravity_mcp_environment_is_per_run_and_approval_mode_is_explicit() {
        let req = request(ProviderId::Antigravity);
        let mut cmd = Command::new("agy");
        antigravity_args(&mut cmd, &req);
        let env = cmd.as_std().get_envs().collect::<Vec<_>>();
        assert!(env.iter().any(|(key, value)| *key == "T3_SERVER_URL"
            && *value == Some(std::ffi::OsStr::new("http://127.0.0.1:3780"))));
        assert!(
            env.iter()
                .any(|(key, value)| *key == "T3_THREAD_ID" && value.is_some())
        );
        assert!(env.iter().any(|(key, value)| *key == "T3_MCP_TOKEN"
            && *value == Some(std::ffi::OsStr::new("fixture-token"))));
        assert!(
            args(&cmd)
                .windows(2)
                .any(|pair| pair == ["--mode", "default"])
        );

        let mut disabled = request(ProviderId::Antigravity);
        disabled.mcp_injection = None;
        let mut cmd = Command::new("agy");
        antigravity_args(&mut cmd, &disabled);
        assert!(
            cmd.as_std().get_envs().all(|(key, value)| {
                !key.to_string_lossy().starts_with("T3_") || value.is_none()
            })
        );
    }

    #[test]
    fn antigravity_runs_a_saved_variant_with_the_selected_effort() {
        let mut req = request(ProviderId::Antigravity);
        req.model_selection.model = "gemini-4-neon-high".into();
        req.model_selection.effort = Some("low".into());

        let mut cmd = Command::new("agy");
        antigravity_args(&mut cmd, &req);
        let argv = args(&cmd);
        assert!(
            argv.windows(4)
                .any(|pair| pair == ["--model", "gemini-4-neon", "--effort", "low"]),
            "{argv:?}"
        );

        req.model_selection.effort = None;
        let mut cmd = Command::new("agy");
        antigravity_args(&mut cmd, &req);
        let argv = args(&cmd);
        assert!(
            argv.windows(2)
                .any(|pair| pair == ["--model", "gemini-4-neon-high"]),
            "{argv:?}"
        );
        assert!(!argv.iter().any(|arg| arg == "--effort"));
    }

    #[test]
    fn antigravity_orchestrator_uses_its_saved_role_efforts_without_cli_effort_override() {
        let mut req = request(ProviderId::Antigravity);
        req.model_selection.model = "gemini-pro-orchestrator-neon".into();
        req.model_selection.effort = Some("high".into());
        let mut cmd = Command::new("agy");
        antigravity_args(&mut cmd, &req);
        let args = args(&cmd);
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--model", "gemini-pro-orchestrator-neon"])
        );
        assert!(!args.iter().any(|arg| arg == "--effort"));
    }

    #[test]
    fn antigravity_hydrogen_orchestrator_runs_neon_with_a_hydrogen_executor() {
        let mut req = request(ProviderId::Antigravity);
        req.model_selection.model = catalog::ORCHESTRATOR_HYDROGEN.into();
        req.model_selection.effort = Some("high".into());
        let mut cmd = Command::new("agy");
        antigravity_args(&mut cmd, &req);
        let args = args(&cmd);
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--model", "gemini-pro-orchestrator-neon"])
        );
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--settings"
                    && pair[1].contains("Gemini 4 Hydrogen (Medium)"))
        );
        assert!(!args.iter().any(|arg| arg == "--effort"));
    }

    #[tokio::test]
    async fn claude_stream_args_resume_permissions_and_inline_mcp() {
        let mut req = request(ProviderId::Claude);
        req.runtime_mode = RuntimeMode::AutoAcceptEdits;
        let mut cmd = ClaudeDriver::new("claude").command();
        let Input::StreamJson(prompt) = claude_args(&mut cmd, &req) else {
            panic!("expected NDJSON input")
        };
        let args = args(&cmd);
        assert!(args.iter().all(|arg| !arg.contains("fixture-token")));
        assert_token_env(&cmd);
        assert_eq!(
            &args[..args.len() - 1],
            [
                "-p",
                "--output-format",
                "stream-json",
                "--input-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
                "--model",
                "test-model",
                "--effort",
                "high",
                "--resume",
                "existing session",
                "--permission-mode",
                "acceptEdits",
                "--permission-prompt-tool",
                "stdio",
                "--allowedTools",
            ]
            .into_iter()
            .map(str::to_owned)
            .chain(preapproved_t3rs_tools(
                RuntimeMode::AutoAcceptEdits,
                McpToolProfile::Orchestrator,
            ))
            .chain(["--mcp-config".to_owned()])
            .collect::<Vec<_>>()
        );
        let mcp: serde_json::Value = serde_json::from_str(args.last().unwrap()).unwrap();
        assert_eq!(
            mcp,
            json!({"mcpServers":{"t3rs":{"command":"/test tools/t3d",
                "args":["mcp","--url","http://127.0.0.1:3780","--thread-id","00000000-0000-0000-0000-000000000000"],
                "env":{"T3_MCP_TOKEN":"${T3_MCP_TOKEN}"}
            }}})
        );
        assert!(
            prompt
                .as_str()
                .unwrap()
                .contains("\n- /attachments/picture.png\n- /attachments/notes.txt")
        );
    }

    #[tokio::test]
    async fn claude_slash_payload_keeps_context_and_command_in_separate_blocks() {
        let mut req = test_request(ProviderId::Claude);
        req.prompt = PromptPayload::claude_slash(
            "/pstack:how",
            Some("Project instructions:\nKeep it concise.".into()),
        );
        let mut cmd = ClaudeDriver::new("claude").command();
        let Input::StreamJson(content) = claude_args(&mut cmd, &req) else {
            panic!("expected NDJSON input")
        };
        assert_eq!(
            content,
            json!([
                {"type": "text", "text": "Project instructions:\nKeep it concise."},
                {"type": "text", "text": "/pstack:how"}
            ])
        );
    }

    #[tokio::test]
    async fn claude_plan_takes_precedence_over_full_access() {
        let mut req = test_request(ProviderId::Claude);
        req.runtime_mode = RuntimeMode::FullAccess;
        req.interaction_mode = InteractionMode::Plan;
        let mut cmd = ClaudeDriver::new("claude").command();
        claude_args(&mut cmd, &req);
        assert_eq!(&args(&cmd)[9..], ["--permission-mode", "plan"]);
    }

    #[tokio::test]
    async fn claude_relays_approvals_only_for_gated_modes() {
        for (interaction, runtime, permissions, merge) in [
            (
                InteractionMode::Default,
                RuntimeMode::ApprovalRequired,
                &[
                    "--permission-mode",
                    "default",
                    "--permission-prompt-tool",
                    "stdio",
                ][..],
                Some(false),
            ),
            (
                InteractionMode::Default,
                RuntimeMode::AutoAcceptEdits,
                &[
                    "--permission-mode",
                    "acceptEdits",
                    "--permission-prompt-tool",
                    "stdio",
                ][..],
                Some(true),
            ),
            (
                InteractionMode::Default,
                RuntimeMode::FullAccess,
                &["--dangerously-skip-permissions"][..],
                None,
            ),
            (
                InteractionMode::Plan,
                RuntimeMode::ApprovalRequired,
                &["--permission-mode", "plan"][..],
                None,
            ),
            (
                InteractionMode::Plan,
                RuntimeMode::FullAccess,
                &["--permission-mode", "plan"][..],
                None,
            ),
        ] {
            for injected in [false, true] {
                let mut req = request(ProviderId::Claude);
                req.interaction_mode = interaction;
                req.runtime_mode = runtime;
                if !injected {
                    req.mcp_injection = None;
                }
                let mut cmd = ClaudeDriver::new("claude").command();
                claude_args(&mut cmd, &req);
                let args = args(&cmd);
                let start = args
                    .iter()
                    .position(|arg| arg == "existing session")
                    .unwrap()
                    + 1;
                let end = args
                    .iter()
                    .position(|arg| arg == "--allowedTools" || arg == "--mcp-config")
                    .unwrap_or(args.len());
                assert_eq!(
                    &args[start..end],
                    permissions,
                    "{interaction:?} {runtime:?}"
                );
                let allowed: Vec<_> = args
                    .iter()
                    .skip_while(|arg| *arg != "--allowedTools")
                    .skip(1)
                    .take_while(|arg| !arg.starts_with("--"))
                    .cloned()
                    .collect();
                match merge.filter(|_| injected) {
                    None => assert!(!args.contains(&"--allowedTools".to_owned())),
                    Some(merge) => {
                        assert!(allowed.iter().all(|tool| tool.starts_with("mcp__t3rs__")));
                        assert!(allowed.contains(&"mcp__t3rs__swarm_post_message".to_owned()));
                        assert!(allowed.contains(&"mcp__t3rs__delegate_task".to_owned()));
                        assert_eq!(
                            allowed.contains(&"mcp__t3rs__task_merge".to_owned()),
                            merge,
                            "{runtime:?}"
                        );
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn codex_resume_effort_images_and_mcp_overrides() {
        let mut req = request(ProviderId::Codex);
        req.runtime_mode = RuntimeMode::FullAccess;
        let mut cmd = CodexDriver::new("codex").command();
        let Input::Text(prompt) = codex_args(&mut cmd, &req) else {
            panic!("expected plain text input")
        };
        assert!(args(&cmd).iter().all(|arg| !arg.contains("fixture-token")));
        assert_token_env(&cmd);
        assert_eq!(
            args(&cmd),
            [
                "exec",
                "resume",
                "existing session",
                "--json",
                "-m",
                "test-model",
                "--skip-git-repo-check",
                "-c",
                r#"model_reasoning_effort="high""#,
                "-i",
                "/attachments/picture.png",
                "--dangerously-bypass-approvals-and-sandbox",
                "-c",
                r#"mcp_servers.t3rs.command="/test tools/t3d""#,
                "-c",
                r#"mcp_servers.t3rs.args=["mcp","--url","http://127.0.0.1:3780","--thread-id","00000000-0000-0000-0000-000000000000"]"#,
                "-c",
                r#"mcp_servers.t3rs.env_vars=["T3_MCP_TOKEN"]"#,
                "-",
            ]
        );
        assert_eq!(
            prompt,
            "hello\n\nAttachments (file paths):\n- /attachments/notes.txt"
        );
    }

    fn assert_token_env(cmd: &Command) {
        assert!(cmd.as_std().get_envs().any(|(key, value)| {
            key == "T3_MCP_TOKEN" && value.is_some_and(|value| value == "fixture-token")
        }));
        assert!(
            cmd.as_std()
                .get_envs()
                .any(|(key, value)| { key == "T3_BEARER_TOKEN" && value.is_none() })
        );
    }

    #[tokio::test]
    async fn provider_permissions_follow_runtime_and_plan_modes() {
        for (runtime, codex_flags, opencode_auto) in [
            (RuntimeMode::ApprovalRequired, &[][..], false),
            (
                RuntimeMode::AutoAcceptEdits,
                &["-s", "workspace-write"][..],
                false,
            ),
            (
                RuntimeMode::FullAccess,
                &["--dangerously-bypass-approvals-and-sandbox"][..],
                true,
            ),
        ] {
            for interaction in [InteractionMode::Default, InteractionMode::Plan] {
                let plan = interaction == InteractionMode::Plan;
                let mut req = test_request(ProviderId::Codex);
                req.resume_session_id = Some("fixture-session".into());
                req.runtime_mode = runtime;
                req.interaction_mode = interaction;

                let mut cmd = CodexDriver::new("codex").command();
                codex_args(&mut cmd, &req);
                let codex = args(&cmd);
                let permissions: Vec<_> = codex
                    .iter()
                    .map(String::as_str)
                    .filter(|arg| {
                        matches!(
                            *arg,
                            "-s" | "read-only"
                                | "workspace-write"
                                | "--full-auto"
                                | "--dangerously-bypass-approvals-and-sandbox"
                        )
                    })
                    .collect();
                assert_eq!(
                    permissions,
                    if plan {
                        &["-s", "read-only"]
                    } else {
                        codex_flags
                    }
                );
                if plan {
                    assert_eq!(&codex[..4], ["exec", "-s", "read-only", "resume"]);
                }

                let mut cmd = OpenCodeDriver::new("opencode").command();
                opencode_args(&mut cmd, &req);
                assert_eq!(
                    args(&cmd).iter().any(|arg| arg == "--auto"),
                    opencode_auto && !plan
                );
            }
        }
    }

    #[tokio::test]
    async fn opencode_resume_attachments_mode_and_positional_prompt() {
        let mut req = request(ProviderId::OpenCode);
        req.interaction_mode = InteractionMode::Plan;
        req.runtime_mode = RuntimeMode::AutoAcceptEdits;
        req.model_selection.agent = Some("build".into());
        req.prompt = "--version and literal text".into();
        let mut cmd = OpenCodeDriver::new("opencode").command();
        assert!(matches!(opencode_args(&mut cmd, &req), Input::None));
        assert_eq!(
            args(&cmd),
            [
                "run",
                "--format",
                "json",
                "--thinking",
                "--print-logs",
                "--log-level",
                "ERROR",
                "-m",
                "test-model",
                "--variant",
                "high",
                "--agent",
                "plan",
                "--dir",
                "/workspace with spaces",
                "-s",
                "existing session",
                "-f",
                "/attachments/picture.png",
                "-f",
                "/attachments/notes.txt",
                "--",
                "--version and literal text",
            ]
        );
    }

    #[test]
    fn cli_drivers_report_mcp_capability() {
        assert!(ClaudeDriver::new("claude").supports_mcp());
        assert!(CodexDriver::new("codex").supports_mcp());
        assert!(OpenCodeDriver::new("opencode").supports_mcp());
    }

    #[tokio::test]
    async fn opencode_injects_mcp_via_env_without_embedding_secret() {
        let req = request(ProviderId::OpenCode);
        let mut cmd = OpenCodeDriver::new("opencode").command();
        assert!(matches!(opencode_args(&mut cmd, &req), Input::None));

        assert!(args(&cmd).iter().all(|arg| !arg.contains("fixture-token")));
        assert_token_env(&cmd);

        let config_raw = cmd
            .as_std()
            .get_envs()
            .find_map(|(key, value)| {
                (key == "OPENCODE_CONFIG_CONTENT")
                    .then(|| value.and_then(|val| val.to_str()))
                    .flatten()
            })
            .expect("OPENCODE_CONFIG_CONTENT env should be set")
            .to_owned();
        assert!(!config_raw.contains("fixture-token"));
        let config: serde_json::Value = serde_json::from_str(&config_raw).unwrap();
        assert_eq!(
            config,
            json!({
                "mcp": {
                    "t3rs": {
                        "type": "local",
                        "command": [
                            "/test tools/t3d",
                            "mcp",
                            "--url",
                            "http://127.0.0.1:3780",
                            "--thread-id",
                            "00000000-0000-0000-0000-000000000000"
                        ],
                        "environment": {
                            "T3_MCP_TOKEN": "{env:T3_MCP_TOKEN}"
                        }
                    }
                }
            })
        );

        let plain_req = test_request(ProviderId::OpenCode);
        let mut plain_cmd = OpenCodeDriver::new("opencode").command();
        opencode_args(&mut plain_cmd, &plain_req);
        assert!(
            plain_cmd
                .as_std()
                .get_envs()
                .any(|(key, value)| key == "T3_MCP_TOKEN" && value.is_none())
        );
        assert!(
            plain_cmd
                .as_std()
                .get_envs()
                .all(|(key, _)| key != "OPENCODE_CONFIG_CONTENT")
        );
    }

    #[tokio::test]
    async fn every_provider_command_disables_telemetry() {
        for command in [
            ClaudeDriver::new("claude").command(),
            CodexDriver::new("codex").command(),
            OpenCodeDriver::new("opencode").command(),
        ] {
            for key in [
                "DO_NOT_TRACK",
                "DISABLE_TELEMETRY",
                "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
            ] {
                assert!(
                    command
                        .as_std()
                        .get_envs()
                        .any(|(name, value)| name == key && value.unwrap() == "1")
                );
            }
        }
    }

    #[test]
    fn swiftcua_mcp_is_never_injected_into_llm_clis() {
        for (interaction_mode, profile, computer_use_enabled) in [
            (
                InteractionMode::Default,
                McpToolProfile::Orchestrator,
                false,
            ),
            (InteractionMode::Default, McpToolProfile::Orchestrator, true),
            (InteractionMode::Plan, McpToolProfile::Orchestrator, true),
            (InteractionMode::Default, McpToolProfile::Worker, true),
        ] {
            let mut req = request(ProviderId::Claude);
            req.interaction_mode = interaction_mode;
            let spec = req.mcp_injection.as_mut().unwrap();
            spec.cua_binary_path = Some(PathBuf::from(
                "/Applications/SwiftCUA.app/Contents/MacOS/cua",
            ));
            spec.computer_use_enabled = computer_use_enabled;
            spec.tool_profile = profile;

            let mut claude_cmd = Command::new("claude");
            claude_args(&mut claude_cmd, &req);
            let claude_args_vec = args(&claude_cmd);
            let idx = claude_args_vec
                .iter()
                .position(|a| a == "--mcp-config")
                .unwrap();
            let mcp: serde_json::Value = serde_json::from_str(&claude_args_vec[idx + 1]).unwrap();
            assert!(mcp["mcpServers"].get("swiftcua").is_none());

            let mut codex_cmd = Command::new("codex");
            codex_args(&mut codex_cmd, &req);
            let codex_args_vec = args(&codex_cmd);
            assert!(codex_args_vec.iter().all(|arg| !arg.contains("swiftcua")));

            let mut opencode_cmd = Command::new("opencode");
            opencode_args(&mut opencode_cmd, &req);
            let oc_env = opencode_cmd
                .as_std()
                .get_envs()
                .find(|(k, _)| *k == "OPENCODE_CONFIG_CONTENT")
                .and_then(|(_, v)| v)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let oc_json: serde_json::Value = serde_json::from_str(&oc_env).unwrap();
            assert!(oc_json["mcp"].get("swiftcua").is_none());
        }
        let base_tools = preapproved_t3rs_tools(RuntimeMode::AutoAcceptEdits, McpToolProfile::Base);
        assert_eq!(base_tools.len(), McpToolProfile::BASE_TOOLS.len());
        assert!(base_tools.iter().all(|t| !t.contains("delegate_task")));
        let worker_tools =
            preapproved_t3rs_tools(RuntimeMode::AutoAcceptEdits, McpToolProfile::Worker);
        assert_eq!(worker_tools.len(), McpToolProfile::WORKER_TOOLS.len());
        assert!(worker_tools.iter().all(|t| !t.contains("swarm_add_worker")));
        assert!(worker_tools.iter().all(|t| !t.contains("compaction_econ")));
    }

    #[test]
    fn codex_and_claude_resume_args_are_deterministic_for_prompt_cache() {
        let codex_req = request(ProviderId::Codex);
        let mut c1 = Command::new("codex");
        codex_args(&mut c1, &codex_req);
        let mut c2 = Command::new("codex");
        codex_args(&mut c2, &codex_req);
        assert_eq!(args(&c1), args(&c2));

        let claude_req = request(ProviderId::Claude);
        let mut k1 = Command::new("claude");
        claude_args(&mut k1, &claude_req);
        let mut k2 = Command::new("claude");
        claude_args(&mut k2, &claude_req);
        assert_eq!(args(&k1), args(&k2));
    }

    #[test]
    fn worker_explicit_effort_is_forwarded_to_all_cli_drivers() {
        for effort in ["low", "xhigh"] {
            let mut claude_req = request(ProviderId::Claude);
            claude_req.mcp_injection.as_mut().unwrap().tool_profile = McpToolProfile::Worker;
            claude_req.model_selection.effort = Some(effort.into());
            let mut claude_cmd = Command::new("claude");
            claude_args(&mut claude_cmd, &claude_req);
            let claude_v = args(&claude_cmd);
            let idx = claude_v.iter().position(|a| a == "--effort").unwrap();
            assert_eq!(claude_v[idx + 1], effort);

            let mut codex_req = request(ProviderId::Codex);
            codex_req.mcp_injection.as_mut().unwrap().tool_profile = McpToolProfile::Worker;
            codex_req.model_selection.effort = Some(effort.into());
            let mut codex_cmd = Command::new("codex");
            codex_args(&mut codex_cmd, &codex_req);
            assert!(args(&codex_cmd).contains(&format!("model_reasoning_effort=\"{effort}\"")));

            let mut opencode_req = request(ProviderId::OpenCode);
            opencode_req.mcp_injection.as_mut().unwrap().tool_profile = McpToolProfile::Worker;
            opencode_req.model_selection.effort = Some(effort.into());
            let mut opencode_cmd = Command::new("opencode");
            opencode_args(&mut opencode_cmd, &opencode_req);
            let oc_v = args(&opencode_cmd);
            let oc_idx = oc_v.iter().position(|a| a == "--variant").unwrap();
            assert_eq!(oc_v[oc_idx + 1], effort);
        }
    }

    #[test]
    fn codex_rejects_option_like_resume_session_id_and_antigravity_binds_leading_dash_prompt() {
        for unsafe_session in [
            "--dangerously-bypass-approvals-and-sandbox",
            "-c",
            " --last",
            "",
            "   ",
            "valid\nid",
        ] {
            let mut req = test_request(ProviderId::Codex);
            req.resume_session_id = Some(unsafe_session.into());
            let mut cmd = Command::new("codex");
            codex_args(&mut cmd, &req);
            let argv = args(&cmd);
            assert!(
                !argv.iter().any(|arg| arg == "resume"),
                "unsafe session {unsafe_session:?} must not emit resume: {argv:?}"
            );
            assert!(
                !argv.iter().any(|arg| arg == unsafe_session),
                "unsafe session {unsafe_session:?} must not appear in argv: {argv:?}"
            );
        }

        let mut agy_req = test_request(ProviderId::Antigravity);
        agy_req.prompt = "--dangerously-skip-permissions".into();
        let mut agy_cmd = Command::new("agy");
        antigravity_args(&mut agy_cmd, &agy_req);
        let agy_argv = args(&agy_cmd);
        assert!(
            agy_argv
                .iter()
                .any(|arg| arg == "--print=--dangerously-skip-permissions"),
            "{agy_argv:?}"
        );
        assert!(
            !agy_argv
                .iter()
                .any(|arg| arg == "--dangerously-skip-permissions"),
            "{agy_argv:?}"
        );
    }
}
