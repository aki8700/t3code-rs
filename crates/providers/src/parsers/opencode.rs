use super::*;

impl Parser {
    pub(super) fn opencode(&mut self, event: &Value, out: &mut Vec<StreamEvent>) {
        let part = event.get("part").unwrap_or(event);
        match kind(event) {
            "step_start" => self.opencode_step_finished = false,
            "text" | "reasoning" => {
                push_delta(out, string(part, "text"), kind(event) == "reasoning");
            }
            "tool_use" => {
                push_item(out, TurnItemKind::ToolCall, part);
                let state = &part["state"];
                if matches!(string(state, "status"), Some("completed" | "error"))
                    || state.get("output").is_some()
                {
                    push_item(out, TurnItemKind::ToolResult, part);
                }
            }
            "tool_result" => push_item(out, TurnItemKind::ToolResult, part),
            "command_execution" => push_item(out, TurnItemKind::CommandExecution, part),
            "file_change" => push_item(out, TurnItemKind::FileChange, part),
            "step_finish" => {
                self.opencode_step_finished = true;
                let tokens = part.get("tokens").or(event.get("usage")).unwrap_or(part);
                if has_cache_tokens(tokens) {
                    push_context_usage(ProviderId::OpenCode, tokens, out);
                }
                push_usage(out, ProviderId::OpenCode, tokens);
            }
            "error" | "failed" | "rate_limit" | "rate_limited" => out.push(error_event(event)),
            _ => {}
        }
    }
}
