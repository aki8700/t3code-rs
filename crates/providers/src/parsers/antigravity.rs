use super::*;

impl Parser {
    pub(super) fn antigravity(&mut self, event: &Value, out: &mut Vec<StreamEvent>) {
        if let Some(event_name) = string(event, "event") {
            match event_name {
                "init" => return,
                "step_update" => {
                    let step = &event["step_update"];
                    push_delta(out, string(step, "text_delta"), false);
                    push_delta(
                        out,
                        first_string(step, &["thinking_delta", "reasoning_delta"]),
                        true,
                    );
                    if let Some(usage) = step.get("usage") {
                        if has_cache_tokens(usage) {
                            push_context_usage(usage, out);
                        }
                        push_usage(out, ProviderId::Antigravity, usage);
                    }
                    if string(step, "state") == Some("DONE")
                        && let Some(step_type) = string(step, "step_type")
                    {
                        if step_type.contains("command") {
                            push_item(out, TurnItemKind::CommandExecution, step);
                        } else if step_type.contains("file") {
                            push_item(out, TurnItemKind::FileChange, step);
                        } else if step_type.contains("tool") {
                            push_item(out, TurnItemKind::ToolResult, step);
                        }
                    }
                    return;
                }
                "result" => {
                    let result = event.get("result").unwrap_or(event);
                    let usage = result.get("usage").unwrap_or(&Value::Null);
                    if has_cache_tokens(usage) {
                        push_context_usage(usage, out);
                    }
                    push_usage(out, ProviderId::Antigravity, usage);
                    if result_has_error(result) {
                        out.push(error_event(result));
                    } else if result_has_error(event) {
                        out.push(error_event(event));
                    } else {
                        out.push(StreamEvent::Completed {
                            final_text: first_string(result, &["response", "result", "text"])
                                .map(str::to_owned),
                        });
                    }
                    return;
                }
                "error" | "failed" | "rate_limit" | "rate_limited" => {
                    out.push(error_event(event));
                    return;
                }
                _ => {}
            }
        }

        match kind(event) {
            "stream_event" => self.claude_partial(&event["event"], out),
            "assistant" | "user" if event["message"].is_object() => self.claude_message(event, out),
            "assistant" | "assistant_delta" | "text" | "text_delta" | "content" => {
                push_delta(out, chunk_text(event), false);
            }
            "reasoning" | "reasoning_delta" | "thinking" | "thinking_delta" | "thought" => {
                push_delta(out, chunk_text(event), true);
            }
            "message" if matches!(string(event, "role"), Some("assistant" | "model")) => {
                push_delta(
                    out,
                    chunk_text(event),
                    event["thought"].as_bool() == Some(true),
                );
            }
            "tool_use" | "tool_call" => push_item(out, TurnItemKind::ToolCall, event),
            "tool_result" | "tool_response" => push_item(out, TurnItemKind::ToolResult, event),
            "command_execution" => push_item(out, TurnItemKind::CommandExecution, event),
            "file_change" => push_item(out, TurnItemKind::FileChange, event),
            "result" | "completed" | "done" => complete_json_result(event, out),
            "error" | "failed" | "rate_limit" | "rate_limited" => {
                out.push(error_event(event));
            }
            _ => {}
        }
    }
}

fn result_has_error(value: &Value) -> bool {
    let failed_status = ["subtype", "status"].into_iter().any(|field| {
        string(value, field).is_some_and(|name| {
            let lower = name.to_ascii_lowercase();
            lower.starts_with("error")
                || matches!(lower.as_str(), "failed" | "rate_limit" | "rate_limited")
        })
    });
    let has_error_field = value.get("error").is_some_and(|error| {
        !error.is_null() && error.as_str() != Some("") && error.as_bool() != Some(false)
    });
    failed_status || value["is_error"].as_bool() == Some(true) || has_error_field
}

fn chunk_text(event: &Value) -> Option<&str> {
    first_string(event, &["text", "delta", "content"])
}
