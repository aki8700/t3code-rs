//! Agent Client Protocol (ACP) stdio bridge for the Gemini drivers.
//!
//! Lets any ACP client (for example upstream T3 Code's "ACP Registry → Local
//! command" provider) drive Gemini Web or the Gemini app through the same
//! drivers `t3d serve` uses. Each ACP session is backed by one thread row in a
//! dedicated store so a session id keeps pointing at the same Gemini
//! conversation across restarts.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::Utc;
use serde_json::{Value, json};
use t3_core::{
    CoreError, CoreResult, HarnessKind, InteractionMode, ModelSelection, PromptPayload,
    ProviderDriver, ProviderId, RuntimeMode, ServerConfig, Store, Thread, ThreadStatus,
    TurnRequest, protocol::StreamEvent,
};
use t3_store::SqliteStore;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, mpsc};
use uuid::Uuid;

const PROTOCOL_VERSION: u64 = 1;

/// One selectable (model, effort) pair, advertised to the client as a model id.
#[derive(Clone)]
struct ModelChoice {
    id: String,
    name: String,
    model: String,
    effort: Option<String>,
}

struct Session {
    thread_id: Uuid,
    cwd: PathBuf,
    choice: ModelChoice,
    resume: Option<String>,
    active_run: Option<Uuid>,
    cancel_requested: bool,
}

struct Bridge {
    host_thread: Option<String>,
    provider: ProviderId,
    driver: Arc<dyn ProviderDriver>,
    store: SqliteStore,
    choices: Vec<ModelChoice>,
    sessions: Mutex<HashMap<Uuid, Session>>,
    out: mpsc::UnboundedSender<Value>,
}

/// Serves ACP over stdin/stdout until stdin closes.
///
/// `task` runs every Gemini app turn in Task mode, with its file and shell tools.
/// `instructions` is a file whose text is sent with every task.
pub async fn serve(
    config: ServerConfig,
    provider: ProviderId,
    task: bool,
    instructions: Option<PathBuf>,
) -> CoreResult<()> {
    if task && provider != ProviderId::GeminiApp {
        return Err(CoreError::InvalidArgument(
            "--task is only supported by gemini-app".into(),
        ));
    }
    let instructions = instructions
        .map(|path| {
            let text = std::fs::read_to_string(&path)
                .map_err(|e| CoreError::InvalidArgument(format!("{}: {e}", path.display())))?;
            Ok::<_, CoreError>(crate::gemini_app::Instructions { path, text })
        })
        .transpose()?;
    let acp_dir = config.data_dir.join("acp");
    std::fs::create_dir_all(&acp_dir).map_err(|e| CoreError::Storage(e.to_string()))?;
    let store = SqliteStore::open(acp_dir.join("state.sqlite"), config.storage.clone())?;
    let driver: Arc<dyn ProviderDriver> = match provider {
        ProviderId::GeminiWeb => Arc::new(crate::gemini_web::Driver::new(&config, store.clone())),
        ProviderId::GeminiApp => {
            let driver = crate::gemini_app::Driver::new(&config, store.clone());
            Arc::new(if task {
                driver.always_task(instructions)
            } else {
                driver
            })
        }
        other => {
            return Err(CoreError::InvalidArgument(format!(
                "ACP bridge supports gemini-web and gemini-app, not {other:?}"
            )));
        }
    };

    let (out, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(message) = out_rx.recv().await {
            let mut line = message.to_string();
            line.push('\n');
            if stdout.write_all(line.as_bytes()).await.is_err() || stdout.flush().await.is_err() {
                break;
            }
        }
    });

    // T3 starts a fresh ACP subprocess with session/new on every delegated turn.
    let host_thread = if task && provider == ProviderId::GeminiApp {
        std::env::var("T3CODE_THREAD_ID")
            .ok()
            .filter(|id| !id.trim().is_empty())
    } else {
        None
    };
    let bridge = Arc::new(Bridge {
        host_thread,
        choices: model_choices(&provider),
        provider,
        driver,
        store,
        sessions: Mutex::new(HashMap::new()),
        out,
    });

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))?
    {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            tracing::warn!("ignoring non-JSON line from ACP client");
            continue;
        };
        let bridge = Arc::clone(&bridge);
        tokio::spawn(async move { bridge.dispatch(message).await });
    }
    drop(bridge);
    let _ = writer.await;
    Ok(())
}

