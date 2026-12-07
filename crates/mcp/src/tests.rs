use super::*;
use std::sync::{Arc, Mutex};
use t3_maki::{CompactionEconInput, Prices};

#[derive(Debug, PartialEq, Eq)]
struct RecordedMerge {
    caller_id: Uuid,
    child_thread_id: Uuid,
    commit_message: Option<String>,
    cleanup: bool,
}

struct StubBackend {
    threads: Vec<Thread>,
    support_merge: bool,
    last_merge: Arc<Mutex<Option<RecordedMerge>>>,
}

impl StubBackend {
    fn new(threads: Vec<Thread>, support_merge: bool) -> Self {
        Self {
            threads,
            support_merge,
            last_merge: Arc::new(Mutex::new(None)),
        }
    }
}

#[async_trait]
impl OrchestratorBackend for StubBackend {
    async fn get_thread(&self, id: Uuid) -> CoreResult<Thread> {
        self.threads
            .iter()
            .find(|t| t.id == id)
            .cloned()
            .ok_or_else(|| CoreError::NotFound("thread".into()))
    }

    async fn memory_save(
        &self,
        caller_id: Uuid,
        input: MemorySaveInput,
    ) -> CoreResult<MemoryEntry> {
        self.get_thread(caller_id).await?;
        Ok(MemoryEntry {
            id: caller_id,
            scope: input.scope.unwrap_or_default(),
            kind: input.kind.unwrap_or(MemoryKind::Note),
            mem_key: input.key,
            content: input.content,
            confidence: input.confidence.unwrap_or(1.0),
            access_count: 0,
            last_accessed_at: chrono::DateTime::UNIX_EPOCH,
            created_at: chrono::DateTime::UNIX_EPOCH,
            superseded_by: None,
        })
    }

    async fn memory_recall(
        &self,
        caller_id: Uuid,
        input: MemoryRecallInput,
    ) -> CoreResult<Vec<MemoryHit>> {
        let score = input.limit.unwrap_or_default() as f64;
        let entry = self
            .memory_save(
                caller_id,
                MemorySaveInput {
                    scope: input.scope,
                    kind: input.kind,
                    key: "result".into(),
                    content: input.query.unwrap_or_default(),
                    confidence: None,
                },
            )
            .await?;
        Ok(vec![MemoryHit { entry, score }])
    }

    async fn memory_forget(&self, caller_id: Uuid, id: Uuid) -> CoreResult<bool> {
        self.get_thread(caller_id).await?;
        Ok(caller_id == id)
    }

    async fn canvas_put(&self, thread_id: Uuid, input: CanvasPutInput) -> CoreResult<CanvasFrame> {
        self.get_thread(thread_id).await?;
        Ok(CanvasFrame {
            thread_id,
            frame_id: input.frame_id,
            revision: 1,
            title: input.title,
            mime_type: input.mime_type.unwrap_or_default(),
            blob_hash: input.content,
            x: input.x.unwrap_or_default(),
            y: input.y.unwrap_or_default(),
            w: input.w.unwrap_or_default(),
            h: input.h.unwrap_or_default(),
            updated_at: chrono::DateTime::UNIX_EPOCH,
        })
    }

    async fn canvas_list(&self, thread_id: Uuid) -> CoreResult<Vec<CanvasFrame>> {
        Ok(vec![
            self.canvas_put(
                thread_id,
                CanvasPutInput {
                    frame_id: "listed".into(),
                    title: "Listed frame".into(),
                    mime_type: None,
                    content: String::new(),
                    x: None,
                    y: None,
                    w: None,
                    h: None,
                },
            )
            .await?,
        ])
    }

    async fn canvas_delete(&self, thread_id: Uuid, frame_id: String) -> CoreResult<bool> {
        self.get_thread(thread_id).await?;
        Ok(frame_id == "diagram")
    }

    async fn capabilities(&self) -> CoreResult<Capabilities> {
        Ok(Capabilities {
            providers: vec![],
            model_tiers: vec![],
            routing_hints: default_routing_hints(),
        })
    }

    async fn delegate(
        &self,
        _spec: DelegationSpec,
        _mode: DelegateMode,
    ) -> CoreResult<DelegatedTask> {
        Err(CoreError::InvalidArgument("unused".into()))
    }

    async fn task_status(&self, _task_id: Uuid) -> CoreResult<DelegatedTask> {
        Err(CoreError::InvalidArgument("unused".into()))
    }

    async fn task_cancel(&self, _task_id: Uuid) -> CoreResult<DelegatedTask> {
        Err(CoreError::InvalidArgument("unused".into()))
    }

    async fn task_diff(&self, caller_id: Uuid, child_thread_id: Uuid) -> CoreResult<DiffSummary> {
        if !self.support_merge {
            return Err(CoreError::InvalidArgument(
                "task_diff is unsupported by this backend".into(),
            ));
        }
        Ok(DiffSummary {
            workspace_path: PathBuf::from(format!("/tmp/{caller_id}")),
            git_managed: true,
            branch: Some(format!("t3rs/{child_thread_id}")),
            clean: false,
            total_additions: 3,
            total_deletions: 1,
            files: vec![DiffFile {
                path: "src/lib.rs".into(),
                status: "M".into(),
                additions: 3,
                deletions: 1,
                patch: "+fn hi() {}\n".into(),
            }],
            risk: None,
        })
    }

