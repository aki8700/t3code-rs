use std::sync::OnceLock;

use serde_json::{Value, json};
use t3_core::{CoreError, CoreResult, McpToolProfile};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ToolId {
    OrchestratorCapabilities,
    PauseAll,
    SwarmStatus,
    SwarmAddWorker,
    SwarmPostMessage,
    SwarmReadBoard,
    SwarmKillWorker,
    DelegateTask,
    TaskStatus,
    TaskCancel,
    TaskDiff,
    TaskMerge,
    ThreadList,
    ThreadRead,
    ThreadSend,
    ThreadFork,
    OrchStats,
    CodeIndex,
    CodeSlice,
    CodeGrep,
    CodeDiff,
    CodeEdit,
    MemorySave,
    MemoryRecall,
    MemoryForget,
    CanvasPut,
    CanvasList,
    CanvasDelete,
    CompactionEcon,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ToolAnnotations {
    pub(super) read_only_hint: bool,
    pub(super) destructive_hint: bool,
    pub(super) idempotent_hint: bool,
}

impl ToolAnnotations {
    const READ_ONLY: Self = Self {
        read_only_hint: true,
        destructive_hint: false,
        idempotent_hint: true,
    };
    const MUTATING: Self = Self {
        read_only_hint: false,
        destructive_hint: false,
        idempotent_hint: false,
    };
    const MUTATING_IDEMPOTENT: Self = Self {
        read_only_hint: false,
        destructive_hint: false,
        idempotent_hint: true,
    };
    const DESTRUCTIVE_IDEMPOTENT: Self = Self {
        read_only_hint: false,
        destructive_hint: true,
        idempotent_hint: true,
    };
    const DESTRUCTIVE: Self = Self {
        read_only_hint: false,
        destructive_hint: true,
        idempotent_hint: false,
    };

    fn to_json(self) -> Value {
        json!({
            "readOnlyHint": self.read_only_hint,
            "destructiveHint": self.destructive_hint,
            "idempotentHint": self.idempotent_hint,
        })
    }
}

pub(super) struct ToolRegistration {
    pub(super) id: ToolId,
    name: &'static str,
    listing: Value,
}

impl ToolRegistration {
    pub(super) fn allows(&self, profile: McpToolProfile) -> bool {
        match self.id {
            // The shared provider allowlists cover the existing tools. Keep the new
            // tools out of provider preapproval until the shared policy includes them.
            ToolId::CodeEdit
            | ToolId::MemorySave
            | ToolId::MemoryRecall
            | ToolId::MemoryForget
            | ToolId::CanvasPut
            | ToolId::CanvasList
            | ToolId::CanvasDelete => profile != McpToolProfile::Base,
            _ => profile.allows_tool(self.name),
        }
    }

    pub(super) fn validate_arguments(&self, args: &Value) -> CoreResult<()> {
        let aliases: &[&str] = match self.id {
            ToolId::TaskDiff | ToolId::TaskMerge => &["task_id"],
            _ => &[],
        };
        validate_schema_argument_keys(&self.listing["inputSchema"], args, self.name, aliases)
    }
}

pub(super) fn lookup(name: &str) -> Option<&'static ToolRegistration> {
    tool_registry().iter().find(|tool| tool.name == name)
}

pub(super) fn list(profile: McpToolProfile) -> Vec<&'static Value> {
    tool_registry()
        .iter()
        .filter(|tool| tool.allows(profile))
        .map(|tool| &tool.listing)
        .collect()
}

