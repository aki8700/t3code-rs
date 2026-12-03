use crate::{
    catalog,
    process::{self, ActiveRunMap, Input},
};
use async_trait::async_trait;
use chrono::Utc;
use serde_json::Value;
use std::path::PathBuf;
use t3_core::{
    protocol::StreamEvent,
    traits::{CoreError, CoreResult, ProviderDriver, TurnRequest},
    types::{PendingRequest, PendingRequestKind, PendingResponse, ProviderHealth, ProviderId},
};
use tokio::{process::Command, sync::mpsc};
use uuid::Uuid;

/// Typed approval prompt specification before binding to concrete `(thread_id, run_id)`.
/// Avoids constructing `PendingRequest` with uninitialized `Uuid::nil()` placeholders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalPrompt {
    pub provider_request_id: String,
    pub kind: PendingRequestKind,
    pub title: String,
    pub payload: Value,
}

impl ApprovalPrompt {
    pub fn new(
        provider_request_id: impl Into<String>,
        kind: PendingRequestKind,
        title: impl Into<String>,
        payload: Value,
    ) -> Self {
        Self {
            provider_request_id: provider_request_id.into(),
            kind,
            title: title.into(),
            payload,
        }
    }

    /// Binds this prompt to concrete thread and run identifiers.
    pub fn into_pending_request(self, thread_id: Uuid, run_id: Uuid) -> PendingRequest {
        let mut payload = self.payload;
        if let Some(map) = payload.as_object_mut()
            && !map.contains_key("_provider_request_id")
        {
            map.insert(
                "_provider_request_id".into(),
                Value::String(self.provider_request_id),
            );
        }
        PendingRequest {
            id: Uuid::new_v4(),
            thread_id,
            run_id,
            kind: self.kind,
            title: self.title,
            payload,
            created_at: Utc::now(),
        }
    }
}

/// Provider-specific CLI adapter implemented by each local CLI backend.
pub trait CliAdapter: Send + Sync + Clone + 'static {
    fn provider_id(&self) -> ProviderId;

    fn supports_mcp(&self) -> bool {
        true
    }

    fn build_command(&self, cmd: &mut Command, req: &TurnRequest) -> Input;
}

/// Generic `ProviderDriver` backed by a local CLI binary and a [`CliAdapter`].
#[derive(Clone)]
pub struct CliDriver<A: CliAdapter> {
    bin: PathBuf,
    active: ActiveRunMap,
    adapter: A,
}

impl<A: CliAdapter> CliDriver<A> {
    pub fn with_adapter(binary: impl Into<PathBuf>, adapter: A) -> Self {
        Self {
            bin: binary.into(),
            active: ActiveRunMap::default(),
            adapter,
        }
    }

    pub(crate) fn command(&self) -> Command {
        process::command(&self.bin)
    }

    async fn health(&self) -> ProviderHealth {
        let provider = self.adapter.provider_id();
        let version = process::version(self.command()).await;
        ProviderHealth {
            provider: provider.clone(),
            available: version.is_ok(),
            binary_path: Some(self.bin.clone()),
            version: version
                .as_ref()
                .ok()
                .filter(|value| !value.is_empty())
                .cloned(),
            models: catalog::default_models(provider),
            error: version.err(),
        }
    }
}

#[async_trait]
impl<A: CliAdapter> ProviderDriver for CliDriver<A> {
    fn provider_id(&self) -> ProviderId {
        self.adapter.provider_id()
    }

    fn supports_mcp(&self) -> bool {
        self.adapter.supports_mcp()
    }

    async fn health_check(&self) -> ProviderHealth {
        self.health().await
    }

    async fn run_turn(
        &self,
        mut req: TurnRequest,
        tx: mpsc::UnboundedSender<StreamEvent>,
    ) -> CoreResult<()> {
        req.workspace_dir = std::path::absolute(&req.workspace_dir)
            .map_err(|err| CoreError::InvalidArgument(format!("CLI workspace: {err}")))?;
        let mut cmd = self.command();
        cmd.current_dir(&req.workspace_dir);
        let input = self.adapter.build_command(&mut cmd, &req);
        let secret = req
            .mcp_injection
            .as_ref()
            .map(|spec| spec.internal_token.as_str());
        let tool_profile = req
            .mcp_injection
            .as_ref()
            .map(|spec| spec.tool_profile)
            .unwrap_or_default();
        process::run_turn_with_profile(
            &self.active,
            req.run_id,
            self.adapter.provider_id(),
            cmd,
            process::TurnProcessConfig::new(
                self.adapter.provider_id(),
                input,
                secret,
                tool_profile,
            )
            .with_harness_kind(req.harness_kind),
            tx,
        )
        .await
    }

    async fn send_steer(&self, run_id: Uuid, message: String) -> CoreResult<bool> {
        Ok(process::send_steer(&self.active, run_id, message))
    }

    async fn respond_request(&self, run_id: Uuid, resp: PendingResponse) -> CoreResult<bool> {
        Ok(process::send_control_response(&self.active, run_id, &resp))
    }

    async fn interrupt(&self, run_id: Uuid) -> CoreResult<()> {
        process::interrupt(&self.active, run_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_prompt_binds_concrete_thread_and_run_ids_without_nil_placeholders() {
        let thread_id = Uuid::new_v4();
        let run_id = Uuid::new_v4();
        let prompt = ApprovalPrompt::new(
            "req-42",
            PendingRequestKind::ToolApproval,
            "Run cargo test",
            serde_json::json!({"tool": "Bash", "input": {"command": "cargo test"}}),
        );
        let pending = prompt.into_pending_request(thread_id, run_id);
        assert_ne!(pending.id, Uuid::nil());
        assert_eq!(pending.thread_id, thread_id);
        assert_eq!(pending.run_id, run_id);
        assert_eq!(pending.kind, PendingRequestKind::ToolApproval);
        assert_eq!(pending.title, "Run cargo test");
        assert_eq!(pending.payload["_provider_request_id"], "req-42");
    }
}