    async fn task_merge(
        &self,
        caller_id: Uuid,
        child_thread_id: Uuid,
        commit_message: Option<String>,
        cleanup: bool,
    ) -> CoreResult<TaskMergeResult> {
        if !self.support_merge {
            return Err(CoreError::InvalidArgument(
                "task_merge is unsupported by this backend".into(),
            ));
        }
        *self.last_merge.lock().unwrap() = Some(RecordedMerge {
            caller_id,
            child_thread_id,
            commit_message,
            cleanup,
        });
        Ok(TaskMergeResult {
            merged: true,
            child_thread_id,
            branch: "t3rs/child".into(),
            summary: "merged".into(),
            conflict_files: vec![],
            cleaned_up: cleanup,
        })
    }

    async fn thread_list(
        &self,
        _project_id: Option<Uuid>,
        _include_archived: bool,
        _limit: usize,
    ) -> CoreResult<Vec<Thread>> {
        Ok(vec![])
    }

    async fn thread_read(
        &self,
        _thread_id: Uuid,
        _options: ThreadReadOptions,
    ) -> CoreResult<ThreadRead> {
        Err(CoreError::NotFound("thread".into()))
    }

    async fn thread_send(
        &self,
        _thread_id: Uuid,
        _prompt: String,
        _behavior: Option<FollowUpBehavior>,
    ) -> CoreResult<Uuid> {
        Ok(Uuid::nil())
    }

    async fn thread_fork(&self, _thread_id: Uuid, _options: ForkOptions) -> CoreResult<Thread> {
        Err(CoreError::NotFound("thread".into()))
    }

    async fn orch_stats(&self) -> CoreResult<Vec<OrchModelStat>> {
        Ok(vec![])
    }
}

struct DefaultUnsupportedBackend(Thread);

#[async_trait]
impl OrchestratorBackend for DefaultUnsupportedBackend {
    async fn get_thread(&self, id: Uuid) -> CoreResult<Thread> {
        (self.0.id == id)
            .then(|| self.0.clone())
            .ok_or_else(|| CoreError::NotFound("thread".into()))
    }
    async fn capabilities(&self) -> CoreResult<Capabilities> {
        Ok(Capabilities {
            providers: vec![],
            model_tiers: vec![],
            routing_hints: default_routing_hints(),
        })
    }
    async fn delegate(
        &self,
        _spec: DelegationSpec,
        _mode: DelegateMode,
    ) -> CoreResult<DelegatedTask> {
        Err(CoreError::InvalidArgument("unused".into()))
    }
    async fn task_status(&self, _task_id: Uuid) -> CoreResult<DelegatedTask> {
        Err(CoreError::InvalidArgument("unused".into()))
    }
    async fn task_cancel(&self, _task_id: Uuid) -> CoreResult<DelegatedTask> {
        Err(CoreError::InvalidArgument("unused".into()))
    }
    async fn thread_list(
        &self,
        _project_id: Option<Uuid>,
        _include_archived: bool,
        _limit: usize,
    ) -> CoreResult<Vec<Thread>> {
        Ok(vec![])
    }
    async fn thread_read(
        &self,
        _thread_id: Uuid,
        _options: ThreadReadOptions,
    ) -> CoreResult<ThreadRead> {
        Err(CoreError::NotFound("thread".into()))
    }
    async fn thread_send(
        &self,
        _thread_id: Uuid,
        _prompt: String,
        _behavior: Option<FollowUpBehavior>,
    ) -> CoreResult<Uuid> {
        Ok(Uuid::nil())
    }
    async fn thread_fork(&self, _thread_id: Uuid, _options: ForkOptions) -> CoreResult<Thread> {
        Err(CoreError::NotFound("thread".into()))
    }
    async fn orch_stats(&self) -> CoreResult<Vec<OrchModelStat>> {
        Ok(vec![])
    }
}

fn make_thread(
    project_id: Uuid,
    runtime_mode: RuntimeMode,
    interaction_mode: InteractionMode,
) -> Thread {
    let now = "2026-11-25T00:00:00Z".parse().unwrap();
    Thread {
        id: Uuid::new_v4(),
        project_id,
        parent_thread_id: None,
        relationship: None,
        title: "test".into(),
        model_selection: ModelSelection::default(),
        runtime_mode,
        interaction_mode,
        status: ThreadStatus::Idle,
        worktree_path: None,
        branch: None,
        provider_session_id: None,
        archived: false,
        pinned: false,
        created_at: now,
        updated_at: now,
    }
}

fn rpc_call(name: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": name, "arguments": arguments}
    })
}

/// Field names of an argument struct. The pattern has no `..`, so adding a
/// field without listing it here (and in the schema) fails to compile.
macro_rules! fields {
    ($ty:ident { $($field:ident),+ }) => {{
        let _ = |$ty { $($field: _),+ }: $ty| {};
        vec![$(stringify!($field)),+]
    }};
}
pub(crate) use fields;