fn validate_schema_argument_keys(
    schema: &Value,
    args: &Value,
    path: &str,
    aliases: &[&str],
) -> CoreResult<()> {
    let Some(properties) = schema["properties"].as_object() else {
        return Ok(());
    };
    let Some(arguments) = args.as_object() else {
        return Ok(());
    };

    let mut valid_keys = properties.keys().cloned().collect::<Vec<_>>();
    valid_keys.extend(aliases.iter().map(|alias| (*alias).to_owned()));
    valid_keys.sort();
    valid_keys.dedup();

    let unknown = arguments
        .keys()
        .filter(|key| valid_keys.binary_search(key).is_err())
        .cloned()
        .collect::<Vec<_>>();
    if !unknown.is_empty() {
        let valid = if valid_keys.is_empty() {
            "(none)".to_owned()
        } else {
            valid_keys.join(", ")
        };
        return Err(CoreError::InvalidArgument(format!(
            "unknown argument key(s) for {path}: {}; valid keys: {valid}",
            unknown.join(", ")
        )));
    }

    for (key, value) in arguments {
        if let Some(property_schema) = properties.get(key) {
            validate_schema_argument_keys(property_schema, value, &format!("{path}.{key}"), &[])?;
        }
    }
    Ok(())
}

fn tool_registry() -> &'static [ToolRegistration] {
    static REGISTRY: OnceLock<Vec<ToolRegistration>> = OnceLock::new();
    REGISTRY.get_or_init(build_tool_registry).as_slice()
}

