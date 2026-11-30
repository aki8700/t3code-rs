use super::*;
use serde_json::json;
use uuid::Uuid;

fn fixture(provider: ProviderId, lines: &str) -> Vec<Value> {
    let mut parser = Parser::new(provider);
    let mut events: Vec<_> = lines
        .lines()
        .filter(|line| !line.trim().is_empty())
        .flat_map(|line| parser.parse(&serde_json::from_str(line).unwrap()))
        .collect();
    events.extend(parser.finish());
    events
        .into_iter()
        .map(|event| serde_json::to_value(event).unwrap())
        .collect()
}

fn event_types(events: &[Value]) -> Vec<&str> {
    events.iter().map(kind).collect()
}

#[test]
fn claude_ndjson_uses_partial_deltas_and_preserves_tool_payloads() {
    let events = fixture(
        ProviderId::Claude,
        r#"
{"type":"system","subtype":"init","session_id":"claude-s"}
{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"case 429"}}}
{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"consider"}}}
{"type":"assistant","session_id":"claude-s","message":{"content":[{"type":"text","text":"case 429"},{"type":"thinking","thinking":"consider"},{"type":"tool_use","id":"tool-1","name":"Read","input":{"file_path":"notes"}}]}}
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tool-1","content":"contents"}]}}
{"type":"result","subtype":"success","result":"case 429","usage":{"input_tokens":10,"output_tokens":5}}
"#,
    );
    assert_eq!(
        event_types(&events),
        [
            "session_started",
            "assistant_delta",
            "reasoning_delta",
            "item",
            "item",
            "usage",
            "completed"
        ]
    );
    assert_eq!(events[0]["provider_session_id"], "claude-s");
    assert_eq!(events[1]["text"], "case 429");
    assert_eq!(events[2]["text"], "consider");
    assert_eq!(events[3]["kind"], "tool_call");
    assert_eq!(events[3]["payload"]["input"]["file_path"], "notes");
    assert_eq!(events[4]["kind"], "tool_result");
    assert_eq!(
        events[5],
        json!({"type":"usage","input_tokens":10,"output_tokens":5})
    );
    assert_eq!(events[6]["final_text"], "case 429");
}

#[test]
fn codex_ndjson_handles_snapshots_and_completed_items() {
    let events = fixture(
        ProviderId::Codex,
        r#"
{"type":"thread.started","thread_id":"codex-s"}
{"type":"item.updated","item":{"id":"1","type":"agent_message","text":"hel"}}
{"type":"item.completed","item":{"id":"1","type":"agent_message","text":"hello"}}
{"type":"item.completed","item":{"id":"2","type":"reasoning","text":"think"}}
{"type":"item.started","item":{"id":"3","type":"mcp_tool_call","tool":"read"}}
{"type":"item.completed","item":{"id":"3","type":"mcp_tool_call","tool":"read","result":{"content":[]}}}
{"type":"item.started","item":{"id":"4","type":"command_execution","command":"ls","status":"in_progress"}}
{"type":"item.completed","item":{"id":"4","type":"command_execution","command":"ls","exit_code":0}}
{"type":"item.completed","item":{"id":"5","type":"file_change","changes":[{"path":"notes","kind":"update"}]}}
{"type":"turn.completed","usage":{"input_tokens":11,"output_tokens":6}}
"#,
    );
    assert_eq!(
        event_types(&events),
        [
            "session_started",
            "assistant_delta",
            "assistant_delta",
            "reasoning_delta",
            "item",
            "item",
            "item",
            "item",
            "usage",
            "completed"
        ]
    );
    assert_eq!(events[0]["provider_session_id"], "codex-s");
    assert_eq!(events[1]["text"], "hel");
    assert_eq!(events[2]["text"], "lo");
    assert_eq!(events[3]["text"], "think");
    assert_eq!(events[4]["kind"], "tool_call");
    assert_eq!(events[5]["kind"], "tool_result");
    assert_eq!(events[6]["kind"], "command_execution");
    assert_eq!(events[6]["payload"]["exit_code"], 0);
    assert_eq!(events[7]["kind"], "file_change");
    assert_eq!(
        events[8],
        json!({"type":"usage","input_tokens":11,"output_tokens":6})
    );
}