fn assert_schema_keys(schema: &Value, mut fields: Vec<&str>, path: &str) {
    let mut keys = schema["properties"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    keys.sort_unstable();
    fields.sort_unstable();
    assert_eq!(keys, fields, "{path}");
}

#[test]
fn tool_argument_fields_match_the_declared_schemas() {
    // `SwarmArgs` flattens `input` and `ForkArgs` flattens `options`.
    let _ = |SwarmArgs::<()> {
                 thread_id: _,
                 input: _,
             }| {};
    let swarm = |input: Vec<&'static str>| [vec!["thread_id"], input].concat();
    let with_idempotency = |mut fields: Vec<&'static str>| {
        fields.push("idempotency_key");
        fields
    };
    let mut fork = fields!(ForkArgs {
        thread_id,
        options,
        provider,
        model,
        effort
    });
    fork.retain(|field| *field != "options");
    fork.extend(fields!(ForkOptions {
        title,
        target_model,
        handoff_summary,
        handoff
    }));
    fork.push("idempotency_key");
    let mut expected = vec![
        ("orchestrator_capabilities", vec![]),
        ("pause_all", fields!(PauseAllInput { paused })),
        ("swarm_status", fields!(SwarmStatus { thread_id })),
        (
            "swarm_add_worker",
            with_idempotency(swarm(fields!(SwarmWorkerSpec {
                name,
                brief,
                provider,
                model,
                effort,
                isolation,
                role
            }))),
        ),
        (
            "swarm_post_message",
            with_idempotency(swarm(fields!(SwarmPost { text, handoff }))),
        ),
        (
            "swarm_read_board",
            swarm(fields!(SwarmRead {
                since_seq,
                limit,
                seq
            })),
        ),
        ("swarm_kill_worker", swarm(fields!(SwarmKill { name }))),
        (
            "delegate_task",
            with_idempotency(fields!(DelegateArgs {
                parent_thread_id,
                title,
                task,
                provider,
                model,
                effort,
                isolation,
                base_ref,
                mode,
                runtime_mode,
                interaction_mode
            })),
        ),
        ("task_status", fields!(TaskArgs { task_id })),
        ("task_cancel", fields!(TaskArgs { task_id })),
        (
            "task_diff",
            fields!(TaskDiffArgs {
                child_thread_id,
                parent_thread_id
            }),
        ),
        (
            "task_merge",
            with_idempotency(fields!(TaskMergeArgs {
                child_thread_id,
                parent_thread_id,
                commit_message,
                cleanup
            })),
        ),
        (
            "thread_list",
            fields!(ListArgs {
                project_id,
                include_archived,
                limit
            }),
        ),
        (
            "thread_read",
            fields!(ReadArgs {
                thread_id,
                limit,
                before_ordinal,
                around_ordinal,
                expected_hash,
                expected_commit,
                max_bytes,
                item_id
            }),
        ),
        (
            "thread_send",
            with_idempotency(fields!(SendArgs {
                thread_id,
                prompt,
                behavior
            })),
        ),
        ("thread_fork", fork),
        ("orch_stats", vec![]),
        (
            "memory_save",
            fields!(MemorySaveInput {
                scope,
                kind,
                key,
                content,
                confidence
            }),
        ),
        (
            "memory_recall",
            fields!(MemoryRecallInput {
                scope,
                query,
                kind,
                limit
            }),
        ),
        ("memory_forget", fields!(MemoryForgetArgs { id })),
        (
            "canvas_put",
            [
                vec!["thread_id"],
                fields!(CanvasPutInput {
                    frame_id,
                    title,
                    mime_type,
                    content,
                    x,
                    y,
                    w,
                    h
                }),
            ]
            .concat(),
        ),
        ("canvas_list", fields!(CanvasListArgs { thread_id })),
        (
            "canvas_delete",
            [vec!["thread_id"], fields!(CanvasDeleteInput { frame_id })].concat(),
        ),
        (
            "compaction_econ",
            fields!(CompactionEconInput {
                prefix,
                replaced,
                summary,
                tail,
                instruction,
                summarizer_reuses_prefix,
                prices,
                remaining_turns
            }),
        ),
    ];
    expected.extend(code_tools::argument_fields());

    let listed = tool_catalog::list(McpToolProfile::Orchestrator);
    assert_eq!(listed.len(), expected.len());
    for (name, fields) in expected {
        assert_schema_keys(listed_schema(&listed, name), fields, name);
    }
    let worker_provider_enum =
        &listed_schema(&listed, "swarm_add_worker")["properties"]["provider"]["enum"];
    assert!(
        worker_provider_enum
            .as_array()
            .unwrap()
            .contains(&json!("antigravity"))
    );
    assert_schema_keys(
        &listed_schema(&listed, "thread_fork")["properties"]["target_model"],
        fields!(ModelSelection {
            provider,
            model,
            effort,
            agent
        }),
        "thread_fork.target_model",
    );
    assert_schema_keys(
        &listed_schema(&listed, "compaction_econ")["properties"]["prices"],
        fields!(Prices {
            input,
            output,
            cache_read,
            cache_write
        }),
        "compaction_econ.prices",
    );
}

