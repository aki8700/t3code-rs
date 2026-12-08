use super::{ENDED_ERROR_CHARS, MAX_MESSAGE_BYTES, SwarmTurn, wake::sanitize_partial_summary};
use crate::coordinator::{RunCoordinator, ThreadGuard};
use serde::Deserialize;
use std::fmt::Write;
use t3_core::{CoreResult, SwarmWorkerSpec};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case")]
pub(crate) enum Action {
    #[serde(rename = "swarm_add_worker")]
    Add(SwarmWorkerSpec),
    #[serde(rename = "swarm_post_message")]
    Post { text: String },
    #[serde(rename = "swarm_kill_worker")]
    Kill { name: String },
}

impl SwarmTurn {
    pub(crate) fn actions(&self, output: &str) -> Vec<Action> {
        if self.gemini_worker {
            // Only the coordinator is addressed. The verbatim answer is kept on the thread.
            let report = format!("@coordinator [done] {}", output.replace('@', "＠"));
            return vec![Action::Post {
                text: t3_maki::cap_section_utf8(&report, MAX_MESSAGE_BYTES).0,
            }];
        }
        let Some(marker) = &self.marker else {
            return Vec::new();
        };
        let is_worker = self.worker_name.is_some();
        let mut actions = output
            .lines()
            .rev()
            .filter(|line| !line.trim().is_empty())
            .map_while(|line| line.strip_prefix(marker)?.strip_prefix(' '))
            .take(8)
            .filter_map(|action| serde_json::from_str(action).ok())
            .filter(|action| !is_worker || !matches!(action, Action::Add(_)))
            .collect::<Vec<_>>();
        actions.reverse();
        actions
    }
}

impl RunCoordinator {
    pub(crate) async fn apply_swarm_actions(
        &self,
        guard: &ThreadGuard,
        thread_id: Uuid,
        run_id: Uuid,
        actions: Vec<Action>,
    ) -> CoreResult<()> {
        // These actions run after the coordinator's turn ended, so it cannot see
        // an error. Apply the rest and report failures on the board instead.
        let mut failures = String::new();
        for action in actions {
            let (label, result) = match action {
                Action::Add(spec) => (
                    format!("swarm_add_worker {}", spec.name),
                    self.add_worker_locked(guard, thread_id, spec, true)
                        .await
                        .map(drop),
                ),
                Action::Post { text } if text.len() > MAX_MESSAGE_BYTES => {
                    let sender = self
                        .get_board(thread_id)
                        .await
                        .ok()
                        .flatten()
                        .and_then(|board| {
                            board
                                .members
                                .into_iter()
                                .find(|member| member.thread_id == thread_id)
                        })
                        .map(|member| member.name)
                        .unwrap_or_else(|| thread_id.to_string());
                    let resend = if sender == "coordinator" {
                        "Send one shortened resend from the original response."
                    } else {
                        "Ask the sender for one shortened resend through a regular mention."
                    };
                    let preview = sanitize_partial_summary(&text)
                        .map(|summary| format!(" preview: {summary}"))
                        .unwrap_or_default();
                    let _ = writeln!(
                        failures,
                        "- swarm_post_message: sender {sender}, run {run_id}, {} UTF-8 bytes (limit {MAX_MESSAGE_BYTES}). The original response is in the sender's thread. {resend}{preview}",
                        text.len()
                    );
                    continue;
                }
                Action::Post { text } => {
                    let depth = self.wake_depth(thread_id);
                    (
                        "swarm_post_message".to_owned(),
                        self.post_locked(guard, thread_id, None, text, depth)
                            .await
                            .map(drop),
                    )
                }
                Action::Kill { name } => (
                    format!("swarm_kill_worker {name}"),
                    self.kill_worker_locked(guard, thread_id, &name, true)
                        .await
                        .map(drop),
                ),
            };
            if let Err(error) = result {
                let error: String = error.to_string().chars().take(ENDED_ERROR_CHARS).collect();
                let _ = writeln!(
                    failures,
                    "- {label}: {error}. Fix the action and emit it again."
                );
            }
        }
        if failures.is_empty() {
            return Ok(());
        }
        let text = format!("@coordinator Swarm action(s) failed:\n{failures}");
        let (text, _) = t3_maki::cap_section_utf8(&text, MAX_MESSAGE_BYTES);
        let depth = self.wake_depth(thread_id);
        self.post_locked(guard, thread_id, Some(("system", None)), text, depth)
            .await
            .map(drop)
    }
}