#[test]
fn antigravity_ndjson_handles_conversation_chunks_and_tools() {
    let events = fixture(
        ProviderId::Antigravity,
        r#"
{"type":"init","conversation_id":"agy-s"}
{"type":"assistant_delta","delta":{"text":"answer"}}
{"type":"thinking","thinking":"consider"}
{"type":"tool_call","name":"read","id":"c"}
{"type":"tool_result","id":"c","output":"ok"}
{"type":"command_execution","command":"pwd"}
{"type":"file_change","path":"notes"}
{"type":"result","status":"success","response":"answer","usage":{"inputTokens":8,"outputTokens":3}}
"#,
    );
    assert_eq!(
        event_types(&events),
        [
            "session_started",
            "assistant_delta",
            "reasoning_delta",
            "item",
            "item",
            "item",
            "item",
            "usage",
            "completed"
        ]
    );
    assert_eq!(events[0]["provider_session_id"], "agy-s");
    assert_eq!(events[1]["text"], "answer");
    assert_eq!(events[2]["text"], "consider");
    assert_eq!(events[3]["kind"], "tool_call");
    assert_eq!(events[4]["kind"], "tool_result");
    assert_eq!(events[5]["kind"], "command_execution");
    assert_eq!(events[6]["kind"], "file_change");
    assert_eq!(
        events[7],
        json!({"type":"usage","input_tokens":8,"output_tokens":3})
    );
    assert_eq!(events[8]["final_text"], "answer");
}

#[test]
fn opencode_ndjson_emits_incremental_usage_until_end_of_stdout() {
    let events = fixture(
        ProviderId::OpenCode,
        r#"
{"type":"step_start","sessionID":"opencode-s"}
{"type":"reasoning","part":{"text":"think"}}
{"type":"tool_use","part":{"tool":"read","state":{"status":"completed","output":"ok"}}}
{"type":"step_finish","part":{"reason":"tool-calls","tokens":{"input":12,"output":4}}}
{"type":"step_start"}
{"type":"text","sessionID":"opencode-s","part":{"text":"answer"}}
{"type":"step_finish","part":{"reason":"stop","tokens":{"input":20,"output":5}}}
"#,
    );
    assert_eq!(
        event_types(&events),
        [
            "session_started",
            "reasoning_delta",
            "item",
            "item",
            "usage",
            "assistant_delta",
            "usage",
            "completed"
        ]
    );
    assert_eq!(events[0]["provider_session_id"], "opencode-s");
    assert_eq!(events[1]["text"], "think");
    assert_eq!(events[2]["kind"], "tool_call");
    assert_eq!(events[3]["kind"], "tool_result");
    assert_eq!(events[3]["payload"]["state"]["output"], "ok");
    assert_eq!(events[5]["text"], "answer");
    assert_eq!(
        events[6],
        json!({"type":"usage","input_tokens":20,"output_tokens":5})
    );
    let total = events.iter().filter(|event| event["type"] == "usage").fold(
        (0, 0),
        |(input, output), event| {
            (
                input + event["input_tokens"].as_u64().unwrap(),
                output + event["output_tokens"].as_u64().unwrap(),
            )
        },
    );
    assert_eq!(total, (32, 9));
}

#[test]
fn provider_specific_limit_and_error_events() {
    for (provider, limit, error) in [
        (
            ProviderId::Claude,
            r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","retry_after_secs":3}}"#,
            r#"{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["fixture failure"]}"#,
        ),
        (
            ProviderId::Codex,
            r#"{"type":"turn.failed","error":{"message":"usage limit hit","retry_after_secs":3}}"#,
            r#"{"type":"turn.failed","error":{"message":"fixture failure"}}"#,
        ),
        (
            ProviderId::Antigravity,
            r#"{"type":"error","error":{"code":"RESOURCE_EXHAUSTED","retry_after_ms":2500}}"#,
            r#"{"type":"result","status":"failed","error":"fixture failure"}"#,
        ),
        (
            ProviderId::OpenCode,
            r#"{"type":"error","error":{"name":"APIError","data":{"message":"request failed","statusCode":429,"retry_after":3}}}"#,
            r#"{"type":"error","error":{"data":{"message":"fixture failure"}}}"#,
        ),
    ] {
        let limit = fixture(provider, limit);
        assert_eq!(event_types(&limit), ["rate_limited"]);
        assert_eq!(limit[0]["retry_after_secs"], 3);

        let error = fixture(provider, error);
        assert_eq!(
            error,
            [json!({"type":"failed","message":"fixture failure"})]
        );
    }
}

#[test]
fn antigravity_individual_quota_error_keeps_reset_time() {
    let events = fixture(
        ProviderId::Antigravity,
        r#"{"type":"error","error":{"code":"USAGE_LIMIT_EXCEEDED","message":"Individual quota reached"},"reset_at":"2026-11-27T03:00:00Z"}"#,
    );

    assert_eq!(event_types(&events), ["rate_limited"]);
    assert_eq!(events[0]["message"], "Individual quota reached");
    assert_eq!(events[0]["reset_at"], "2026-11-27T03:00:00Z");
    assert_eq!(events[0]["error_code"], "USAGE_LIMIT_EXCEEDED");
}