#[test]
fn every_tool_schema_closes_object_properties() {
    fn check(schema: &Value, path: &str) {
        if schema["type"] == "object" {
            assert_eq!(schema["additionalProperties"], false, "{path}");
            if let Some(properties) = schema["properties"].as_object() {
                for (key, value) in properties {
                    check(value, &format!("{path}.{key}"));
                }
            }
        }
    }

    for profile in [
        McpToolProfile::Base,
        McpToolProfile::Worker,
        McpToolProfile::Orchestrator,
    ] {
        let listed = tool_catalog::list(profile);
        let shared_names: Vec<&str> = listed
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .filter(|name| profile.allows_tool(name))
            .collect();
        assert_eq!(shared_names, profile.allowed_tools(), "{profile:?}");
        for tool in listed {
            assert!(tool["description"].as_str().is_some_and(|d| !d.is_empty()));
            let schema = &tool["inputSchema"];
            assert_eq!(schema["type"], "object");
            check(schema, tool["name"].as_str().unwrap());
        }
    }
}

#[tokio::test]
async fn unknown_tool_argument_is_rejected_with_valid_keys() {
    let parent = make_thread(
        Uuid::new_v4(),
        RuntimeMode::FullAccess,
        InteractionMode::Default,
    );
    let server = McpServer::new(DefaultUnsupportedBackend(parent.clone()));
    let response = server
        .handle(
            rpc_call("task_status", json!({"taskid": Uuid::new_v4()})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(response["result"]["isError"], true);
    let error = response["result"]["content"][0]["text"].as_str().unwrap();
    assert!(error.contains("taskid"), "{error}");
    assert!(error.contains("task_id"), "{error}");
    assert!(error.contains("valid keys"), "{error}");

    let mistyped_target = server
        .handle(
            rpc_call(
                "thread_send",
                json!({"prompt": "send this", "threadid": Uuid::new_v4()}),
            ),
            Some(parent.id),
        )
        .await
        .unwrap();
    assert_eq!(mistyped_target["result"]["isError"], true);
    let error = mistyped_target["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(error.contains("threadid"), "{error}");
    assert!(error.contains("thread_id"), "{error}");
    assert!(error.contains("valid keys"), "{error}");

    let nested = server
        .handle(
            rpc_call(
                "compaction_econ",
                json!({"prices": {
                    "input": 0.1,
                    "output": 0.1,
                    "cache_read": 0.1,
                    "cache_wirte": 0.1
                }}),
            ),
            None,
        )
        .await
        .unwrap();
    let error = nested["result"]["content"][0]["text"].as_str().unwrap();
    assert!(error.contains("compaction_econ.prices"), "{error}");
    assert!(error.contains("cache_write"), "{error}");
    assert!(error.contains("valid keys"), "{error}");
}

#[tokio::test]
async fn declared_serde_argument_aliases_remain_valid() {
    let parent = make_thread(
        Uuid::new_v4(),
        RuntimeMode::FullAccess,
        InteractionMode::Default,
    );
    let server = McpServer::new(DefaultUnsupportedBackend(parent.clone()));
    for name in ["task_diff", "task_merge"] {
        let response = server
            .handle(
                rpc_call(name, json!({"task_id": Uuid::new_v4()})),
                Some(parent.id),
            )
            .await
            .unwrap();
        let error = response["result"]["content"][0]["text"].as_str().unwrap();
        assert!(error.contains("unsupported"), "{error}");
        assert!(!error.contains("valid keys"), "{error}");
    }
}

fn listed_schema<'a>(tools: &[&'a Value], name: &str) -> &'a Value {
    &tools
        .iter()
        .find(|tool| tool["name"] == name)
        .unwrap_or_else(|| panic!("missing tool schema for {name}"))["inputSchema"]
}

#[tokio::test]
async fn tools_list_registers_task_diff_and_task_merge() {
    let parent = make_thread(
        Uuid::new_v4(),
        RuntimeMode::FullAccess,
        InteractionMode::Default,
    );
    let server = McpServer::new(DefaultUnsupportedBackend(parent));
    let list = server
        .handle(
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}),
            None,
        )
        .await
        .unwrap();
    let tools = list["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["name"] == "task_diff"));
    assert!(tools.iter().any(|t| t["name"] == "task_merge"));
}

