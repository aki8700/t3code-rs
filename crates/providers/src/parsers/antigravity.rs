use super::*;

impl Parser {
    pub(super) fn antigravity(&mut self, event: &Value, out: &mut Vec<StreamEvent>) {
        if let Some(ev) = string(event, "event") {
            match ev {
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
                        push_context_usage(ProviderId::Antigravity, usage, out);
                    }
                    if string(step, "state") == Some("DONE")
                        && let Some(st) = string(step, "step_type")
                    {
                        if st.contains("command") {
                            push_item(out, TurnItemKind::CommandExecution, step);
                        } else if st.contains("file") {
                            push_item(out, TurnItemKind::FileChange, step);
                        } else if st.contains("tool") {
                            push_item(out, TurnItemKind::ToolResult, step);
                        }
                    }
                    return;
                }
                "result" => {
                    let res = event.get("result").unwrap_or(event);
                    let usage = res.get("usage").unwrap_or(&Value::Null);
                    if has_cache_tokens(usage) {
                        push_context_usage(ProviderId::Antigravity, usage, out);
                    }
                    push_usage(out, ProviderId::Antigravity, usage);
                    let status = string(res, "status").unwrap_or("");
                    let failed = status.eq_ignore_ascii_case("error")
                        || status.eq_ignore_ascii_case("failed")
                        || string(res, "error").is_some_and(|e| !e.is_empty());
                    if failed {
                        out.push(error_event(res));
                    } else {
                        out.push(StreamEvent::Completed {
                            final_text: first_string(res, &["response", "result", "text"])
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
            "result" | "completed" | "done" => {
                stream_json_result(ProviderId::Antigravity, event, out)
            }
            "error" | "failed" | "rate_limit" | "rate_limited" => out.push(error_event(event)),
            _ => {}
        }
    }
}