fn build_tool_registry() -> Vec<ToolRegistration> {
    let string = json!({"type": "string"});
    let string_list = json!({"type": "array", "items": {"type": "string"}});
    let uuid = json!({"type": "string", "format": "uuid"});
    let limit = json!({"type": "integer", "minimum": 0});
    let swarm_limit = json!({"type": "integer", "minimum": 0, "default": 20});
    let provider =
        json!({"enum": ["claude", "codex", "open-code", "opencode", "antigravity", "mock"]});
    let handoff = json!({
        "type": "object",
        "properties": {
            "status": string,
            "facts": string_list,
            "evidence": string_list,
            "uncertainties": string_list,
            "files": string_list,
            "next_action": string
        },
        "required": ["status", "next_action"],
        "additionalProperties": false
    });
    let make = |id,
                name: &'static str,
                description: &str,
                properties: Value,
                required: &[&str],
                annotations: ToolAnnotations| {
        let input_schema = json!({
            "type": "object", "properties": properties, "required": required,
            "additionalProperties": false
        });
        ToolRegistration {
            id,
            name,
            listing: json!({
                "name": name,
                "description": description,
                "inputSchema": input_schema,
                "annotations": annotations.to_json()
            }),
        }
    };
    vec![
        make(
            ToolId::OrchestratorCapabilities,
            "orchestrator_capabilities",
            "List provider health and curated models by tier.",
            json!({}),
            &[],
            ToolAnnotations::READ_ONLY,
        ),
        make(
            ToolId::PauseAll,
            "pause_all",
            "Pause or resume unattended run dispatch for this server. Running turns finish and direct user messages can still start.",
            json!({"paused": {"type": "boolean"}}),
            &["paused"],
            ToolAnnotations::MUTATING_IDEMPOTENT,
        ),
        make(
            ToolId::SwarmStatus,
            "swarm_status",
            "Get compact swarm status with live member records (killed members only as killed_count), worktree changed files, commits behind each base branch, and files shared by multiple workers.",
            json!({"thread_id": uuid}),
            &[],
            ToolAnnotations::READ_ONLY,
        ),
        make(
            ToolId::SwarmAddWorker,
            "swarm_add_worker",
            "Start a named worker and return its member record with brief_chars (not the brief text). The brief states the objective, expected output, boundaries, effort budget and stop condition.",
            json!({"thread_id": uuid, "name": string, "brief": string, "provider": {"enum":["claude","codex","open-code","opencode","antigravity","mock","gemini-app","gemini-web"]},
                "model": string, "effort": string, "isolation": {"enum": ["shared", "worktree"]},
                "role": {"enum": ["worker", "reviewer"]},
                "idempotency_key": string}),
            &["name", "brief"],
            ToolAnnotations::MUTATING,
        ),
        make(
            ToolId::SwarmPostMessage,
            "swarm_post_message",
            "Post to this swarm and return seq, board_id, and names of members woken. @name, @all, and @coordinator wake addressed members, up to a wake depth limit. At most 4096 bytes: report once and pass longer details as a file path.",
            json!({"thread_id": uuid, "text": string, "handoff": handoff, "idempotency_key": string}),
            &[],
            ToolAnnotations::MUTATING,
        ),
        make(
            ToolId::SwarmReadBoard,
            "swarm_read_board",
            "Read messages after since_seq (defaults to the caller's last_read_seq), up to 20 by default. Text is limited to 2,000 characters; provide seq to fetch one message with full text.",
            json!({"thread_id": uuid, "since_seq": {"type": "integer", "minimum": 0}, "limit": swarm_limit,
                "seq": {"type": "integer", "minimum": 1}}),
            &[],
            ToolAnnotations::READ_ONLY,
        ),
        make(
            ToolId::SwarmKillWorker,
            "swarm_kill_worker",
            "Stop a worker and cancel its queued follow-ups. Return the affected member record.",
            json!({"thread_id": uuid, "name": string}),
            &["name"],
            ToolAnnotations::DESTRUCTIVE_IDEMPOTENT,
        ),
        make(
            ToolId::DelegateTask,
            "delegate_task",
            "Start a child task, optionally in a separate Git worktree. The parent defaults to the current thread.",
            json!({
                "parent_thread_id": uuid, "title": string, "task": string, "provider": provider,
                "model": string, "effort": string, "isolation": {"enum": ["shared", "worktree"]},
                "base_ref": string, "mode": {"enum": ["async", "wait"]},
                "runtime_mode": {"enum": ["approval-required", "auto-accept-edits", "full-access"]},
                "interaction_mode": {"enum": ["default", "plan"]},
                "idempotency_key": string
            }),
            &["title", "task", "provider", "model"],
            ToolAnnotations::MUTATING,
        ),
        make(
            ToolId::TaskStatus,
            "task_status",
            "Read a delegated task's status, summary, worktree changed files, commits behind its base, and overlapping workers.",
            json!({"task_id": uuid}),
            &["task_id"],
            ToolAnnotations::READ_ONLY,
        ),
        make(
            ToolId::TaskCancel,
            "task_cancel",
            "Interrupt a delegated task.",
            json!({"task_id": uuid}),
            &["task_id"],
            ToolAnnotations::DESTRUCTIVE_IDEMPOTENT,
        ),
        make(
            ToolId::TaskDiff,
            "task_diff",
            "Inspect the Git diff of a delegated child worktree branch relative to its parent.",
            json!({"child_thread_id": uuid, "parent_thread_id": uuid}),
            &["child_thread_id"],
            ToolAnnotations::READ_ONLY,
        ),
        make(
            ToolId::TaskMerge,
            "task_merge",
            "Merge a delegated child worktree branch into its parent workspace, optionally cleaning up the worktree and t3rs/* branch.",
            json!({
                "child_thread_id": uuid,
                "parent_thread_id": uuid,
                "commit_message": string,
                "cleanup": {"type": "boolean"},
                "idempotency_key": string
            }),
            &["child_thread_id"],
            ToolAnnotations::DESTRUCTIVE,
        ),
        make(
            ToolId::ThreadList,
            "thread_list",
            "List recent threads.",
            json!({"project_id": uuid, "include_archived": {"type": "boolean"}, "limit": limit}),
            &[],
            ToolAnnotations::READ_ONLY,
        ),
        make(
            ToolId::ThreadRead,
            "thread_read",
            "Read thread items (<=8192B). Supports paging, item_id, around_ordinal, and hash/commit checks.",
            json!({
                "thread_id": uuid,
                "limit": {"type": "integer", "minimum": 0, "default": 20},
                "before_ordinal": {"type": "integer", "minimum": 1},
                "around_ordinal": {"type": "integer", "minimum": 1},
                "expected_hash": string,
                "expected_commit": string,
                "max_bytes": {"type": "integer", "minimum": 256, "maximum": 8192},
                "item_id": uuid
            }),
            &[],
            ToolAnnotations::READ_ONLY,
        ),
        make(
            ToolId::ThreadSend,
            "thread_send",
            "Send a follow-up prompt to a thread.",
            json!({"thread_id": uuid, "prompt": string, "behavior": {"enum": ["steer", "queue"]}, "idempotency_key": string}),
            &["prompt"],
            ToolAnnotations::MUTATING,
        ),
        make(
            ToolId::ThreadFork,
            "thread_fork",
            "Fork a thread with a compact context handoff.",
            json!({
                "thread_id": uuid, "title": string, "provider": provider, "model": string,
                "effort": string, "handoff_summary": string, "handoff": handoff,
                "idempotency_key": string,
                "target_model": {
                    "type": "object", "properties": {"provider": provider, "model": string, "effort": string, "agent": string},
                    "required": ["provider", "model"], "additionalProperties": false
                }
            }),
            &[],
            ToolAnnotations::MUTATING,
        ),
        make(
            ToolId::OrchStats,
            "orch_stats",
            "Read run and token statistics per provider and model.",
            json!({}),
            &[],
            ToolAnnotations::READ_ONLY,
        ),
        make(
            ToolId::CodeIndex,
            "code_index",
            "List source declarations and their line ranges for a file or directory.",
            json!({"path": string, "max_depth": limit, "max_lines": limit}),
            &["path"],
            ToolAnnotations::READ_ONLY,
        ),
        make(
            ToolId::CodeSlice,
            "code_slice",
            "Read a named symbol or a 1-based inclusive line range.",
            json!({
                "path": string, "symbol": string, "max_bytes": limit,
                "start": {"type": "integer", "minimum": 1}, "end": {"type": "integer", "minimum": 1}
            }),
            &["path"],
            ToolAnnotations::READ_ONLY,
        ),
        make(
            ToolId::CodeGrep,
            "code_grep",
            "Search source lines with a regex and show their enclosing symbols. A glob without a slash matches file names at any depth.",
            json!({"path": string, "pattern": string, "glob": string, "max_hits": limit, "max_bytes": limit}),
            &["pattern", "path"],
            ToolAnnotations::READ_ONLY,
        ),
        make(
            ToolId::CodeDiff,
            "code_diff",
            "Show compact tracked Git changes. The optional path is literal and relative to cwd. Pass a revision such as HEAD to compare against it.",
            json!({"cwd": string, "rev": string, "path": string, "max_bytes": limit}),
            &["cwd"],
            ToolAnnotations::READ_ONLY,
        ),
        make(
            ToolId::CodeEdit,
            "code_edit",
            "Replace text in an existing workspace file. If a match cannot be recovered, report the nearest candidate without editing.",
            json!({
                "path": string, "search": string, "replace": string,
                "expected_blake3": {"type": "string", "pattern": "^[0-9a-f]{64}$"},
                "allow_multiple": {"type": "boolean", "default": false}
            }),
            &["path", "search", "replace"],
            ToolAnnotations::DESTRUCTIVE,
        ),
        make(
            ToolId::MemorySave,
            "memory_save",
            "Save a memory, superseding any active memory with the same scope and key.",
            json!({
                "scope": string, "kind": {"enum": ["core", "daily", "note"]},
                "key": string, "content": string, "confidence": {"type": "number"}
            }),
            &["key", "content"],
            ToolAnnotations::MUTATING,
        ),
        make(
            ToolId::MemoryRecall,
            "memory_recall",
            "Find matching memories and record access to the returned entries.",
            json!({
                "scope": string, "query": string, "kind": {"enum": ["core", "daily", "note"]},
                "limit": limit
            }),
            &[],
            ToolAnnotations::MUTATING,
        ),
        make(
            ToolId::MemoryForget,
            "memory_forget",
            "Forget a memory by ID.",
            json!({"id": uuid}),
            &["id"],
            ToolAnnotations::DESTRUCTIVE_IDEMPOTENT,
        ),
        make(
            ToolId::CanvasPut,
            "canvas_put",
            "Create or replace a frame in the caller's canvas. Each replacement creates a new revision.",
            json!({
                "thread_id": uuid, "frame_id": string, "title": string, "mime_type": string,
                "content": string, "x": {"type": "number"}, "y": {"type": "number"},
                "w": {"type": "number"}, "h": {"type": "number"}
            }),
            &["frame_id", "title", "content"],
            ToolAnnotations::DESTRUCTIVE,
        ),
        make(
            ToolId::CanvasList,
            "canvas_list",
            "List frames in the caller's canvas.",
            json!({"thread_id": uuid}),
            &[],
            ToolAnnotations::READ_ONLY,
        ),
        make(
            ToolId::CanvasDelete,
            "canvas_delete",
            "Delete a frame from the caller's canvas.",
            json!({"frame_id": string, "thread_id": uuid}),
            &["frame_id"],
            ToolAnnotations::DESTRUCTIVE_IDEMPOTENT,
        ),
        make(
            ToolId::CompactionEcon,
            "compaction_econ",
            "Estimate prompt-cache compaction cost, per-turn savings, and break-even turns using prices in a common unit.",
            json!({
                "prefix": limit, "replaced": limit, "summary": limit, "tail": limit,
                "instruction": limit, "summarizer_reuses_prefix": {"type": "boolean"},
                "prices": {
                    "type": "object", "properties": {
                        "input": {"type": "number"}, "output": {"type": "number"},
                        "cache_read": {"type": "number"}, "cache_write": {"type": "number"}
                    },
                    "required": ["input", "output", "cache_read", "cache_write"],
                    "additionalProperties": false
                },
                "remaining_turns": {"type": "number", "minimum": 0}
            }),
            &[
                "prefix",
                "replaced",
                "summary",
                "tail",
                "instruction",
                "summarizer_reuses_prefix",
                "prices",
            ],
            ToolAnnotations::READ_ONLY,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use t3_core::RuntimeMode;

    #[test]
    fn profile_allowlists_and_preapproved_tools_match_single_catalog() {
        let all_names: std::collections::HashSet<&str> =
            tool_registry().iter().map(|tool| tool.name).collect();
        assert_eq!(
            list(McpToolProfile::Base).len(),
            McpToolProfile::BASE_TOOLS.len()
        );
        assert!(
            McpToolProfile::WORKER_TOOLS.iter().all(|name| {
                lookup(name).is_some_and(|tool| tool.allows(McpToolProfile::Worker))
            })
        );
        assert_eq!(list(McpToolProfile::Orchestrator).len(), all_names.len());

        for profile in [
            McpToolProfile::Base,
            McpToolProfile::Worker,
            McpToolProfile::Orchestrator,
        ] {
            for mode in [
                RuntimeMode::ApprovalRequired,
                RuntimeMode::AutoAcceptEdits,
                RuntimeMode::FullAccess,
            ] {
                for tool in profile.preapproved_tools(mode) {
                    assert!(
                        all_names.contains(tool),
                        "preapproved tool `{tool}` missing from tool_catalog"
                    );
                    assert!(
                        profile.allows_tool(tool),
                        "preapproved tool `{tool}` is not allowed by {profile:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn every_tool_declares_boolean_annotations() {
        for tool in list(McpToolProfile::Orchestrator) {
            let name = tool["name"].as_str().unwrap();
            let annotations = tool["annotations"]
                .as_object()
                .unwrap_or_else(|| panic!("missing annotations for {name}"));
            for key in ["readOnlyHint", "destructiveHint", "idempotentHint"] {
                assert!(
                    annotations.get(key).is_some_and(Value::is_boolean),
                    "missing boolean {key} on {name}"
                );
            }
        }
        assert_eq!(
            lookup("code_index").unwrap().listing["annotations"]["readOnlyHint"],
            true
        );
        assert_eq!(
            lookup("task_merge").unwrap().listing["annotations"]["destructiveHint"],
            true
        );
        assert_eq!(
            lookup("pause_all").unwrap().listing["annotations"]["idempotentHint"],
            true
        );
    }
}
