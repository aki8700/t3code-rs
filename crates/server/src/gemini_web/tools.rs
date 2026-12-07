//! Clean-room read-only local tool loop and turn/conversation guard for Gemini Web.
//!
//! Inspired by SuperAssistant G's provenance and anti-replay invariants:
//! 1. Historical tool calls from earlier turns are never re-executed.
//! 2. Already-executed tool fingerprints are persisted across T3 restarts.
//! 3. Late tool results are dropped if the browser navigated to a different conversation.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const MAX_TOOL_OUTPUT_BYTES: usize = 16 * 1024;
const MAX_GREP_MATCHES: usize = 50;

/// Parsed `t3-tool` invocation emitted inside a Gemini Web response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallRequest {
    pub tool: String,
    #[serde(default)]
    pub args: Value,
}

/// Structured outcome of executing one local read-only tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolExecutionResult {
    pub tool: String,
    pub fingerprint: String,
    pub ok: bool,
    pub output: String,
}

/// Reason `TurnToolGate` refused to execute or deliver a tool result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolGateRejection {
    ConversationMismatch { expected: String, actual: String },
    HistoricalTurn { current: usize, requested: usize },
    AlreadyExecuted { fingerprint: String },
    StaleConversation { expected: String, actual: String },
}

impl ToolGateRejection {
    pub fn message(&self) -> String {
        match self {
            Self::ConversationMismatch { expected, actual } => {
                format!(
                    "会話 URL が一致しないためツール実行を拒否しました (expected={expected}, actual={actual})"
                )
            }
            Self::HistoricalTurn { current, requested } => {
                format!("過去ターン ({requested} < {current}) のツール呼び出しは再実行しません")
            }
            Self::AlreadyExecuted { fingerprint } => {
                format!("実行済みのツール呼び出し ({fingerprint}) は再実行しません")
            }
            Self::StaleConversation { expected, actual } => {
                format!(
                    "ブラウザの会話が切り替わったためツール結果の送信を中止しました (expected={expected}, actual={actual})"
                )
            }
        }
    }
}

/// Enforces conversation provenance and anti-replay guarantees for local tool execution.
#[derive(Debug, Clone)]
pub struct TurnToolGate {
    conversation_url: String,
    current_turn_index: usize,
    executed_ids: HashSet<String>,
}

impl TurnToolGate {
    pub fn new(
        conversation_url: String,
        current_turn_index: usize,
        executed_ids: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            conversation_url,
            current_turn_index,
            executed_ids: executed_ids.into_iter().collect(),
        }
    }

    pub fn update_conversation(&mut self, conversation_url: String, current_turn_index: usize) {
        self.conversation_url = conversation_url;
        self.current_turn_index = current_turn_index;
    }

    pub fn executed_ids_vec(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.executed_ids.iter().cloned().collect();
        ids.sort();
        ids
    }

    /// Computes a deterministic fingerprint for `(tool, args)` using BLAKE3.
    pub fn call_fingerprint(tool: &str, args: &Value) -> String {
        let canonical = canonical_json(args);
        let input = format!("{tool}:{canonical}");
        let hash = blake3::hash(input.as_bytes());
        hash.to_hex()[..16].to_owned()
    }

    pub fn check_execution(
        &self,
        origin_url: &str,
        turn_index: usize,
        fingerprint: &str,
    ) -> Result<(), ToolGateRejection> {
        if !urls_match(&self.conversation_url, origin_url) {
            return Err(ToolGateRejection::ConversationMismatch {
                expected: self.conversation_url.clone(),
                actual: origin_url.to_owned(),
            });
        }
        if turn_index < self.current_turn_index {
            return Err(ToolGateRejection::HistoricalTurn {
                current: self.current_turn_index,
                requested: turn_index,
            });
        }
        if self.executed_ids.contains(fingerprint) {
            return Err(ToolGateRejection::AlreadyExecuted {
                fingerprint: fingerprint.to_owned(),
            });
        }
        Ok(())
    }

    pub fn check_delivery(&self, current_browser_url: &str) -> Result<(), ToolGateRejection> {
        if !urls_match(&self.conversation_url, current_browser_url) {
            return Err(ToolGateRejection::StaleConversation {
                expected: self.conversation_url.clone(),
                actual: current_browser_url.to_owned(),
            });
        }
        Ok(())
    }

    pub fn mark_executed(&mut self, fingerprint: String) {
        self.executed_ids.insert(fingerprint);
    }
}

