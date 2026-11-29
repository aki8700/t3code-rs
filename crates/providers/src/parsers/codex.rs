use super::*;

impl Parser {
    pub(super) fn codex(&mut self, event: &Value, out: &mut Vec<StreamEvent>) {
        match kind(event) {
            "item.started" | "item.updated" | "item.completed" => {
                self.codex_item(&event["item"], kind(event) == "item.completed", out);
            }
            "turn.completed" => {
                // On resume this usage is the session's running total, not this run's share
                // or the context size. The server replaces it with the session file's delta.
                push_usage(out, ProviderId::Codex, &event["usage"]);
                out.push(StreamEvent::Completed { final_text: None });
            }
            "error"
                if string(event, "message")
                    .is_some_and(|message| message.starts_with("Reconnecting...")) => {}
            "turn.failed" | "error" | "rate_limit" | "rate_limited" => out.push(error_event(event)),
            _ => {}
        }
    }

    fn codex_item(&mut self, item: &Value, complete: bool, out: &mut Vec<StreamEvent>) {
        let item_type = kind(item);
        let id = string(item, "id");
        match item_type {
            "agent_message" | "reasoning" => {
                if let Some(text) = string(item, "text") {
                    let previous = id.and_then(|id| self.codex_text.get(id));
                    let delta = previous
                        .and_then(|prev| text.strip_prefix(prev))
                        .unwrap_or(text);
                    push_delta(out, Some(delta), item_type == "reasoning");
                    if let Some(id) = id {
                        if complete {
                            self.codex_text.remove(id);
                        } else {
                            self.codex_text.insert(id.to_owned(), text.to_owned());
                        }
                    }
                }
            }
            "mcp_tool_call" | "dynamic_tool_call" | "collab_tool_call" => {
                if id.is_none_or(|id| self.codex_calls.insert(id.to_owned())) {
                    push_item(out, TurnItemKind::ToolCall, item);
                }
                if complete {
                    push_item(out, TurnItemKind::ToolResult, item);
                    if let Some(id) = id {
                        self.codex_calls.remove(id);
                    }
                }
            }
            "command_execution" if complete => push_item(out, TurnItemKind::CommandExecution, item),
            "file_change" if complete => push_item(out, TurnItemKind::FileChange, item),
            "web_search" if complete => push_item(out, TurnItemKind::ToolCall, item),
            _ => {}
        }
    }
}