#[tokio::test]
async fn default_trait_methods_return_unsupported() {
    let parent = make_thread(
        Uuid::new_v4(),
        RuntimeMode::FullAccess,
        InteractionMode::Default,
    );
    let parent_id = parent.id;
    let server = McpServer::new(DefaultUnsupportedBackend(parent));
    let diff_res = server
        .handle(
            rpc_call("task_diff", json!({"child_thread_id": Uuid::new_v4()})),
            Some(parent_id),
        )
        .await
        .unwrap();
    assert_eq!(diff_res["result"]["isError"], true);
    assert!(
        diff_res["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("unsupported")
    );
    let merge_res = server
        .handle(
            rpc_call("task_merge", json!({"child_thread_id": Uuid::new_v4()})),
            Some(parent_id),
        )
        .await
        .unwrap();
    assert_eq!(merge_res["result"]["isError"], true);
    assert!(
        merge_res["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("unsupported")
    );

    for (tool, args) in [
        ("memory_save", json!({"key": "k", "content": "v"})),
        ("memory_recall", json!({})),
        ("memory_forget", json!({"id": parent_id})),
        (
            "canvas_put",
            json!({"frame_id": "f", "title": "F", "content": "v"}),
        ),
        ("canvas_list", json!({})),
        ("canvas_delete", json!({"frame_id": "f"})),
    ] {
        let response = server
            .handle(rpc_call(tool, args), Some(parent_id))
            .await
            .unwrap();
        assert_eq!(response["result"]["isError"], true);
        assert_eq!(
            response["result"]["content"][0]["text"],
            format!("internal error: {tool} not configured")
        );
    }
}

#[tokio::test]
async fn task_diff_and_task_merge_enforce_permissions_and_dispatch() {
    let project = Uuid::new_v4();
    let other_project = Uuid::new_v4();
    let parent = make_thread(
        project,
        RuntimeMode::AutoAcceptEdits,
        InteractionMode::Default,
    );
    let mut child = make_thread(
        project,
        RuntimeMode::AutoAcceptEdits,
        InteractionMode::Default,
    );
    child.parent_thread_id = Some(parent.id);
    let privileged_child = make_thread(project, RuntimeMode::FullAccess, InteractionMode::Default);
    let foreign_child = make_thread(
        other_project,
        RuntimeMode::ApprovalRequired,
        InteractionMode::Default,
    );
    let plan_parent = make_thread(project, RuntimeMode::FullAccess, InteractionMode::Plan);

    let backend = StubBackend::new(
        vec![
            parent.clone(),
            child.clone(),
            privileged_child.clone(),
            foreign_child.clone(),
            plan_parent.clone(),
        ],
        true,
    );
    let recorded = backend.last_merge.clone();
    let server = McpServer::new(backend);

    // Happy path: scoped task_diff and task_merge.
    let diff_req = rpc_call("task_diff", json!({"child_thread_id": child.id}));
    let diff_res = server
        .handle_scoped_bytes(diff_req.to_string().as_bytes(), &parent)
        .await
        .unwrap();
    assert_ne!(diff_res["result"]["isError"], true);
    let diff_payload: Value =
        serde_json::from_str(diff_res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(diff_payload["total_additions"], 3);

    let merge_req = rpc_call(
        "task_merge",
        json!({"child_thread_id": child.id, "commit_message": "merge child", "cleanup": true}),
    );
    let merge_res = server
        .handle_scoped_bytes(merge_req.to_string().as_bytes(), &parent)
        .await
        .unwrap();
    assert_ne!(merge_res["result"]["isError"], true);
    let merge_payload: TaskMergeResult =
        serde_json::from_str(merge_res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(merge_payload.merged);
    assert!(merge_payload.cleaned_up);
    assert_eq!(
        *recorded.lock().unwrap(),
        Some(RecordedMerge {
            caller_id: parent.id,
            child_thread_id: child.id,
            commit_message: Some("merge child".into()),
            cleanup: true,
        })
    );

    // Plan caller cannot call task_merge (both scoped and unscoped).
    let plan_req = rpc_call("task_merge", json!({"child_thread_id": child.id}));
    let plan_scoped = server
        .handle_scoped_bytes(plan_req.to_string().as_bytes(), &plan_parent)
        .await
        .unwrap();
    assert_eq!(plan_scoped["result"]["isError"], true);
    assert!(
        plan_scoped["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("plan")
    );
    let plan_unscoped = server.handle(plan_req, Some(plan_parent.id)).await.unwrap();
    assert_eq!(plan_unscoped["result"]["isError"], true);

    // Caller cannot merge a higher-privilege target thread.
    let esc_req = rpc_call(
        "task_merge",
        json!({"child_thread_id": privileged_child.id}),
    );
    let esc_res = server
        .handle_scoped_bytes(esc_req.to_string().as_bytes(), &parent)
        .await
        .unwrap();
    assert_eq!(esc_res["result"]["isError"], true);
    assert!(
        esc_res["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("permissions")
    );

    // Caller cannot inspect or merge a thread in another project.
    let foreign_req = rpc_call("task_diff", json!({"child_thread_id": foreign_child.id}));
    let foreign_res = server
        .handle_scoped_bytes(foreign_req.to_string().as_bytes(), &parent)
        .await
        .unwrap();
    assert_eq!(foreign_res["result"]["isError"], true);

    // Scoped caller cannot spoof another parent_thread_id.
    let spoof_req = rpc_call(
        "task_merge",
        json!({"child_thread_id": child.id, "parent_thread_id": plan_parent.id}),
    );
    let spoof_res = server
        .handle_scoped_bytes(spoof_req.to_string().as_bytes(), &parent)
        .await
        .unwrap();
    assert_eq!(spoof_res["result"]["isError"], true);
}

struct WorkerProfileBackend {
    base_id: Uuid,
    worker_id: Uuid,
}

#[async_trait]
impl OrchestratorBackend for WorkerProfileBackend {
    async fn tool_profile(&self, thread_id: Uuid) -> McpToolProfile {
        if thread_id == self.base_id {
            McpToolProfile::Base
        } else if thread_id == self.worker_id {
            McpToolProfile::Worker
        } else {
            McpToolProfile::Orchestrator
        }
    }
    async fn get_thread(&self, _id: Uuid) -> CoreResult<Thread> {
        Err(CoreError::NotFound("thread".into()))
    }
    async fn capabilities(&self) -> CoreResult<Capabilities> {
        Ok(Capabilities {
            providers: Vec::new(),
            model_tiers: Vec::new(),
            routing_hints: default_routing_hints(),
        })
    }
    async fn delegate(
        &self,
        _spec: DelegationSpec,
        _mode: DelegateMode,
    ) -> CoreResult<DelegatedTask> {
        Err(CoreError::InvalidArgument("stub".into()))
    }
    async fn task_status(&self, _task_id: Uuid) -> CoreResult<DelegatedTask> {
        Err(CoreError::InvalidArgument("stub".into()))
    }
    async fn task_cancel(&self, _task_id: Uuid) -> CoreResult<DelegatedTask> {
        Err(CoreError::InvalidArgument("stub".into()))
    }
    async fn thread_list(
        &self,
        _project_id: Option<Uuid>,
        _include_archived: bool,
        _limit: usize,
    ) -> CoreResult<Vec<Thread>> {
        Ok(Vec::new())
    }
    async fn thread_read(
        &self,
        _thread_id: Uuid,
        _options: ThreadReadOptions,
    ) -> CoreResult<ThreadRead> {
        Err(CoreError::NotFound("thread".into()))
    }
    async fn thread_send(
        &self,
        _thread_id: Uuid,
        _prompt: String,
        _behavior: Option<FollowUpBehavior>,
    ) -> CoreResult<Uuid> {
        Err(CoreError::InvalidArgument("stub".into()))
    }
    async fn thread_fork(&self, _thread_id: Uuid, _options: ForkOptions) -> CoreResult<Thread> {
        Err(CoreError::InvalidArgument("stub".into()))
    }
    async fn orch_stats(&self) -> CoreResult<Vec<OrchModelStat>> {
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn worker_tool_profile_narrows_tools_list_and_blocks_disallowed_calls() {
    let base_id = Uuid::new_v4();
    let worker_id = Uuid::new_v4();
    let orchestrator_id = Uuid::new_v4();
    let server = McpServer::new(WorkerProfileBackend { base_id, worker_id });
    let expected_base_tools = ["code_index", "code_slice", "code_grep", "code_diff"];
    let expected_worker_tools = [
        "swarm_status",
        "swarm_post_message",
        "swarm_read_board",
        "code_index",
        "code_slice",
        "code_grep",
        "code_diff",
        "code_edit",
        "memory_save",
        "memory_recall",
        "memory_forget",
        "canvas_put",
        "canvas_list",
        "canvas_delete",
    ];
    let list_req = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});

    let orch_res = server
        .handle(list_req.clone(), Some(orchestrator_id))
        .await
        .unwrap();
    let orch_len = orch_res["result"]["tools"].as_array().unwrap().len();
    assert_eq!(orch_len, 29);

    let base_res = server
        .handle(list_req.clone(), Some(base_id))
        .await
        .unwrap();
    let base_tools = base_res["result"]["tools"].as_array().unwrap();
    assert_eq!(base_tools.len(), expected_base_tools.len());
    let base_names: Vec<&str> = base_tools
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(base_names, expected_base_tools);

    for forbidden in [
        "swarm_status",
        "swarm_add_worker",
        "delegate_task",
        "thread_list",
        "thread_read",
        "pause_all",
        "compaction_econ",
    ] {
        let res = server
            .handle(rpc_call(forbidden, json!({})), Some(base_id))
            .await
            .unwrap();
        assert_eq!(res["result"]["isError"], true);
        let msg = res["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            msg.contains("not available in base profile"),
            "unexpected error for {forbidden}: {msg}"
        );
    }

    let worker_res = server.handle(list_req, Some(worker_id)).await.unwrap();
    let worker_tools = worker_res["result"]["tools"].as_array().unwrap();
    assert_eq!(worker_tools.len(), expected_worker_tools.len());
    let names: Vec<&str> = worker_tools
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(names, expected_worker_tools);
    assert!(!names.contains(&"compaction_econ"));

    for forbidden in [
        "compaction_econ",
        "swarm_add_worker",
        "pause_all",
        "delegate_task",
    ] {
        let res = server
            .handle(rpc_call(forbidden, json!({})), Some(worker_id))
            .await
            .unwrap();
        assert_eq!(res["result"]["isError"], true);
        assert!(
            res["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("not available in worker profile")
        );
    }
}

#[test]
fn default_routing_hints_cover_all_core_roles_and_roundtrip() {
    let hints = default_routing_hints();
    assert_eq!(hints.len(), 4);
    assert_eq!(hints[0].task_type, "explore/read");
    assert_eq!(hints[1].recommended_provider, "t3d gemini");
    assert_eq!(hints[3].recommended_provider, "muse-handoff");

    let caps = Capabilities {
        providers: vec![],
        model_tiers: vec![],
        routing_hints: hints.clone(),
    };
    let mut val = serde_json::to_value(&caps).unwrap();
    val.as_object_mut().unwrap().remove("routing_hints");
    let decoded: Capabilities = serde_json::from_value(val).unwrap();
    assert!(decoded.routing_hints.is_empty());
}

#[tokio::test]
async fn code_edit_applies_exact_and_recovered_edits_with_hash_precondition() {
    let root = tempfile::tempdir().unwrap();
    let mut caller = make_thread(
        Uuid::new_v4(),
        RuntimeMode::FullAccess,
        InteractionMode::Default,
    );
    caller.worktree_path = Some(root.path().to_path_buf());
    let id = caller.id;
    let server = McpServer::new(StubBackend::new(vec![caller], false));
    let path = root.path().join("source.txt");

    for (source, search, replace, stage, expected) in [
        (
            "before\nold\nafter",
            "old",
            "new",
            "exact",
            "before\nnew\nafter",
        ),
        (
            "let x = “a”;  \r\n",
            "let x = \"a\";",
            "changed",
            "normalized_whitespace_and_quotes",
            "changed\r\n",
        ),
        (
            "    if ready {\n        run();\n    }",
            "if ready {\n    run();\n}",
            "if ready {\n    stop();\n}",
            "indent_shifted",
            "    if ready {\n        stop();\n    }",
        ),
    ] {
        std::fs::write(&path, source).unwrap();
        let reply = server
            .handle(
                rpc_call(
                    "code_edit",
                    json!({
                        "path": "source.txt", "search": search, "replace": replace,
                    }),
                ),
                Some(id),
            )
            .await
            .unwrap();
        assert_ne!(reply["result"]["isError"], true, "{reply}");
        let applied: Value =
            serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(applied["stage"], stage);
        assert_eq!(applied["replaced_count"], 1);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        assert_eq!(applied["new_blake3"].as_str().unwrap().len(), 64);

        let stale = server
            .call(
                "code_edit",
                json!({
                    "path": "source.txt", "search": expected, "replace": "unwanted",
                    "expected_blake3": "0".repeat(64),
                }),
                CallContext {
                    thread_id: Some(id),
                    caller: None,
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(stale, CoreError::Conflict(_)), "{stale}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);

        server
            .call(
                "code_edit",
                json!({
                    "path": "source.txt", "search": expected, "replace": "verified",
                    "expected_blake3": applied["new_blake3"],
                }),
                CallContext {
                    thread_id: Some(id),
                    caller: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "verified");
    }

    std::fs::write(&path, "same\nsame\n").unwrap();
    let context = CallContext {
        thread_id: Some(id),
        caller: None,
    };
    let result = server
        .call(
            "code_edit",
            json!({
                "path": "source.txt", "search": "same", "replace": "new", "allow_multiple": true,
            }),
            context,
        )
        .await
        .unwrap();
    assert_eq!(result["replaced_count"], 2);
    assert_eq!(std::fs::read_to_string(path).unwrap(), "new\nnew\n");
}

#[tokio::test]
async fn code_edit_rejects_plan_base_and_paths_outside_the_workspace() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let inside_file = root.path().join("inside.txt");
    let outside_file = outside.path().join("outside.txt");
    std::fs::write(&inside_file, "old").unwrap();
    std::fs::write(&outside_file, "old").unwrap();
    let mut caller = make_thread(
        Uuid::new_v4(),
        RuntimeMode::FullAccess,
        InteractionMode::Default,
    );
    caller.worktree_path = Some(root.path().to_path_buf());
    let mut plan_run = caller.clone();
    plan_run.interaction_mode = InteractionMode::Plan;
    let server = McpServer::new(StubBackend::new(vec![caller.clone()], false));
    let context = CallContext {
        thread_id: Some(caller.id),
        caller: Some(&caller),
    };
    let edit_args =
        |path: &std::path::Path| json!({"path": path, "search": "old", "replace": "new"});

    let args = edit_args(&inside_file);
    let request = rpc_call("code_edit", args.clone()).to_string();
    let response = server
        .handle_scoped_bytes(request.as_bytes(), &plan_run)
        .await
        .unwrap();
    assert_eq!(response["result"]["isError"], true);
    assert!(
        response["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("invalid argument")
    );

    let mut shared_reviewer = caller.clone();
    shared_reviewer.relationship = Some("swarm-worker".into());
    shared_reviewer.worktree_path = None;
    let result = server
        .call(
            "code_edit",
            args.clone(),
            CallContext {
                thread_id: Some(caller.id),
                caller: Some(&shared_reviewer),
            },
        )
        .await;
    assert!(matches!(result, Err(CoreError::InvalidArgument(_))));

    let base = McpServer::new(WorkerProfileBackend {
        base_id: caller.id,
        worker_id: Uuid::new_v4(),
    });
    assert!(matches!(
        base.call("code_edit", args, context).await,
        Err(CoreError::InvalidArgument(_))
    ));
    assert!(matches!(
        server
            .call(
                "code_edit",
                edit_args(&inside_file),
                CallContext {
                    thread_id: None,
                    caller: None
                }
            )
            .await,
        Err(CoreError::InvalidArgument(_))
    ));

    let mut outside_paths = vec![
        outside_file.clone(),
        std::path::Path::new("..")
            .join(outside.path().file_name().unwrap())
            .join("outside.txt"),
    ];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside_file, root.path().join("escape")).unwrap();
        outside_paths.push("escape".into());
    }
    for path in outside_paths {
        let result = server.call("code_edit", edit_args(&path), context).await;
        assert!(
            matches!(result, Err(CoreError::InvalidArgument(_))),
            "{result:?}"
        );
    }
    assert_eq!(std::fs::read_to_string(inside_file).unwrap(), "old");
    assert_eq!(std::fs::read_to_string(outside_file).unwrap(), "old");
}

#[tokio::test]
async fn code_edit_reports_the_closest_match_without_writing() {
    let root = tempfile::tempdir().unwrap();
    let mut caller = make_thread(
        Uuid::new_v4(),
        RuntimeMode::FullAccess,
        InteractionMode::Default,
    );
    caller.worktree_path = Some(root.path().to_path_buf());
    let id = caller.id;
    let server = McpServer::new(StubBackend::new(vec![caller], false));
    let path = root.path().join("source.txt");
    let source = "before\nlet count = 10;\nafter\n";
    std::fs::write(&path, source).unwrap();
    let result = server
        .call(
            "code_edit",
            json!({
                "path": "source.txt", "search": "let count = 11;", "replace": "changed",
            }),
            CallContext {
                thread_id: Some(id),
                caller: None,
            },
        )
        .await;
    match result {
        Err(CoreError::NotFound(message)) => {
            assert!(message.contains("lines 2–2"), "{message}");
            assert!(message.contains("let count = 10;"), "{message}");
        }
        other => panic!("expected closest match diagnostic, got {other:?}"),
    }
    assert_eq!(std::fs::read_to_string(path).unwrap(), source);
}

#[tokio::test]
async fn memory_and_canvas_tools_forward_typed_inputs_and_return_backend_results() {
    let caller = make_thread(
        Uuid::new_v4(),
        RuntimeMode::FullAccess,
        InteractionMode::Default,
    );
    let id = caller.id;
    let server = McpServer::new(StubBackend::new(vec![caller], false));

    let request = |tool, args| server.handle(rpc_call(tool, args), Some(id));
    let payload = |reply: Option<Value>| {
        let reply = reply.unwrap();
        assert_ne!(reply["result"]["isError"], true, "{reply}");
        serde_json::from_str::<Value>(reply["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap()
    };
    let saved = payload(request("memory_save", json!({
        "scope": "project", "kind": "daily", "key": "todo", "content": "Review", "confidence": 0.75,
    })).await);
    assert_eq!(saved["id"], json!(id));
    assert_eq!(saved["scope"], "project");
    assert_eq!(saved["kind"], "daily");
    assert_eq!(saved["mem_key"], "todo");
    assert_eq!(saved["content"], "Review");
    assert_eq!(saved["confidence"], 0.75);
    let recalled = payload(
        request(
            "memory_recall",
            json!({
                "scope": "project", "query": "Review", "kind": "core", "limit": 3,
            }),
        )
        .await,
    );
    assert_eq!(recalled[0]["entry"]["scope"], "project");
    assert_eq!(recalled[0]["entry"]["kind"], "core");
    assert_eq!(recalled[0]["entry"]["content"], "Review");
    assert_eq!(recalled[0]["score"], 3.0);
    assert_eq!(
        payload(request("memory_forget", json!({"id": id})).await),
        true
    );

    let frame = payload(request("canvas_put", json!({
        "frame_id": "diagram", "title": "Design", "mime_type": "text/plain", "content": "draft",
        "x": -2.5, "y": 3.0, "w": 120.0, "h": 50.0, "thread_id": id,
    })).await);
    assert_eq!(frame["thread_id"], json!(id));
    assert_eq!(frame["frame_id"], "diagram");
    assert_eq!(frame["title"], "Design");
    assert_eq!(frame["mime_type"], "text/plain");
    assert_eq!(frame["blob_hash"], "draft");
    assert_eq!(frame["x"], -2.5);
    assert_eq!(frame["y"], 3.0);
    assert_eq!(frame["w"], 120.0);
    assert_eq!(frame["h"], 50.0);
    let frames = payload(request("canvas_list", json!({})).await);
    assert_eq!(frames[0]["thread_id"], json!(id));
    assert_eq!(frames[0]["frame_id"], "listed");
    assert_eq!(
        payload(request("canvas_delete", json!({"frame_id": "diagram"})).await),
        true
    );

    let mismatch = request("canvas_list", json!({"thread_id": Uuid::new_v4()}))
        .await
        .unwrap();
    assert_eq!(mismatch["result"]["isError"], true);
    assert!(
        mismatch["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("caller's thread")
    );
}
