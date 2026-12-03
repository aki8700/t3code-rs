use super::SwarmTurn;
use crate::coordinator::{RunCoordinator, ThreadGuard};
use serde::Deserialize;
use t3_core::CoreResult;
use uuid::Uuid;

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case")]
pub(crate) enum SwarmAction {
    SwarmPostMessage { text: String },
}

impl SwarmTurn {
    pub(crate) fn actions(&self, assistant: &str) -> Vec<SwarmAction> {
        let Some(marker) = self.marker.as_deref() else {
            return Vec::new();
        };
        let mut parsed = Vec::new();
        for line in assistant.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix(marker)
                && let Ok(action) = serde_json::from_str::<SwarmAction>(rest.trim())
            {
                parsed.push(action);
            }
        }
        parsed
    }
}

impl RunCoordinator {
    pub(crate) async fn apply_swarm_actions(
        &self,
        _guard: &ThreadGuard,
        thread_id: Uuid,
        _run_id: Uuid,
        actions: Vec<SwarmAction>,
    ) -> CoreResult<()> {
        for action in actions {
            match action {
                SwarmAction::SwarmPostMessage { text } => {
                    let _ = self.post_message_outcome(thread_id, None, text).await?;
                }
            }
        }
        Ok(())
    }
}