#[test]
fn claude_capacity_and_codex_usage_limit_codes_are_preserved() {
    let claude = fixture(
        ProviderId::Claude,
        r#"{"type":"error","error":{"type":"api_error_429","message":"Service at capacity"}}"#,
    );
    assert_eq!(event_types(&claude), ["rate_limited"]);
    assert_eq!(claude[0]["error_code"], "api_error_429");

    let codex = fixture(
        ProviderId::Codex,
        r#"{"type":"turn.failed","error":{"code":"usageLimitExceeded","message":"Plan limit reached","reset_at":"2026-11-28T00:00:00Z"}}"#,
    );
    assert_eq!(event_types(&codex), ["rate_limited"]);
    assert_eq!(codex[0]["error_code"], "usageLimitExceeded");
    assert_eq!(codex[0]["reset_at"], "2026-11-28T00:00:00Z");

    let auth = fixture(
        ProviderId::Codex,
        r#"{"type":"error","error":{"name":"APIError","data":{"message":"Request rejected","statusCode":401}}}"#,
    );
    assert_eq!(event_types(&auth), ["failed"]);
    assert_eq!(auth[0]["error_code"], "APIError 401");
    assert_eq!(
        crate::classify_provider_failure(
            ProviderId::Codex,
            auth[0]["message"].as_str().unwrap(),
            auth[0]["error_code"].as_str(),
        ),
        crate::FailureClass::Auth
    );
}

#[test]
fn codex_turn_totals_are_not_reported_as_context_size() {
    // `turn.completed.usage` sums every request in the turn, so it is far larger than the
    // context window and must only count as run usage.
    let events = fixture(
        ProviderId::Codex,
        r#"{"type":"turn.completed","usage":{"input_tokens":1148907,"cached_input_tokens":1096832,"cache_write_input_tokens":400,"output_tokens":3658,"reasoning_output_tokens":250}}"#,
    );
    assert_eq!(event_types(&events), ["usage", "completed"]);
    assert_eq!(
        events[0],
        json!({
            "type":"usage",
            "input_tokens":1148907,
            "cache_read_tokens":1096832,
            "cache_creation_tokens":400,
            "output_tokens":3658,
            "reasoning_tokens":250
        })
    );
}

#[test]
fn antigravity_event_envelope_parses_live_agy_stream_json() {
    let lines = concat!(
        r#"{"event":"init","conversation_id":"24110f9c-db50-4069-bfc0-db874b6832cb","init":{"model":"gemini-4-hydrogen"}}"#,
        "\n",
        r#"{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"OK","usage":{"promptTokenCount":11126,"cachedContentTokenCount":1000,"candidatesTokenCount":49,"thinking_tokens":10}}}"#,
        "\n",
        r#"{"event":"result","result":{"conversation_id":"24110f9c-db50-4069-bfc0-db874b6832cb","status":"SUCCESS","response":"OK\n","usage":{"promptTokenCount":11126,"cachedContentTokenCount":1000,"candidatesTokenCount":49,"thinking_tokens":10}}}"#,
    );
    let events = fixture(ProviderId::Antigravity, lines);
    assert_eq!(
        event_types(&events),
        [
            "session_started",
            "assistant_delta",
            "context_usage",
            "context_usage",
            "usage",
            "completed"
        ]
    );
    assert_eq!(
        events[0]["provider_session_id"],
        "24110f9c-db50-4069-bfc0-db874b6832cb"
    );
    assert_eq!(events[1]["text"], "OK");
    assert_eq!(
        events[2],
        json!({
            "type": "context_usage",
            "context_tokens": 11175,
            "input_tokens": 10126,
            "output_tokens": 49,
            "cache_read_tokens": 1000,
            "cache_write_tokens": 0
        })
    );
    assert_eq!(
        events[3],
        json!({
            "type": "context_usage",
            "context_tokens": 11175,
            "input_tokens": 10126,
            "output_tokens": 49,
            "cache_read_tokens": 1000,
            "cache_write_tokens": 0
        })
    );
    assert_eq!(
        events[4],
        json!({"type":"usage","input_tokens":11126,"cache_read_tokens":1000,"output_tokens":49,"reasoning_tokens":10})
    );
    assert_eq!(events[5]["final_text"], "OK\n");
}

