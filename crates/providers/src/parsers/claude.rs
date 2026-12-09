use super::*;
use chrono::Utc;
use serde_json::json;
use t3_core::types::{PendingRequest, PendingRequestKind};
use uuid::Uuid;

impl Parser {
    pub(super) fn claude_model_usage_delta(
        &mut self,
        model_usage: Option<&Value>,
    ) -> Option<UsageFields> {
        let models = model_usage?.as_object()?;
        if models.is_empty() {
            return None;
        }
        let mut usage = UsageFields::default();
        for (model, entry) in models {
            let Some(current) = Self::claude_model_usage_fields(entry) else {
                continue;
            };
            let previous = self
                .claude_model_usage
                .insert(model.clone(), current)
                .unwrap_or_default();
            usage = usage.add(current.delta(previous));
        }
        usage.has_any().then_some(usage)
    }

    pub(super) fn claude(&mut self, event: &Value, out: &mut Vec<StreamEvent>) {
        match kind(event) {
            "stream_event" => self.claude_partial(&event["event"], out),
            "control_request" => Self::claude_control_request(event, out),
            "assistant" | "user" => self.claude_message(event, out),
            "result" => {
                let direct_usage = event
                    .get("usage")
                    .filter(|usage| usage_fields(usage).is_some())
                    .or_else(|| {
                        event
                            .get("stats")
                            .filter(|usage| usage_fields(usage).is_some())
                    });
                let model_usage = self.claude_model_usage_delta(event.get("modelUsage"));
                let usage = direct_usage.and_then(usage_fields).or(model_usage);
                let usage_value = usage.map(UsageFields::as_claude_value);
                if !self.claude_step_context
                    && let Some(value) = usage_value.as_ref()
                    && has_cache_tokens(value)
                {
                    push_context_usage(value, out);
                }
                if let Some(usage) = usage {
                    push_usage_fields(out, ProviderId::Claude, usage);
                }
                complete_json_result(event, out);
            }
            "error" | "failed" | "rate_limit" | "rate_limited" => out.push(error_event(event)),
            "rate_limit_event"
                if matches!(
                    string(&event["rate_limit_info"], "status"),
                    Some("rejected" | "rate_limited")
                ) =>
            {
                out.push(error_event(event));
            }
            _ => {}
        }
    }

    pub(super) fn claude_partial(&mut self, event: &Value, out: &mut Vec<StreamEvent>) {
        match kind(event) {
            "message_start" => {
                self.partial_text = false;
                self.partial_reasoning = false;
            }
            "content_block_delta" => {
                let delta = &event["delta"];
                match kind(delta) {
                    "text_delta" => {
                        self.partial_text |= push_delta(out, string(delta, "text"), false)
                    }
                    "thinking_delta" => {
                        self.partial_reasoning |=
                            push_delta(out, first_string(delta, &["thinking", "text"]), true)
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    pub(super) fn claude_message(&mut self, event: &Value, out: &mut Vec<StreamEvent>) {
        let assistant = kind(event) == "assistant";
        if assistant
            && let Some(usage) = event.pointer("/message/usage")
            && push_context_usage(usage, out)
        {
            self.claude_step_context = true;
        }
        if let Some(content) = event.pointer("/message/content").and_then(Value::as_array) {
            for block in content {
                match kind(block) {
                    "text" if assistant && !self.partial_text => {
                        push_delta(out, string(block, "text"), false);
                    }
                    "thinking" if assistant && !self.partial_reasoning => {
                        push_delta(out, first_string(block, &["thinking", "text"]), true);
                    }
                    "tool_use" | "server_tool_use" => push_item(out, TurnItemKind::ToolCall, block),
                    "tool_result" | "mcp_tool_result" | "web_search_tool_result" => {
                        push_item(out, TurnItemKind::ToolResult, block);
                    }
                    _ => {}
                }
            }
        } else if assistant && !self.partial_text {
            push_delta(
                out,
                event.pointer("/message/content").and_then(Value::as_str),
                false,
            );
        }
        if assistant {
            self.partial_text = false;
            self.partial_reasoning = false;
        }
    }

    fn claude_control_request(event: &Value, out: &mut Vec<StreamEvent>) {
        let request = &event["request"];
        if string(request, "subtype") != Some("can_use_tool") {
            return;
        }
        let Some(provider_request_id) = string(event, "request_id") else {
            return;
        };
        let tool_name = string(request, "tool_name").unwrap_or("tool");
        let input = request.get("input").cloned().unwrap_or(Value::Null);
        let command = ["command", "file_path", "path", "url"]
            .iter()
            .find_map(|field| string(&input, field))
            .map(str::to_owned);
        out.push(StreamEvent::PendingApproval {
            request: PendingRequest {
                id: Uuid::new_v4(),
                // The coordinator fills in the thread and run ids when it stores the request.
                thread_id: Uuid::nil(),
                run_id: Uuid::nil(),
                kind: PendingRequestKind::ToolApproval,
                title: tool_name.to_owned(),
                payload: json!({
                    "_provider_request_id": provider_request_id,
                    "tool_name": tool_name,
                    "input": input,
                    "command": command,
                }),
                created_at: Utc::now(),
            },
        });
    }

    fn claude_model_usage_fields(value: &Value) -> Option<UsageFields> {
        let (cache_read_tokens, cache_creation_tokens) = cache_counts(value);
        let fields = UsageFields {
            input_tokens: count(value, &["inputTokens"]),
            cache_read_tokens,
            cache_creation_tokens,
            output_tokens: count(value, &["outputTokens"]),
            reasoning_tokens: count(value, &["reasoningTokens", "reasoningOutputTokens"]).or_else(
                || {
                    value
                        .pointer("/outputTokensDetails/thinkingTokens")
                        .and_then(Value::as_u64)
                },
            ),
        };
        fields.has_any().then_some(fields)
    }
}