fn urls_match(expected: &str, actual: &str) -> bool {
    fn norm(u: &str) -> &str {
        u.split(['?', '#'])
            .next()
            .unwrap_or(u)
            .trim_end_matches('/')
    }
    if expected.is_empty() || actual.is_empty() {
        return expected == actual;
    }
    norm(expected) == norm(actual)
}

fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let entries: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{}:{}", json!(k), canonical_json(&map[k])))
                .collect();
            format!("{{{}}}", entries.join(","))
        }
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", parts.join(","))
        }
        other => other.to_string(),
    }
}

/// If the prompt starts with `--tools`, strips the flag and attaches concise read-only tool instructions.
/// Enables the read-only tools for a `--tools` prompt or any swarm turn, whose
/// prompt starts with project instructions or the board header instead.
pub fn maybe_prepare_prompt(raw_prompt: &str, is_swarm: bool) -> (String, bool) {
    let trimmed = raw_prompt.trim_start();
    let flagged = trimmed
        .strip_prefix("--tools")
        .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace));
    if flagged.is_some() || is_swarm {
        let user_body = flagged.unwrap_or(trimmed).trim();
        let prompt = format!(
            "ローカル読み取り専用ツールを使用できます。必要な場合のみ ```t3-tool\\n{{\"tool\":\"<name>\",\"args\":{{...}}}}\\n``` 形式で 1 ブロックずつ出力してください。\n利用可能ツール: read_file(path, start_line?, end_line?), code_grep(query, path?), git_status(), git_diff(path?, staged?)\n\n{user_body}"
        );
        return (prompt, true);
    }
    (raw_prompt.to_owned(), false)
}

/// Extracts ` ```t3-tool ... ``` ` JSON tool call blocks from a model response.
/// Reads tool calls from rendered code blocks, whose fence language is not kept.
pub fn parse_tool_call_blocks(blocks: &[String]) -> Vec<ToolCallRequest> {
    blocks
        .iter()
        .filter_map(|block| serde_json::from_str::<ToolCallRequest>(block.trim()).ok())
        .filter(|req| !req.tool.trim().is_empty())
        .collect()
}

pub fn parse_tool_calls(response_text: &str) -> Vec<ToolCallRequest> {
    let mut calls = Vec::new();
    let mut rest = response_text;
    while let Some(start_idx) = rest.find("```t3-tool") {
        let after_fence = &rest[start_idx + "```t3-tool".len()..];
        let Some(newline_offset) = after_fence.find('\n') else {
            break;
        };
        let body_start = &after_fence[newline_offset + 1..];
        let Some(end_idx) = body_start.find("```") else {
            break;
        };
        let json_block = body_start[..end_idx].trim();
        if let Ok(req) = serde_json::from_str::<ToolCallRequest>(json_block)
            && !req.tool.trim().is_empty()
        {
            calls.push(req);
        }
        rest = &body_start[end_idx + 3..];
    }
    calls
}

/// Formats tool execution outputs into a follow-up message for the same Gemini Web conversation.
pub fn format_tool_results_message(results: &[ToolExecutionResult]) -> String {
    let mut out = String::from("T3 ローカルツール実行結果:\n");
    for result in results {
        let status = if result.ok { "ok" } else { "error" };
        out.push_str(&format!(
            "\n[tool={} id={} status={}]\n```\n{}\n```\n",
            result.tool, result.fingerprint, status, result.output
        ));
    }
    out.push_str("\n上記の結果を踏まえて回答を続けてください。");
    out
}

/// Executes one read-only tool confined strictly inside `workspace_dir`.
pub fn execute_readonly_tool(workspace_dir: &Path, req: &ToolCallRequest) -> ToolExecutionResult {
    let fingerprint = TurnToolGate::call_fingerprint(&req.tool, &req.args);
    let outcome = match req.tool.as_str() {
        "read_file" => run_read_file(workspace_dir, &req.args),
        "code_grep" => run_code_grep(workspace_dir, &req.args),
        "git_status" => run_git_status(workspace_dir),
        "git_diff" => run_git_diff(workspace_dir, &req.args),
        other => Err(format!(
            "unsupported or mutating tool '{other}'; only read_file, code_grep, git_status, git_diff are allowed"
        )),
    };
    match outcome {
        Ok(output) => ToolExecutionResult {
            tool: req.tool.clone(),
            fingerprint,
            ok: true,
            output: truncate_utf8(&output, MAX_TOOL_OUTPUT_BYTES),
        },
        Err(err) => ToolExecutionResult {
            tool: req.tool.clone(),
            fingerprint,
            ok: false,
            output: err,
        },
    }
}

