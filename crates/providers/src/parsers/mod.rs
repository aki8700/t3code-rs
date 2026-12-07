use serde_json::Value;
use std::collections::{HashMap, HashSet};
use t3_core::{
    protocol::StreamEvent,
    types::{ProviderId, TurnItemKind},
};

mod antigravity;
mod claude;
mod codex;
mod opencode;
mod shared;
#[cfg(test)]
mod tests;
mod usage;

pub(crate) use shared::provider_error;
pub(super) use shared::*;
use usage::UsageFields;

pub(crate) struct Parser {
    provider: ProviderId,
    session: Option<String>,
    partial_text: bool,
    partial_reasoning: bool,
    claude_step_context: bool,
    codex_text: HashMap<String, String>,
    codex_calls: HashSet<String>,
    claude_model_usage: HashMap<String, UsageFields>,
    opencode_step_finished: bool,
    antigravity_step_usage: bool,
}

impl Parser {
    pub(crate) fn new(provider: ProviderId) -> Self {
        Self {
            provider,
            session: None,
            partial_text: false,
            partial_reasoning: false,
            claude_step_context: false,
            codex_text: std::collections::HashMap::new(),
            codex_calls: std::collections::HashSet::new(),
            claude_model_usage: std::collections::HashMap::new(),
            opencode_step_finished: false,
            antigravity_step_usage: false,
        }
    }

    pub(crate) fn parse(&mut self, event: &Value) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        let session = match self.provider {
            ProviderId::Claude => string(event, "session_id"),
            ProviderId::Codex => {
                string(event, "thread_id").filter(|_| kind(event) == "thread.started")
            }
            ProviderId::OpenCode => first_string(event, &["sessionID", "session_id"]),
            ProviderId::Antigravity => {
                string(event, "conversation_id").filter(|_| string(event, "event") == Some("init"))
            }
            ProviderId::GeminiApp | ProviderId::GeminiWeb | ProviderId::Mock => None,
            _ => None,
        };
        if let Some(session) = session.filter(|session| !session.is_empty())
            && self.session.as_deref() != Some(session)
        {
            self.session = Some(session.to_owned());
            out.push(StreamEvent::SessionStarted {
                provider_session_id: session.to_owned(),
            });
        }
        match self.provider {
            ProviderId::Claude => self.claude(event, &mut out),
            ProviderId::Antigravity => self.antigravity(event, &mut out),
            ProviderId::Codex => self.codex(event, &mut out),
            ProviderId::OpenCode => self.opencode(event, &mut out),
            ProviderId::GeminiApp | ProviderId::GeminiWeb | ProviderId::Mock => {}
            _ => {}
        }
        out
    }

    pub(crate) fn finish(&self) -> Option<StreamEvent> {
        // OpenCode emits one step_finish per model step, then closes stdout at the end of the run.
        self.opencode_step_finished
            .then_some(StreamEvent::Completed { final_text: None })
    }
}