#[test]
fn claude_assistant_usage_emits_context_usage_with_cache_tokens() {
    let lines = concat!(
        r#"{"type":"assistant","session_id":"claude-ctx","message":{"content":[{"type":"text","text":"hi"}],"usage":{"input_tokens":120,"cache_read_input_tokens":40000,"cache_creation_input_tokens":1500,"output_tokens":380}}}"#,
        "\n",
        r#"{"type":"result","subtype":"success","result":"hi","usage":{"input_tokens":120,"cache_read_input_tokens":40000,"cache_creation_input_tokens":1500,"output_tokens":380,"output_tokens_details":{"thinking_tokens":100}}}"#,
    );
    let events = fixture(ProviderId::Claude, lines);
    assert_eq!(
        event_types(&events),
        [
            "session_started",
            "context_usage",
            "assistant_delta",
            "usage",
            "completed"
        ]
    );
    assert_eq!(
        events[1],
        json!({
            "type": "context_usage",
            "context_tokens": 42000,
            "input_tokens": 120,
            "output_tokens": 380,
            "cache_read_tokens": 40000,
            "cache_write_tokens": 1500
        })
    );
    assert_eq!(
        events[3],
        json!({
            "type": "usage",
            "input_tokens": 41620,
            "cache_read_tokens": 40000,
            "cache_creation_tokens": 1500,
            "output_tokens": 380,
            "reasoning_tokens": 100
        })
    );
}

#[test]
fn claude_result_model_usage_emits_full_run_usage() {
    let events = fixture(
        ProviderId::Claude,
        r#"{"type":"result","subtype":"success","result":"done","modelUsage":{"claude-sonnet-5-5":{"inputTokens":120,"cacheReadInputTokens":40000,"cacheCreationInputTokens":1500,"outputTokens":380}}}"#,
    );
    assert_eq!(
        events,
        [
            json!({
                "type":"context_usage",
                "context_tokens":42000,
                "input_tokens":120,
                "output_tokens":380,
                "cache_read_tokens":40000,
                "cache_write_tokens":1500
            }),
            json!({
                "type":"usage",
                "input_tokens":41620,
                "cache_read_tokens":40000,
                "cache_creation_tokens":1500,
                "output_tokens":380
            }),
            json!({"type":"completed","final_text":"done"})
        ]
    );
}

#[test]
fn claude_model_usage_growth_counts_steered_segments_once() {
    let events = fixture(
        ProviderId::Claude,
        concat!(
            r#"{"type":"result","subtype":"success","modelUsage":{"claude-sonnet-5-5":{"inputTokens":10,"outputTokens":2}}}"#,
            "\n",
            r#"{"type":"result","subtype":"success","modelUsage":{"claude-sonnet-5-5":{"inputTokens":30,"outputTokens":8}}}"#,
        ),
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event["type"] == "usage")
            .map(|event| (
                event["input_tokens"].as_u64(),
                event["output_tokens"].as_u64()
            ))
            .collect::<Vec<_>>(),
        [(Some(10), Some(2)), (Some(20), Some(6))]
    );
}

#[test]
fn claude_can_use_tool_control_request_becomes_pending_approval() {
    let events = fixture(
        ProviderId::Claude,
        r#"{"type":"control_request","request_id":"req-1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"rm -rf build"}}}
{"type":"control_request","request_id":"req-2","request":{"subtype":"can_use_tool","tool_name":"Edit","input":{"file_path":"/w/a.rs","old_string":"a","new_string":"b"}}}"#,
    );
    assert_eq!(
        event_types(&events),
        ["pending_approval", "pending_approval"]
    );
    let bash = &events[0]["request"];
    assert_eq!(bash["kind"], "tool_approval");
    assert_eq!(bash["title"], "Bash");
    assert_eq!(bash["thread_id"], Uuid::nil().to_string());
    assert_eq!(bash["run_id"], Uuid::nil().to_string());
    assert!(bash["id"].as_str().unwrap().parse::<Uuid>().is_ok());
    assert_eq!(bash["payload"]["_provider_request_id"], "req-1");
    assert_eq!(bash["payload"]["tool_name"], "Bash");
    assert_eq!(bash["payload"]["input"], json!({"command": "rm -rf build"}));
    assert_eq!(bash["payload"]["command"], "rm -rf build");
    let edit = &events[1]["request"];
    assert_eq!(edit["title"], "Edit");
    assert_eq!(edit["payload"]["_provider_request_id"], "req-2");
    assert_eq!(edit["payload"]["command"], "/w/a.rs");
    assert_ne!(bash["id"], edit["id"]);
}

#[test]
fn claude_control_requests_without_permission_subtype_are_not_surfaced() {
    let events = fixture(
        ProviderId::Claude,
        r#"{"type":"control_request","request_id":"init-1","request":{"subtype":"initialize"}}
{"type":"control_request","request_id":"usage-1","request":{"subtype":"get_usage"}}
{"type":"control_request","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{}}}"#,
    );
    assert!(events.is_empty(), "{events:?}");
}