fn resolve_contained_path(workspace_dir: &Path, rel: &str) -> Result<PathBuf, String> {
    if rel.trim().is_empty() {
        return Err("path is required".into());
    }
    let candidate = Path::new(rel);
    if candidate.is_absolute() {
        return Err("absolute paths are not allowed; use a path relative to workspace".into());
    }
    let root = fs::canonicalize(workspace_dir)
        .map_err(|e| format!("cannot canonicalize workspace: {e}"))?;
    let joined = root.join(candidate);
    let resolved = fs::canonicalize(&joined).map_err(|e| format!("cannot open '{rel}': {e}"))?;
    if !resolved.starts_with(&root) {
        return Err(format!("path '{rel}' escapes workspace"));
    }
    Ok(resolved)
}

fn run_read_file(workspace_dir: &Path, args: &Value) -> Result<String, String> {
    let rel = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing string arg 'path'".to_owned())?;
    let path = resolve_contained_path(workspace_dir, rel)?;
    let content = fs::read_to_string(&path).map_err(|e| format!("failed to read '{rel}': {e}"))?;
    let start_line = args
        .get("start_line")
        .and_then(Value::as_u64)
        .map(|v| usize::try_from(v).unwrap_or(1).max(1))
        .unwrap_or(1);
    let end_line = args
        .get("end_line")
        .and_then(Value::as_u64)
        .map(|v| usize::try_from(v).unwrap_or(usize::MAX));

    let mut out = String::new();
    for (idx, line) in content.lines().enumerate() {
        let lineno = idx + 1;
        if lineno < start_line {
            continue;
        }
        if let Some(end) = end_line
            && lineno > end
        {
            break;
        }
        out.push_str(&format!("{lineno}: {line}\n"));
    }
    Ok(out)
}

