use crate::types::{
    AuthMethod, PendingRequest, Run, RunStatus, SwarmBoardSnapshot, ThreadStatus, TurnItem,
    TurnItemKind,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// Streaming event emitted by a `ProviderDriver` during a turn.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    /// Identity of the provider process group, recorded for safe restart cleanup.
    #[cfg(unix)]
    ProcessStarted {
        process_group_id: i32,
        start_time: String,
    },
    SessionStarted {
        provider_session_id: String,
    },
    AssistantDelta {
        text: String,
    },
    ReasoningDelta {
        text: String,
    },
    Item {
        kind: TurnItemKind,
        summary: Option<String>,
        payload: Value,
    },
    PendingApproval {
        request: PendingRequest,
    },
    /// The provider withdrew a pending request before the user answered it.
    PendingResolved {
        request_id: Uuid,
    },
    RateLimited {
        retry_after_secs: u64,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reset_at: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_code: Option<String>,
    },
    Usage {
        #[serde(skip_serializing_if = "Option::is_none")]
        input_tokens: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_read_tokens: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_creation_tokens: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        output_tokens: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reasoning_tokens: Option<u64>,
    },
    ContextUsage {
        context_tokens: u64,
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        cache_write_tokens: u64,
    },
    /// One answer ended while its process may still take follow-ups. `Completed` ends the run.
    AnswerCompleted {
        final_text: Option<String>,
    },
    Completed {
        final_text: Option<String>,
    },
    Failed {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reset_at: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_code: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeltaChannel {
    Assistant,
    Reasoning,
}

impl DeltaChannel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Assistant => "assistant",
            Self::Reasoning => "reasoning",
        }
    }
}

impl std::fmt::Display for DeltaChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellStream {
    Stdout,
    Stderr,
}

impl ShellStream {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
        }
    }
}

impl std::fmt::Display for ShellStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Messages sent from the WebSocket server to connected web/mobile clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsServerMessage {
    Hello {
        server_version: String,
        telemetry_enabled: bool,
        auth_method: AuthMethod,
    },
    ThreadStatusChanged {
        thread_id: Uuid,
        status: ThreadStatus,
    },
    RunStarted {
        thread_id: Uuid,
        run: Run,
    },
    RunStatusChanged {
        thread_id: Uuid,
        run_id: Uuid,
        status: RunStatus,
        #[serde(default)]
        followup: bool,
        error: Option<String>,
    },
    Delta {
        thread_id: Uuid,
        run_id: Uuid,
        channel: DeltaChannel,
        text: String,
    },
    TurnItemAdded {
        thread_id: Uuid,
        item: TurnItem,
    },
    RunUsageUpdated {
        thread_id: Uuid,
        run_id: Uuid,
        context_tokens: u64,
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        cache_write_tokens: u64,
    },
    PendingRequest {
        request: PendingRequest,
    },
    PendingResolved {
        thread_id: Uuid,
        request_id: Uuid,
    },
    SubagentUpdated {
        parent_thread_id: Uuid,
        child_thread_id: Uuid,
        status: ThreadStatus,
    },
    SwarmUpdated {
        thread_id: Uuid,
        board: SwarmBoardSnapshot,
    },
    ShellOutput {
        exec_id: Uuid,
        thread_id: Option<Uuid>,
        stream: ShellStream,
        chunk: String,
    },
    ShellFinished {
        exec_id: Uuid,
        thread_id: Option<Uuid>,
        exit_code: Option<i32>,
        duration_ms: u64,
        timed_out: bool,
        cancelled: bool,
        truncated: bool,
        item_id: Option<Uuid>,
    },
    Resync {
        thread_id: Option<Uuid>,
    },
    Error {
        message: String,
    },
}

/// A server message encoded in the sequenced WebSocket wire format.
#[derive(Debug, Clone, Serialize)]
pub struct SequencedWsServerMessage {
    #[serde(flatten)]
    pub message: WsServerMessage,
    pub seq: u64,
}

/// Messages sent from WebSocket clients to the server.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsClientMessage {
    Subscribe { thread_id: Uuid },
    Unsubscribe { thread_id: Uuid },
    Ping,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_ws_messages_serde_roundtrip() {
        let exec_id = Uuid::new_v4();
        let thread_id = Some(Uuid::new_v4());
        let out = WsServerMessage::ShellOutput {
            exec_id,
            thread_id,
            stream: ShellStream::Stdout,
            chunk: "hello\n".into(),
        };
        let encoded = serde_json::to_value(&out).unwrap();
        assert_eq!(encoded["type"], "shell_output");
        assert_eq!(encoded["stream"], "stdout");
        assert_eq!(encoded["chunk"], "hello\n");
        let decoded: WsServerMessage = serde_json::from_value(encoded).unwrap();
        assert!(matches!(
            decoded,
            WsServerMessage::ShellOutput {
                exec_id: id,
                thread_id: tid,
                ..
            } if id == exec_id && tid == thread_id
        ));

        let item_id = Some(Uuid::new_v4());
        let fin = WsServerMessage::ShellFinished {
            exec_id,
            thread_id,
            exit_code: Some(0),
            duration_ms: 42,
            timed_out: false,
            cancelled: true,
            truncated: false,
            item_id,
        };
        let encoded = serde_json::to_value(&fin).unwrap();
        assert_eq!(encoded["type"], "shell_finished");
        assert_eq!(encoded["cancelled"], true);
        let decoded: WsServerMessage = serde_json::from_value(encoded).unwrap();
        assert!(matches!(
            decoded,
            WsServerMessage::ShellFinished {
                exec_id: id,
                cancelled: true,
                item_id: iid,
                ..
            } if id == exec_id && iid == item_id
        ));
    }

    #[test]
    fn sequenced_ws_messages_match_the_existing_top_level_wire_shape() {
        let resync = SequencedWsServerMessage {
            message: WsServerMessage::Resync { thread_id: None },
            seq: 42,
        };
        assert_eq!(
            serde_json::to_value(resync).unwrap(),
            serde_json::json!({"type":"resync", "thread_id":null, "seq":42})
        );

        let usage = SequencedWsServerMessage {
            message: WsServerMessage::RunUsageUpdated {
                thread_id: Uuid::nil(),
                run_id: Uuid::from_u128(7),
                context_tokens: 100,
                input_tokens: 80,
                output_tokens: 20,
                cache_read_tokens: 30,
                cache_write_tokens: 5,
            },
            seq: 43,
        };
        assert_eq!(
            serde_json::to_value(usage).unwrap(),
            serde_json::json!({
                "type":"run_usage_updated", "thread_id":Uuid::nil(), "run_id":Uuid::from_u128(7),
                "context_tokens":100, "input_tokens":80, "output_tokens":20,
                "cache_read_tokens":30, "cache_write_tokens":5, "seq":43
            })
        );
    }

    #[test]
    fn delta_channel_and_shell_stream_preserve_wire_json() {
        assert_eq!(
            serde_json::to_string(&DeltaChannel::Assistant).unwrap(),
            "\"assistant\""
        );
        assert_eq!(
            serde_json::to_string(&DeltaChannel::Reasoning).unwrap(),
            "\"reasoning\""
        );
        assert_eq!(
            serde_json::to_string(&ShellStream::Stdout).unwrap(),
            "\"stdout\""
        );
        assert_eq!(
            serde_json::to_string(&ShellStream::Stderr).unwrap(),
            "\"stderr\""
        );
    }
}