fn model_choices(provider: &ProviderId) -> Vec<ModelChoice> {
    t3_providers::ProviderRegistry::default_models(provider.clone())
        .into_iter()
        .flat_map(|spec| {
            if spec.effort_levels.is_empty() {
                return vec![ModelChoice {
                    id: spec.id.clone(),
                    name: spec.label.clone(),
                    model: spec.id,
                    effort: None,
                }];
            }
            // The model's default effort comes first so a bare model id maps to it.
            let mut efforts = spec.effort_levels.clone();
            if let Some(default) = &spec.default_effort {
                efforts.retain(|e| e != default);
                efforts.insert(0, default.clone());
            }
            efforts
                .into_iter()
                .enumerate()
                .map(|(index, effort)| ModelChoice {
                    id: if index == 0 {
                        spec.id.clone()
                    } else {
                        format!("{}:{effort}", spec.id)
                    },
                    name: format!("{} · {effort}", spec.label),
                    model: spec.id.clone(),
                    effort: Some(effort),
                })
                .collect()
        })
        .collect()
}

fn text_of_prompt(blocks: &[Value]) -> String {
    blocks
        .iter()
        .filter_map(|block| match block["type"].as_str()? {
            "text" => block["text"].as_str().map(str::to_owned),
            "resource_link" => block["uri"].as_str().map(|uri| format!("@{uri}")),
            "resource" => block["resource"]["text"].as_str().map(str::to_owned),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

impl Bridge {
    async fn dispatch(&self, message: Value) {
        let method = message["method"].as_str().unwrap_or_default().to_owned();
        let params = message["params"].clone();
        let Some(id) = message.get("id").cloned() else {
            if method == "session/cancel" {
                self.cancel(&params).await;
            }
            return;
        };
        let result = match method.as_str() {
            "initialize" => Ok(self.initialize()),
            "authenticate" => Ok(json!({})),
            "session/new" => self.new_session(&params, None).await,
            "session/load" | "session/resume" => self.load_session(&params).await,
            "session/set_model" => self.set_model(&params).await,
            "session/prompt" => self.prompt(&params).await,
            _ => Err((-32601, format!("method not found: {method}"))),
        };
        let reply = match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, message)) => {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
            }
        };
        let _ = self.out.send(reply);
    }

    fn initialize(&self) -> Value {
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "agentCapabilities": {
                "loadSession": true,
                "promptCapabilities": {"image": false, "audio": false, "embeddedContext": true},
            },
            "authMethods": [],
            "agentInfo": {"name": format!("t3d-{:?}", self.provider).to_lowercase(), "version": env!("CARGO_PKG_VERSION")},
        })
    }

    fn models_value(&self, current: &ModelChoice) -> Value {
        json!({
            "availableModels": self.choices.iter().map(|c| json!({"modelId": c.id, "name": c.name})).collect::<Vec<_>>(),
            "currentModelId": current.id,
        })
    }

    async fn new_session(&self, params: &Value, id: Option<Uuid>) -> Result<Value, (i64, String)> {
        let cwd = PathBuf::from(
            params["cwd"]
                .as_str()
                .ok_or((-32602, "cwd is required".into()))?,
        );
        let id = match &self.host_thread {
            Some(host) => self
                .store
                .gemini_acp_session(host.clone(), id)
                .await
                .map_err(internal)?,
            None => id.unwrap_or_else(Uuid::new_v4),
        };
        let thread = self.ensure_thread(id, &cwd).await.map_err(internal)?;
        let choice = self
            .choices
            .iter()
            .find(|c| {
                c.model == thread.model_selection.model && c.effort == thread.model_selection.effort
            })
            .or_else(|| self.choices.first())
            .cloned()
            .ok_or((-32603, "no models available".into()))?;
        let models = self.models_value(&choice);
        let mut sessions = self.sessions.lock().await;
        if sessions.get(&id).is_some_and(|s| s.active_run.is_some()) {
            return Err((-32602, "a prompt is already running in this session".into()));
        }
        sessions.insert(
            thread.id,
            Session {
                thread_id: thread.id,
                cwd,
                choice,
                resume: thread.provider_session_id,
                active_run: None,
                cancel_requested: false,
            },
        );
        Ok(json!({"sessionId": thread.id.to_string(), "models": models}))
    }

    async fn load_session(&self, params: &Value) -> Result<Value, (i64, String)> {
        let id = session_id(params)?;
        let mut reply = self.new_session(params, Some(id)).await?;
        reply.as_object_mut().map(|o| o.remove("sessionId"));
        Ok(reply)
    }

    async fn ensure_thread(&self, id: Uuid, cwd: &PathBuf) -> CoreResult<Thread> {
        if let Ok(thread) = self.store.get_thread(id).await {
            return Ok(thread);
        }
        let project = match self
            .store
            .list_projects()
            .await?
            .into_iter()
            .find(|p| &p.workspace_root == cwd)
        {
            Some(project) => project,
            None => {
                let title = cwd.file_name().map_or_else(
                    || cwd.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                self.store.create_project(title, cwd.clone()).await?
            }
        };
        let first = self.choices.first().cloned();
        let now = Utc::now();
        self.store
            .create_thread(Thread {
                id,
                project_id: project.id,
                parent_thread_id: None,
                relationship: None,
                title: "ACP session".into(),
                model_selection: ModelSelection {
                    provider: self.provider.clone(),
                    model: first.as_ref().map(|c| c.model.clone()).unwrap_or_default(),
                    effort: first.and_then(|c| c.effort),
                    agent: None,
                },
                runtime_mode: RuntimeMode::FullAccess,
                interaction_mode: InteractionMode::Default,
                status: ThreadStatus::Idle,
                worktree_path: None,
                branch: None,
                provider_session_id: None,
                archived: false,
                pinned: false,
                created_at: now,
                updated_at: now,
            })
            .await
    }

    async fn set_model(&self, params: &Value) -> Result<Value, (i64, String)> {
        let id = session_id(params)?;
        let model_id = params["modelId"].as_str().unwrap_or_default();
        let choice = self
            .choices
            .iter()
            .find(|c| c.id == model_id)
            .cloned()
            .ok_or((-32602, format!("unknown model: {model_id}")))?;
        let mut sessions = self.sessions.lock().await;
        let session = sessions
            .get_mut(&id)
            .ok_or((-32602, "unknown session".into()))?;
        self.store
            .update_thread_model(
                session.thread_id,
                ModelSelection {
                    provider: self.provider.clone(),
                    model: choice.model.clone(),
                    effort: choice.effort.clone(),
                    agent: None,
                },
            )
            .await
            .map_err(internal)?;
        session.choice = choice;
        Ok(json!({}))
    }

    async fn cancel(&self, params: &Value) {
        let Ok(id) = session_id(params) else { return };
        let run = self.sessions.lock().await.get_mut(&id).and_then(|s| {
            s.cancel_requested = s.active_run.is_some();
            s.active_run
        });
        if let Some(run) = run {
            let _ = self.driver.interrupt(run).await;
        }
    }

    async fn prompt(&self, params: &Value) -> Result<Value, (i64, String)> {
        let id = session_id(params)?;
        let text = text_of_prompt(
            params["prompt"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default(),
        );
        let run_id = Uuid::new_v4();
        let req = {
            let mut sessions = self.sessions.lock().await;
            let session = sessions
                .get_mut(&id)
                .ok_or((-32602, "unknown session".into()))?;
            if session.active_run.is_some() {
                return Err((-32602, "a prompt is already running in this session".into()));
            }
            session.active_run = Some(run_id);
            TurnRequest {
                thread_id: session.thread_id,
                run_id,
                workspace_dir: session.cwd.clone(),
                prompt: PromptPayload::Text(text),
                model_selection: ModelSelection {
                    provider: self.provider.clone(),
                    model: session.choice.model.clone(),
                    effort: session.choice.effort.clone(),
                    agent: None,
                },
                runtime_mode: RuntimeMode::FullAccess,
                interaction_mode: InteractionMode::Default,
                resume_session_id: session.resume.clone(),
                attachments: Vec::new(),
                mcp_injection: None,
                harness_kind: HarnessKind::Standard,
                is_swarm: false,
                keep_open_for_followups: false,
            }
        };

        let (tx, mut rx) = mpsc::unbounded_channel();
        let driver = Arc::clone(&self.driver);
        let turn = tokio::spawn(async move { driver.run_turn(req, tx).await });

        let mut streamed = false;
        let mut failure = None;
        let mut resume = None;
        while let Some(event) = rx.recv().await {
            match event {
                StreamEvent::SessionStarted {
                    provider_session_id,
                } => resume = Some(provider_session_id),
                StreamEvent::AssistantDelta { text } => {
                    streamed = true;
                    self.update(id, json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}));
                }
                StreamEvent::ReasoningDelta { text } => {
                    self.update(id, json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": text}}));
                }
                StreamEvent::Item {
                    kind,
                    summary,
                    payload,
                } => {
                    self.update(
                        id,
                        json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": Uuid::new_v4().to_string(),
                            "title": summary.unwrap_or_else(|| format!("{kind:?}")),
                            "kind": "other",
                            "status": "completed",
                            "rawOutput": payload,
                        }),
                    );
                }
                StreamEvent::Completed {
                    final_text: Some(text),
                } if !streamed && !text.is_empty() => {
                    self.update(id, json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}));
                }
                StreamEvent::Failed { message, .. } | StreamEvent::RateLimited { message, .. } => {
                    failure = Some(message);
                }
                _ => {}
            }
        }
        let outcome = turn.await.map_err(|e| (-32603, e.to_string()))?;

        let cancelled = {
            let mut sessions = self.sessions.lock().await;
            let session = sessions.get_mut(&id);
            let cancelled = session.as_ref().is_some_and(|s| s.cancel_requested);
            if let Some(session) = session {
                session.active_run = None;
                session.cancel_requested = false;
                if let Some(resume) = resume.clone() {
                    session.resume = Some(resume);
                }
            }
            cancelled
        };
        if let Some(resume) = resume {
            let _ = self.store.update_thread_session_id(id, resume).await;
        }
        outcome.map_err(internal)?;
        if let Some(message) = failure {
            return Err((-32603, message));
        }
        Ok(json!({"stopReason": if cancelled { "cancelled" } else { "end_turn" }}))
    }

    fn update(&self, session: Uuid, update: Value) {
        let _ = self.out.send(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {"sessionId": session.to_string(), "update": update},
        }));
    }
}

fn session_id(params: &Value) -> Result<Uuid, (i64, String)> {
    params["sessionId"]
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or((-32602, "sessionId must be a UUID".into()))
}

fn internal(error: CoreError) -> (i64, String) {
    (-32603, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_model_id_selects_the_default_effort() {
        let choices = model_choices(&ProviderId::GeminiWeb);
        let neon = choices
            .iter()
            .find(|c| c.id == "neon")
            .expect("neon listed");
        assert_eq!(neon.effort.as_deref(), Some("high"));
        assert!(
            choices
                .iter()
                .any(|c| c.id == "neon:low" && c.effort.as_deref() == Some("low"))
        );
    }

    #[test]
    fn prompt_blocks_flatten_to_text() {
        let blocks = [
            json!({"type": "text", "text": "読んで"}),
            json!({"type": "resource_link", "uri": "file:///tmp/a.md", "name": "a.md"}),
            json!({"type": "image", "data": "", "mimeType": "image/png"}),
        ];
        assert_eq!(text_of_prompt(&blocks), "読んで\n\n@file:///tmp/a.md");
    }
}