fn run_code_grep(workspace_dir: &Path, args: &Value) -> Result<String, String> {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing non-empty string arg 'query'".to_owned())?;

    let mut cmd = Command::new("git");
    cmd.current_dir(workspace_dir)
        .args(["grep", "-n", "-F", "--", query]);
    if let Some(rel) = args.get("path").and_then(Value::as_str) {
        let resolved = resolve_contained_path(workspace_dir, rel)?;
        let root = fs::canonicalize(workspace_dir)
            .map_err(|e| format!("cannot canonicalize workspace: {e}"))?;
        let rel_clean = resolved
            .strip_prefix(&root)
            .map_err(|_| "path escapes workspace".to_owned())?;
        cmd.arg(rel_clean);
    }

    let output = cmd
        .output()
        .map_err(|e| format!("failed to run git grep: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if output.status.success() {
        let limited: Vec<&str> = stdout.lines().take(MAX_GREP_MATCHES).collect();
        return Ok(limited.join("\n"));
    }
    if output.status.code() == Some(1) {
        return Ok("(no matches)".into());
    }
    Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
}

fn run_git_status(workspace_dir: &Path) -> Result<String, String> {
    let output = Command::new("git")
        .current_dir(workspace_dir)
        .args(["status", "--short"])
        .output()
        .map_err(|e| format!("failed to run git status: {e}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    Ok(if text.is_empty() {
        "(clean)".into()
    } else {
        text
    })
}

fn run_git_diff(workspace_dir: &Path, args: &Value) -> Result<String, String> {
    let staged = args.get("staged").and_then(Value::as_bool).unwrap_or(false);
    let mut cmd = Command::new("git");
    cmd.current_dir(workspace_dir).arg("diff");
    if staged {
        cmd.arg("--cached");
    }
    if let Some(rel) = args.get("path").and_then(Value::as_str) {
        let resolved = resolve_contained_path(workspace_dir, rel)?;
        let root = fs::canonicalize(workspace_dir)
            .map_err(|e| format!("cannot canonicalize workspace: {e}"))?;
        let rel_clean = resolved
            .strip_prefix(&root)
            .map_err(|_| "path escapes workspace".to_owned())?;
        cmd.arg("--").arg(rel_clean);
    }
    let output = cmd
        .output()
        .map_err(|e| format!("failed to run git diff: {e}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    Ok(if text.is_empty() {
        "(empty diff)".into()
    } else {
        text
    })
}

fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n...(truncated)", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_tool_gate_blocks_replay_history_and_stale_conversation() {
        let mut gate = TurnToolGate::new(
            "https://gemini.google.com/app/conv_1".into(),
            2,
            ["old_fp".to_owned()],
        );
        let fp = TurnToolGate::call_fingerprint("read_file", &json!({"path": "Cargo.toml"}));
        assert!(
            gate.check_execution("https://gemini.google.com/app/conv_1", 2, &fp)
                .is_ok()
        );
        assert!(matches!(
            gate.check_execution("https://gemini.google.com/app/conv_1", 1, &fp),
            Err(ToolGateRejection::HistoricalTurn { .. })
        ));
        assert!(matches!(
            gate.check_execution("https://gemini.google.com/app/conv_1", 2, "old_fp"),
            Err(ToolGateRejection::AlreadyExecuted { .. })
        ));
        assert!(matches!(
            gate.check_execution("https://gemini.google.com/app/conv_other", 2, &fp),
            Err(ToolGateRejection::ConversationMismatch { .. })
        ));

        gate.mark_executed(fp.clone());
        assert!(matches!(
            gate.check_execution("https://gemini.google.com/app/conv_1", 2, &fp),
            Err(ToolGateRejection::AlreadyExecuted { .. })
        ));
        assert!(matches!(
            gate.check_delivery("https://gemini.google.com/app/conv_other"),
            Err(ToolGateRejection::StaleConversation { .. })
        ));
    }

    #[test]
    fn executes_read_file_and_blocks_path_traversal() {
        let dir = std::env::temp_dir().join(format!("t3-gweb-tools-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("hello.txt"), "line1\nline2\nline3\n").unwrap();

        let ok = execute_readonly_tool(
            &dir,
            &ToolCallRequest {
                tool: "read_file".into(),
                args: json!({"path": "hello.txt", "start_line": 2, "end_line": 3}),
            },
        );
        assert!(ok.ok);
        assert!(ok.output.contains("2: line2"));
        assert!(!ok.output.contains("1: line1"));

        let escaped = execute_readonly_tool(
            &dir,
            &ToolCallRequest {
                tool: "read_file".into(),
                args: json!({"path": "../etc/passwd"}),
            },
        );
        assert!(!escaped.ok);
        assert!(escaped.output.contains("escapes") || escaped.output.contains("cannot open"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_t3_tool_blocks_and_prepares_tools_flag() {
        let (prepared, enabled) = maybe_prepare_prompt("--tools Cargo.toml を読んで", false);
        assert!(enabled);
        assert!(prepared.contains("read_file"));
        assert!(prepared.ends_with("Cargo.toml を読んで"));

        let (plain, plain_enabled) = maybe_prepare_prompt("普通の質問", false);
        assert!(!plain_enabled);
        assert_eq!(plain, "普通の質問");

        let brief =
            "Swarm board b.\nYou are w.\nYour swarm brief from coordinator:\nAGENTS.md を要約";
        let (swarm, swarm_enabled) = maybe_prepare_prompt(brief, true);
        assert!(swarm_enabled);
        assert!(swarm.contains("read_file"));
        assert!(swarm.ends_with(brief));

        // Rendered Gemini text keeps only the code, not the `t3-tool` fence.
        let rendered = vec![
            "{\"tool\":\"read_file\",\"args\":{\"path\":\"NOTE.md\"}}".to_owned(),
            "fn main() {}".to_owned(),
        ];
        let from_blocks = parse_tool_call_blocks(&rendered);
        assert_eq!(from_blocks.len(), 1);
        assert_eq!(from_blocks[0].args["path"], "NOTE.md");

        let parsed = parse_tool_calls(
            "確認します。\n```t3-tool\n{\"tool\":\"read_file\",\"args\":{\"path\":\"README.md\"}}\n```\n",
        );
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].tool, "read_file");
    }
}
