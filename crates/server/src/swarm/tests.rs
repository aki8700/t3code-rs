use super::{
    MAX_MESSAGE_BYTES, MAX_WAKE_DEPTH, SwarmPromptOptions, SwarmTurn, assemble_turn_prompt,
    board::worker_model,
    can_omit_mcp_fallback, mentions_in,
    prompt::append_live_members,
    resumed_roster_text, swarm_roster_hash, validate_text,
    wake::{
        WakeDelivery, coalesced_wake_depth, mentioned_members, next_wake_depth, silent_end_text,
        silent_end_text_with_context, skip_contiguous_running_range, stricter_mode_ceiling,
    },
};
use chrono::{DateTime, Utc};
use t3_core::*;
use t3_mcp::OrchestratorBackend;
use t3_store::SwarmWakeDeliveryRow;
use uuid::Uuid;

#[test]
fn failed_wake_redelivery_intersects_both_mode_ceilings() {
    assert_eq!(
        stricter_mode_ceiling(
            Some((RuntimeMode::ApprovalRequired, InteractionMode::Plan)),
            Some((RuntimeMode::FullAccess, InteractionMode::Default)),
        ),
        Some((RuntimeMode::ApprovalRequired, InteractionMode::Plan)),
    );
}

#[test]
fn coalesced_wake_keeps_deepest_post_depth() {
    assert_eq!(coalesced_wake_depth(2, 8), 8);
    assert_eq!(coalesced_wake_depth(8, 2), 8);
}

#[test]
fn unknown_provider_without_model_returns_error_without_panicking() {
    let default = ModelSelection::default();
    let provider = ProviderId::Unknown("future-provider".into());
    let result = std::panic::catch_unwind(|| {
        worker_model(&default, Some(provider), None, None, "worker", "check")
    });
    assert!(result.is_ok());
    assert!(result.unwrap().is_err());
}

#[test]
fn worker_effort_prioritizes_explicit_user_value_over_role_defaults() {
    let parent = ModelSelection {
        provider: ProviderId::Codex,
        model: "gpt-6-luna".into(),
        effort: Some("high".into()),
        agent: None,
    };
    let explicit = worker_model(
        &parent,
        None,
        None,
        Some("xhigh".into()),
        "reviewer",
        "Review the diff",
    )
    .unwrap();
    assert_eq!(explicit.effort.as_deref(), Some("xhigh"));

    let reviewer = worker_model(&parent, None, None, None, "reviewer", "Review the diff").unwrap();
    assert_eq!(reviewer.effort.as_deref(), Some("low"));

    let coder = worker_model(
        &parent,
        None,
        None,
        None,
        "coder",
        "Implement the parser fix",
    )
    .unwrap();
    assert_eq!(coder.effort.as_deref(), Some("medium"));

    let desktop_coder = worker_model(
        &parent,
        Some(ProviderId::GeminiApp),
        None,
        None,
        "coder",
        "Implement the parser fix",
    )
    .unwrap();
    assert_eq!(desktop_coder.effort.as_deref(), Some("standard"));

    let mock_worker = worker_model(
        &parent,
        Some(ProviderId::Mock),
        None,
        None,
        "coder",
        "Run test",
    )
    .unwrap();
    assert_eq!(mock_worker.effort, None);
}

#[test]
fn budget_stop_notice_reports_reason_and_continuation_without_waking_worker() {
    let worker = member("coder", SwarmRole::Worker, SwarmMemberState::Working);
    let text = silent_end_text(
        &worker,
        RunStatus::Failed,
        Some(
            "turn budget exceeded: 30 tool calls reached hard limit of 30 (worktree changes preserved; resume with a narrower brief or raise T3_WORKER_HARD_TOOL_BUDGET)",
        ),
    );
    assert_eq!(mentions_in(&text), vec!["coordinator".to_owned()]);
    assert!(text.contains("turn budget exceeded"), "{text}");
    assert!(text.contains("Worktree changes are preserved"), "{text}");
    assert!(text.contains("T3_WORKER_HARD_*_BUDGET"), "{text}");
    assert!(!text.contains("@coder"), "{text}");
    validate_text(&text).unwrap();
}

#[test]
fn a_later_running_batch_does_not_skip_an_earlier_unacked_batch() {
    assert_eq!(skip_contiguous_running_range(0, (8, 16)), 0);
    assert_eq!(skip_contiguous_running_range(8, (8, 16)), 16);
}

#[test]
fn codex_worker_budget_is_in_first_and_resumed_prompts() {
    let board_id = Uuid::new_v4();
    let coordinator = member(
        "coordinator",
        SwarmRole::Coordinator,
        SwarmMemberState::Working,
    );
    let worker = member("coder", SwarmRole::Worker, SwarmMemberState::Working);
    let reviewer = member("auditor", SwarmRole::Reviewer, SwarmMemberState::Working);
    let board = SwarmBoardSnapshot {
        board_id,
        coordinator_thread_id: coordinator.thread_id,
        title: "budget".into(),
        members: vec![coordinator.clone(), worker.clone(), reviewer.clone()],
        messages: Vec::new(),
        head_seq: 0,
    };
    for (thread_id, provider, has_budget) in [
        (worker.thread_id, ProviderId::Codex, true),
        (reviewer.thread_id, ProviderId::OpenCode, true),
        (worker.thread_id, ProviderId::Antigravity, true),
        (coordinator.thread_id, ProviderId::Codex, false),
        (worker.thread_id, ProviderId::GeminiApp, false),
        (worker.thread_id, ProviderId::Mock, false),
    ] {
        for resumed in [false, true] {
            for (hard_tools, hard_wall, override_budget) in [(30, 1200, false), (42, 1500, true)] {
                let (_, sections) = SwarmTurn::prepare_sections_with_lookup(
                    &board,
                    thread_id,
                    provider.clone(),
                    resumed,
                    SwarmPromptOptions {
                        omit_mcp_fallback: true,
                        omit_resumed_roster: true,
                    },
                    |key| match key {
                        "T3_WORKER_HARD_TOOL_BUDGET" if override_budget => {
                            Some(hard_tools.to_string())
                        }
                        "T3_WORKER_HARD_WALL_SECS" if override_budget => {
                            Some(hard_wall.to_string())
                        }
                        _ => None,
                    },
                )
                .unwrap();
                let prompt = assemble_turn_prompt(None, Some(&sections), None, "brief", false);
                assert_eq!(prompt.contains("Turn budget"), has_budget, "{prompt}");
                if has_budget {
                    assert!(
                        prompt.contains(&format!("{hard_tools} tool calls or {hard_wall} seconds")),
                        "{prompt}"
                    );
                    assert!(
                        prompt.contains("resets each turn")
                            && prompt.contains("post partial progress"),
                        "{prompt}"
                    );
                    assert!(
                        !sections
                            .static_prefix
                            .as_deref()
                            .unwrap_or("")
                            .contains("Turn budget")
                    );
                }
            }
        }
    }
}

#[test]
fn preserves_user_prompt_prefix_and_uses_stable_board_marker() {
    let board_id = Uuid::new_v4();
    let thread_id = Uuid::new_v4();
    let board = SwarmBoardSnapshot {
        board_id,
        coordinator_thread_id: thread_id,
        title: "test".into(),
        members: vec![SwarmMember {
            board_id,
            name: "coordinator".into(),
            thread_id,
            provider: ProviderId::Codex,
            model: "test".into(),
            effort: None,
            state: SwarmMemberState::Working,
            role: SwarmRole::Coordinator,
            last_read_seq: 0,
            created_at: Utc::now(),
        }],
        messages: Vec::new(),
        head_seq: 0,
    };
    let mut prompt = "cached user prompt".to_owned();
    let turn =
        SwarmTurn::prepare(&board, thread_id, ProviderId::Codex, false, &mut prompt).unwrap();
    let marker = format!("T3_SWARM_ACTION {board_id}");
    assert!(prompt.starts_with(&format!("Swarm board {board_id}.\n")));
    assert!(prompt.contains("You are coordinator.\ncached user prompt"));
    assert!(prompt.contains(&marker));
    assert_eq!(
        turn.actions(&format!(
            "{marker} {{\"tool\":\"swarm_post_message\",\"text\":\"done\"}}"
        ))
        .len(),
        1
    );
    let mut next_prompt = "another prompt".to_owned();
    let next_turn =
        SwarmTurn::prepare(&board, thread_id, ProviderId::Codex, true, &mut next_prompt).unwrap();
    assert_eq!(turn.marker, next_turn.marker);
    assert!(
        next_prompt.len() < 250,
        "resumed prompt should stay compact: {next_prompt}"
    );
    assert!(next_prompt.contains(&format!("Swarm board {board_id} (coordinator).\n")));
    assert!(next_prompt.contains("Members: 0 workers are waiting."));
    assert!(!next_prompt.contains("When swarm MCP is unavailable"));
    assert_eq!(
        next_turn
            .actions(&format!(
                "{marker} {{\"tool\":\"swarm_post_message\",\"text\":\"done\"}}"
            ))
            .len(),
        1
    );
}

#[test]
fn resumed_roster_shrinks_repeated_waiting_members_and_keeps_changed_targets() {
    let mut coordinator = member(
        "coordinator",
        SwarmRole::Coordinator,
        SwarmMemberState::Working,
    );
    coordinator.thread_id = Uuid::from_u128(1);
    let workers = (0..18)
        .map(|i| {
            let mut worker = member(
                &format!("worker-{i:02}"),
                SwarmRole::Worker,
                SwarmMemberState::Waiting,
            );
            worker.thread_id = Uuid::from_u128(i + 2);
            worker
        })
        .collect::<Vec<_>>();
    let mut board = SwarmBoardSnapshot {
        board_id: Uuid::from_u128(100),
        coordinator_thread_id: coordinator.thread_id,
        title: "fixed fixture".into(),
        members: std::iter::once(coordinator.clone())
            .chain(workers.clone())
            .collect(),
        messages: Vec::new(),
        head_seq: 0,
    };
    let fixture_bytes = |board: &SwarmBoardSnapshot| {
        let mut before = 0;
        let mut after = 0;
        for _ in 0..10 {
            let mut original = String::from("same resumed request");
            original.push('\n');
            append_live_members(&mut original, board);
            before += original.len();

            let mut resumed = String::from("same resumed request");
            SwarmTurn::prepare(
                board,
                board.coordinator_thread_id,
                ProviderId::Codex,
                true,
                &mut resumed,
            )
            .unwrap();
            after += resumed.len();
        }
        (before, after)
    };

    let (unchanged_before, unchanged_after) = fixture_bytes(&board);
    eprintln!(
        "T3-73 unchanged fixture: 10 turns, before={unchanged_before} bytes, after={unchanged_after} bytes"
    );
    assert!(unchanged_after < unchanged_before);
    let mut compact = String::from("same resumed request");
    SwarmTurn::prepare(
        &board,
        board.coordinator_thread_id,
        ProviderId::Codex,
        true,
        &mut compact,
    )
    .unwrap();
    assert!(compact.contains("18 workers are waiting"), "{compact}");
    assert!(!compact.contains("worker-00"), "{compact}");

    board.members[8].state = SwarmMemberState::Working;
    let (changed_before, changed_after) = fixture_bytes(&board);
    eprintln!(
        "T3-73 one changed member fixture: 10 turns, before={changed_before} bytes, after={changed_after} bytes"
    );
    assert!(changed_after < changed_before);
    let mut compact = String::from("same resumed request");
    SwarmTurn::prepare(
        &board,
        board.coordinator_thread_id,
        ProviderId::Codex,
        true,
        &mut compact,
    )
    .unwrap();
    assert!(compact.contains("worker-07 (working)"), "{compact}");
    assert!(
        compact.contains("17 other workers are waiting"),
        "{compact}"
    );
    let targets = mentioned_members(&board, "coordinator", &["worker-07".into()]);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].name, "worker-07");
    assert_eq!(
        board.members.len(),
        19,
        "the full status board remains intact"
    );
}

#[test]
fn prompts_state_the_brief_and_report_contract() {
    let coordinator = member(
        "coordinator",
        SwarmRole::Coordinator,
        SwarmMemberState::Working,
    );
    let worker = member("coder", SwarmRole::Worker, SwarmMemberState::Working);
    let board = SwarmBoardSnapshot {
        board_id: Uuid::nil(),
        coordinator_thread_id: coordinator.thread_id,
        title: "test".into(),
        members: vec![coordinator.clone(), worker.clone()],
        messages: Vec::new(),
        head_seq: 0,
    };
    let prompt_for = |thread_id| {
        let mut prompt = String::new();
        SwarmTurn::prepare(&board, thread_id, ProviderId::Codex, false, &mut prompt).unwrap();
        prompt
    };
    let lead = prompt_for(coordinator.thread_id);
    for field in [
        "objective",
        "output",
        "boundaries",
        "effort budget",
        "stop condition",
    ] {
        assert!(lead.contains(field), "missing {field}: {lead}");
    }
    let report = prompt_for(worker.thread_id);
    for field in ["result:", "verified:", "blockers:", "files:"] {
        assert!(report.contains(field), "missing {field}: {report}");
    }
    assert!(report.contains("one post"), "{report}");
    assert!(report.contains(&MAX_MESSAGE_BYTES.to_string()), "{report}");
    // Briefs and posts share the limit, and Japanese text reaches it at a third of the count.
    for prompt in [&lead, &report] {
        assert!(prompt.contains("4096 bytes"), "{prompt}");
        assert!(prompt.contains("1300 Japanese characters"), "{prompt}");
    }
}

#[test]
fn reviewer_prompt_includes_structured_review_contract() {
    let coordinator = member(
        "coordinator",
        SwarmRole::Coordinator,
        SwarmMemberState::Working,
    );
    let reviewer = member("auditor", SwarmRole::Reviewer, SwarmMemberState::Working);
    let board = SwarmBoardSnapshot {
        board_id: Uuid::nil(),
        coordinator_thread_id: coordinator.thread_id,
        title: "review-test".into(),
        members: vec![coordinator, reviewer.clone()],
        messages: Vec::new(),
        head_seq: 0,
    };
    let mut prompt = "Inspect PR diff".to_owned();
    SwarmTurn::prepare(
        &board,
        reviewer.thread_id,
        ProviderId::Codex,
        false,
        &mut prompt,
    )
    .unwrap();
    for needle in [
        "read-only Reviewer",
        "@coordinator [review]",
        "verdict: pass|fail|uncertain",
        "blocking:",
        "non_blocking:",
        "evidence:",
        "next_step: accept|revise|human_review",
    ] {
        assert!(prompt.contains(needle), "missing {needle}: {prompt}");
    }
}

#[test]
fn killed_history_does_not_change_live_only_prompt() {
    let board_id = Uuid::new_v4();
    let coordinator_id = Uuid::new_v4();
    let mut live = member(
        "coordinator",
        SwarmRole::Coordinator,
        SwarmMemberState::Working,
    );
    live.thread_id = coordinator_id;
    let reviewer = member("reviewer", SwarmRole::Worker, SwarmMemberState::Working);
    let old_history = (0..64)
        .map(|i| {
            member(
                &format!("old{i}"),
                SwarmRole::Worker,
                SwarmMemberState::Killed,
            )
        })
        .collect::<Vec<_>>();
    let short_board = SwarmBoardSnapshot {
        board_id,
        coordinator_thread_id: coordinator_id,
        title: "long lived board".into(),
        members: vec![live.clone(), reviewer.clone()],
        messages: vec![message(1, "old0", Utc::now())],
        head_seq: 1,
    };
    let mut long_board = short_board.clone();
    long_board.members.extend(old_history);
    long_board
        .messages
        .extend((2..102).map(|seq| message(seq, "old0", Utc::now())));
    long_board.head_seq = 101;

    let mut short_prompt = "same user request".to_owned();
    let mut long_prompt = short_prompt.clone();
    SwarmTurn::prepare(
        &short_board,
        coordinator_id,
        ProviderId::Codex,
        false,
        &mut short_prompt,
    )
    .unwrap();
    SwarmTurn::prepare(
        &long_board,
        coordinator_id,
        ProviderId::Codex,
        false,
        &mut long_prompt,
    )
    .unwrap();

    assert_eq!(short_prompt.as_bytes(), long_prompt.as_bytes());
    assert!(long_prompt.contains("coordinator (working), reviewer (working)"));
    assert!(!long_prompt.contains("old0 (killed)"));
    // The explicit status board remains complete even though prompt roster context is live-only.
    assert_eq!(long_board.members.len(), 66);
    assert_eq!(long_board.messages.len(), 101);
    assert_eq!(long_board.head_seq, 101);
}

fn member(name: &str, role: SwarmRole, state: SwarmMemberState) -> SwarmMember {
    SwarmMember {
        board_id: Uuid::nil(),
        name: name.into(),
        thread_id: Uuid::new_v4(),
        provider: ProviderId::Codex,
        model: "test".into(),
        effort: None,
        state,
        role,
        last_read_seq: 0,
        created_at: Utc::now(),
    }
}

fn message(seq: i64, sender: &str, created_at: DateTime<Utc>) -> SwarmMessage {
    SwarmMessage {
        seq,
        board_id: Uuid::nil(),
        sender: sender.into(),
        text: "post".into(),
        mentions: Vec::new(),
        created_at,
    }
}

#[test]
fn automated_wakes_increment_depth() {
    assert_eq!(next_wake_depth(7), 8);
}

#[test]
fn coordinator_worker_ping_pong_reaches_the_wake_depth_limit() {
    let mut depth = 0;
    for _ in 0..MAX_WAKE_DEPTH {
        depth = next_wake_depth(depth);
    }
    assert_eq!(depth, MAX_WAKE_DEPTH);
    assert!(depth >= MAX_WAKE_DEPTH);
}

#[test]
fn independent_worker_reports_share_their_coordinator_turn_depth() {
    let reports = (0..12).map(|_| next_wake_depth(1)).collect::<Vec<_>>();
    assert_eq!(reports, vec![2; 12]);
}

#[test]
fn silent_end_notice_does_not_mention_the_ended_worker() {
    let member = member("coder", SwarmRole::Worker, SwarmMemberState::Working);
    let text = silent_end_text(&member, RunStatus::Failed, Some("boom @coder"));
    assert_eq!(
        text,
        "provider_error: provider=codex model=test reset_at=unknown; re-run on another provider. boom (at)coder\n@coordinator [system] worker coder ended (Failed) without posting"
    );
    assert_eq!(mentions_in(&text), vec!["coordinator".to_owned()]);
    assert_eq!(
        silent_end_text(&member, RunStatus::Completed, None),
        "@coordinator [system] worker coder ended (Completed) without posting"
    );
    assert!(
        validate_text(&silent_end_text(
            &member,
            RunStatus::Failed,
            Some(&"x".repeat(10_000))
        ))
        .is_ok()
    );
}

#[test]
fn prompt_prefix_remains_byte_identical_when_members_change() {
    let board_id = Uuid::new_v4();
    let coord = member(
        "coordinator",
        SwarmRole::Coordinator,
        SwarmMemberState::Working,
    );
    let worker_a = member("worker-a", SwarmRole::Worker, SwarmMemberState::Waiting);
    let worker_b = member("worker-b", SwarmRole::Worker, SwarmMemberState::Working);
    let board_v1 = SwarmBoardSnapshot {
        board_id,
        coordinator_thread_id: coord.thread_id,
        title: "cache".into(),
        members: vec![coord.clone(), worker_a.clone()],
        messages: Vec::new(),
        head_seq: 0,
    };
    let board_v2 = SwarmBoardSnapshot {
        board_id,
        coordinator_thread_id: coord.thread_id,
        title: "cache".into(),
        members: vec![coord.clone(), worker_a, worker_b],
        messages: Vec::new(),
        head_seq: 0,
    };
    let base_prompt = "PROJECT RULES: Keep diffs minimal.\n\nImplement feature X.";
    for resumed in [false, true] {
        let mut p1 = base_prompt.to_owned();
        SwarmTurn::prepare(
            &board_v1,
            coord.thread_id,
            ProviderId::Codex,
            resumed,
            &mut p1,
        )
        .unwrap();
        let mut p2 = base_prompt.to_owned();
        SwarmTurn::prepare(
            &board_v2,
            coord.thread_id,
            ProviderId::Codex,
            resumed,
            &mut p2,
        )
        .unwrap();
        let roster_start = |prompt: &str| {
            ["Members: ", "Active member updates: "]
                .into_iter()
                .filter_map(|needle| prompt.find(needle))
                .min()
                .expect("member summary")
        };
        let start1 = roster_start(&p1);
        let start2 = roster_start(&p2);
        assert_eq!(&p1.as_bytes()[..start1], &p2.as_bytes()[..start2]);
        assert_ne!(&p1[start1..], &p2[start2..]);
    }
}

#[test]
fn worker_initial_prompt_recommends_code_index_and_partial_notice_sanitizes_mentions() {
    let coord = member(
        "coordinator",
        SwarmRole::Coordinator,
        SwarmMemberState::Working,
    );
    let worker = member("worker-1", SwarmRole::Worker, SwarmMemberState::Working);
    let board = SwarmBoardSnapshot {
        board_id: Uuid::new_v4(),
        coordinator_thread_id: coord.thread_id,
        title: "r2".into(),
        members: vec![coord, worker.clone()],
        messages: Vec::new(),
        head_seq: 0,
    };
    let mut prompt = "Inspect module".to_owned();
    SwarmTurn::prepare(
        &board,
        worker.thread_id,
        ProviderId::Codex,
        false,
        &mut prompt,
    )
    .unwrap();
    assert!(prompt.contains("code_index"));
    assert!(prompt.contains("code_slice"));

    let noisy_partial = format!("Edited @worker-2 and @reviewer; {}", "あ".repeat(600));
    let msg = silent_end_text_with_context(
        &worker,
        Uuid::from_u128(7),
        RunStatus::Cancelled,
        Some("turn budget exceeded"),
        Some(&noisy_partial),
        false,
    );
    assert!(msg.contains("partial: "));
    assert!(msg.contains("(at)worker-2"));
    assert!(msg.contains("[run_id: 00000000-0000-0000-0000-000000000007]"));
    assert!(!msg.contains("@worker-2"));
    assert!(msg.len() <= MAX_MESSAGE_BYTES);
    validate_text(&msg).unwrap();
}

struct SwarmTestDir(std::path::PathBuf);

impl SwarmTestDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("t3-swarm-test-{}", Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for SwarmTestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn test_server_config(dir: &std::path::Path) -> ServerConfig {
    ServerConfig {
        data_dir: dir.join("server"),
        port: 0,
        enabled_providers: vec![ProviderId::Mock],
        ..ServerConfig::default()
    }
}

async fn setup_swarm_pair(
    state: &crate::ServerState,
    workspace: &std::path::Path,
) -> (Thread, Thread, Uuid) {
    let project = state
        .store
        .create_project("Swarm test".into(), workspace.to_path_buf())
        .await
        .unwrap();
    let selection = ModelSelection {
        provider: ProviderId::Mock,
        model: "mock".into(),
        ..ModelSelection::default()
    };
    let now = Utc::now();
    let coordinator = state
        .store
        .create_thread(Thread {
            id: Uuid::new_v4(),
            project_id: project.id,
            parent_thread_id: None,
            relationship: None,
            title: "coordinator".into(),
            model_selection: selection.clone(),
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
        .unwrap();
    state.coordinator.ensure_board(&coordinator).await.unwrap();
    let board = state
        .coordinator
        .get_board(coordinator.id)
        .await
        .unwrap()
        .unwrap();
    let worker = state
        .store
        .create_thread(Thread {
            id: Uuid::new_v4(),
            project_id: project.id,
            parent_thread_id: Some(coordinator.id),
            relationship: Some("swarm-worker".into()),
            title: "coder".into(),
            model_selection: selection.clone(),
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
        .unwrap();
    state
        .store
        .upsert_swarm_member(SwarmMember {
            board_id: board.board_id,
            name: "coder".into(),
            thread_id: worker.id,
            provider: selection.provider,
            model: selection.model,
            effort: selection.effort,
            state: SwarmMemberState::Waiting,
            role: SwarmRole::Worker,
            last_read_seq: board.head_seq,
            created_at: now,
        })
        .await
        .unwrap();
    (coordinator, worker, board.board_id)
}

#[tokio::test]
async fn budget_stop_board_post_uses_latest_assistant_and_recorded_file_changes() {
    let dir = SwarmTestDir::new();
    let state =
        crate::ServerState::new(test_server_config(&dir.0), "http://127.0.0.1".into()).unwrap();
    let (coordinator, worker, _) = setup_swarm_pair(&state, &dir.0).await;
    let run_id = Uuid::new_v4();
    state
        .store
        .create_run(Run {
            id: run_id,
            thread_id: worker.id,
            ordinal: 1,
            provider: ProviderId::Mock,
            model: "mock".into(),
            effort: None,
            status: RunStatus::Failed,
            prompt: "Implement the fix".into(),
            provider_session_id: None,
            input_tokens: None,
            output_tokens: None,
            cache_read_tokens: None,
            cache_creation_tokens: None,
            reasoning_tokens: None,
            duration_ms: None,
            error_message: None,
            started_at: Utc::now(),
            completed_at: Some(Utc::now()),
        })
        .await
        .unwrap();
    let progress = format!(
        "Updated the parser @coder. Next verify UTF-8. {}",
        "あ".repeat(1600)
    );
    let items = [
        (TurnItemKind::UserMessage, "Implement the fix"),
        (TurnItemKind::FileChange, "src/parser.rs"),
        (TurnItemKind::AssistantMessage, "Earlier status"),
        (TurnItemKind::AssistantMessage, progress.as_str()),
    ]
    .into_iter()
    .chain(std::iter::repeat_n(
        (TurnItemKind::ToolCall, "code_grep"),
        40,
    ));
    for (kind, text) in items {
        state
            .store
            .append_turn_item(NewTurnItem {
                thread_id: worker.id,
                run_id,
                kind,
                summary: Some(text.into()),
                payload: serde_json::Value::Null,
                searchable_text: None,
            })
            .await
            .unwrap();
    }
    let guard = state.coordinator.lock_thread(worker.id).await;
    state
        .coordinator
        .notify_worker_ended_silently(
            &guard,
            worker.id,
            run_id,
            RunStatus::Failed,
            Some("turn budget exceeded: 30 tool calls reached hard limit of 30"),
        )
        .await
        .unwrap();
    drop(guard);
    let board = state
        .coordinator
        .get_board(coordinator.id)
        .await
        .unwrap()
        .unwrap();
    state.coordinator.interrupt_all().await;
    let notice = board
        .messages
        .iter()
        .find(|message| message.sender == "system")
        .unwrap();
    assert!(
        notice.text.contains("stopped on turn budget"),
        "{}",
        notice.text
    );
    assert!(
        notice
            .text
            .contains("Updated the parser (at)coder. Next verify UTF-8."),
        "{}",
        notice.text
    );
    assert!(
        notice.text.contains("File changes recorded: yes"),
        "{}",
        notice.text
    );
    assert!(
        !notice.text.contains("code_grep") && !notice.text.contains("Earlier status"),
        "{}",
        notice.text
    );
    assert_eq!(mentions_in(&notice.text), vec!["coordinator".to_owned()]);
    assert!(notice.text.len() <= MAX_MESSAGE_BYTES);
    validate_text(&notice.text).unwrap();
}

#[tokio::test]
async fn cancelled_max_depth_wake_does_not_suppress_wakes_after_restart() {
    let dir = SwarmTestDir::new();
    let config = test_server_config(&dir.0);
    let state = crate::ServerState::new(config.clone(), "http://127.0.0.1".into()).unwrap();
    let (coordinator, _worker, _board_id) = setup_swarm_pair(&state, &dir.0).await;

    let queued_run_id = Uuid::new_v4();
    let now = Utc::now();
    let selection = ModelSelection {
        provider: ProviderId::Mock,
        model: "mock".into(),
        ..ModelSelection::default()
    };
    state
        .store
        .enqueue_run(
            Run {
                id: queued_run_id,
                thread_id: coordinator.id,
                ordinal: 1,
                provider: ProviderId::Mock,
                model: "mock".into(),
                effort: None,
                status: RunStatus::Queued,
                prompt: "queued max-depth wake".into(),
                provider_session_id: None,
                input_tokens: None,
                output_tokens: None,
                cache_read_tokens: None,
                cache_creation_tokens: None,
                reasoning_tokens: None,
                duration_ms: None,
                error_message: None,
                started_at: now,
                completed_at: None,
            },
            NewTurnItem {
                thread_id: coordinator.id,
                run_id: queued_run_id,
                kind: TurnItemKind::UserMessage,
                summary: None,
                payload: serde_json::json!({"text": "queued max-depth wake"}),
                searchable_text: None,
            },
            t3_store::QueuedRunInput {
                model_selection: selection,
                attachment_ids: Vec::new(),
                notify_parent: false,
                wake_depth: MAX_WAKE_DEPTH,
                mode_ceiling: None,
                verify_fix_depth: 0,
                last_verify_signature: None,
                verify_dead_ends: Vec::new(),
                fallback_attempts: 0,
            },
        )
        .await
        .unwrap();
    state
        .coordinator
        .record_delivery(
            coordinator.id,
            WakeDelivery {
                run_id: queued_run_id,
                from: 0,
                to: 1,
                redeliveries: 0,
                wake_depth: MAX_WAKE_DEPTH,
                mode_ceiling: None,
            },
        )
        .await
        .unwrap();

    // Interrupt cancels the queued wake while keeping the member alive.
    state.coordinator.interrupt(coordinator.id).await.unwrap();
    assert!(
        state
            .store
            .list_swarm_wake_deliveries(coordinator.id)
            .await
            .unwrap()
            .is_empty()
    );
    drop(state);

    // Restart with a fresh coordinator and store instance.
    let restarted = crate::ServerState::new(config, "http://127.0.0.1".into()).unwrap();
    let (board, result) = restarted
        .coordinator
        .post_message_outcome(coordinator.id, None, "@coder please resume".into())
        .await
        .unwrap();
    restarted.coordinator.interrupt_all().await;

    assert_eq!(result.woken, vec!["coder".to_owned()]);
    assert!(
        !board
            .messages
            .iter()
            .any(|message| message.text.contains("wake depth limit")),
        "cancelled max-depth wake must not hold subsequent wakes: {:?}",
        board.messages
    );
}

#[tokio::test]
async fn stale_persisted_max_depth_delivery_is_pruned_on_load_after_restart() {
    let dir = SwarmTestDir::new();
    let config = test_server_config(&dir.0);
    let state = crate::ServerState::new(config.clone(), "http://127.0.0.1".into()).unwrap();
    let (coordinator, _worker, _board_id) = setup_swarm_pair(&state, &dir.0).await;

    // Simulate a stale persisted row whose run is neither active nor queued.
    state
        .store
        .upsert_swarm_wake_delivery(SwarmWakeDeliveryRow {
            thread_id: coordinator.id,
            run_id: Uuid::new_v4(),
            from_seq: 0,
            to_seq: 1,
            redeliveries: 0,
            wake_depth: MAX_WAKE_DEPTH,
            mode_ceiling: None,
        })
        .await
        .unwrap();
    drop(state);

    let restarted = crate::ServerState::new(config, "http://127.0.0.1".into()).unwrap();
    let (board, result) = restarted
        .coordinator
        .post_message_outcome(coordinator.id, None, "@coder please resume".into())
        .await
        .unwrap();
    restarted.coordinator.interrupt_all().await;

    assert_eq!(result.woken, vec!["coder".to_owned()]);
    assert!(
        !board
            .messages
            .iter()
            .any(|message| message.text.contains("wake depth limit")),
        "stale persisted delivery must be pruned on load: {:?}",
        board.messages
    );
    assert!(
        restarted
            .store
            .list_swarm_wake_deliveries(coordinator.id)
            .await
            .unwrap()
            .is_empty()
    );
}

#[test]
fn two_workers_on_same_swarm_share_byte_identical_static_prefix_before_brief() {
    let board_id = Uuid::new_v4();
    let coord = member(
        "coordinator",
        SwarmRole::Coordinator,
        SwarmMemberState::Working,
    );
    let worker_a = member("worker-a", SwarmRole::Worker, SwarmMemberState::Working);
    let worker_b = member("worker-b", SwarmRole::Worker, SwarmMemberState::Working);
    let board = SwarmBoardSnapshot {
        board_id,
        coordinator_thread_id: coord.thread_id,
        title: "prefix-sharing".into(),
        members: vec![coord, worker_a.clone(), worker_b.clone()],
        messages: Vec::new(),
        head_seq: 0,
    };
    let project_instructions = Some("Keep diffs minimal and run unit tests.");
    let handoff = Some("Context from the previous thread:\nShared design summary.");
    let opts = SwarmPromptOptions {
        omit_mcp_fallback: true,
        omit_resumed_roster: false,
    };
    let (_, sections_a) =
        SwarmTurn::prepare_sections(&board, worker_a.thread_id, ProviderId::Codex, false, opts)
            .unwrap();
    let (_, sections_b) =
        SwarmTurn::prepare_sections(&board, worker_b.thread_id, ProviderId::Codex, false, opts)
            .unwrap();
    let prompt_a = assemble_turn_prompt(
        project_instructions,
        Some(&sections_a),
        handoff,
        "Brief A: inspect parser",
        false,
    );
    let prompt_b = assemble_turn_prompt(
        project_instructions,
        Some(&sections_b),
        handoff,
        "Brief B: inspect store",
        false,
    );

    let split_a = prompt_a.find("You are worker-a.").expect("worker-a header");
    let split_b = prompt_b.find("You are worker-b.").expect("worker-b header");
    assert_eq!(split_a, split_b);
    assert_eq!(
        &prompt_a.as_bytes()[..split_a],
        &prompt_b.as_bytes()[..split_b]
    );
    let proj_pos = prompt_a.find("Project instructions:").unwrap();
    let swarm_pos = prompt_a.find("Swarm board ").unwrap();
    let handoff_pos = prompt_a.find("Context from the previous thread:").unwrap();
    let brief_pos = prompt_a.find("Brief A: inspect parser").unwrap();
    let members_pos = prompt_a.find("Members: ").unwrap();
    assert!(proj_pos < swarm_pos);
    assert!(swarm_pos < handoff_pos);
    assert!(handoff_pos < brief_pos);
    assert!(brief_pos < members_pos);
}

#[test]
fn mcp_fallback_omitted_only_when_injected_auto_approved_and_healthy() {
    assert!(can_omit_mcp_fallback(
        &ProviderId::Codex,
        RuntimeMode::FullAccess,
        InteractionMode::Default,
        true,
        false
    ));
    assert!(can_omit_mcp_fallback(
        &ProviderId::Claude,
        RuntimeMode::AutoAcceptEdits,
        InteractionMode::Default,
        true,
        false
    ));
    assert!(!can_omit_mcp_fallback(
        &ProviderId::Codex,
        RuntimeMode::ApprovalRequired,
        InteractionMode::Default,
        true,
        false
    ));
    assert!(!can_omit_mcp_fallback(
        &ProviderId::Claude,
        RuntimeMode::ApprovalRequired,
        InteractionMode::Default,
        true,
        false
    ));
    assert!(!can_omit_mcp_fallback(
        &ProviderId::Claude,
        RuntimeMode::FullAccess,
        InteractionMode::Plan,
        true,
        false
    ));
    assert!(!can_omit_mcp_fallback(
        &ProviderId::Codex,
        RuntimeMode::FullAccess,
        InteractionMode::Default,
        false,
        false
    ));
    assert!(!can_omit_mcp_fallback(
        &ProviderId::Codex,
        RuntimeMode::FullAccess,
        InteractionMode::Default,
        true,
        true
    ));

    let board_id = Uuid::new_v4();
    let worker = member("coder", SwarmRole::Worker, SwarmMemberState::Working);
    let board = SwarmBoardSnapshot {
        board_id,
        coordinator_thread_id: worker.thread_id,
        title: "fallback-check".into(),
        members: vec![worker.clone()],
        messages: Vec::new(),
        head_seq: 0,
    };
    let mut with_fallback = "brief".to_owned();
    let turn_with = SwarmTurn::prepare_with_options(
        &board,
        worker.thread_id,
        ProviderId::Codex,
        false,
        SwarmPromptOptions {
            omit_mcp_fallback: false,
            omit_resumed_roster: false,
        },
        &mut with_fallback,
    )
    .unwrap();
    assert!(with_fallback.contains("When swarm MCP is unavailable or requires approval"));
    assert!(with_fallback.contains(&format!("T3_SWARM_ACTION {board_id}")));

    let mut without_fallback = "brief".to_owned();
    let turn_without = SwarmTurn::prepare_with_options(
        &board,
        worker.thread_id,
        ProviderId::Codex,
        false,
        SwarmPromptOptions {
            omit_mcp_fallback: true,
            omit_resumed_roster: false,
        },
        &mut without_fallback,
    )
    .unwrap();
    assert!(!without_fallback.contains("When swarm MCP is unavailable or requires approval"));
    assert!(!without_fallback.contains(&format!("T3_SWARM_ACTION {board_id}")));
    assert!(without_fallback.len() < with_fallback.len());
    assert_eq!(turn_with.marker, turn_without.marker);
}

#[tokio::test]
async fn resumed_roster_suppression_persists_session_and_hash_across_restart() {
    let dir = SwarmTestDir::new();
    let config = test_server_config(&dir.0);
    let state = crate::ServerState::new(config.clone(), "http://127.0.0.1".into()).unwrap();
    let (coordinator, _worker, _board_id) = setup_swarm_pair(&state, &dir.0).await;
    let board = state
        .coordinator
        .get_board(coordinator.id)
        .await
        .unwrap()
        .unwrap();
    let roster = resumed_roster_text(&board, coordinator.id);
    let hash = swarm_roster_hash(&roster);

    assert_eq!(
        state
            .store
            .get_swarm_member_roster_state(coordinator.id)
            .await
            .unwrap(),
        None
    );
    state
        .store
        .set_swarm_member_roster_state(coordinator.id, "sess-1", &hash)
        .await
        .unwrap();
    drop(state);

    let restarted = crate::ServerState::new(config, "http://127.0.0.1".into()).unwrap();
    let saved = restarted
        .store
        .get_swarm_member_roster_state(coordinator.id)
        .await
        .unwrap();
    assert_eq!(saved, Some(("sess-1".to_owned(), hash.clone())));

    let omit_same_session = saved
        .as_ref()
        .is_some_and(|(s, h)| s == "sess-1" && h == &hash);
    assert!(omit_same_session);
    let mut compact = "follow-up".to_owned();
    SwarmTurn::prepare_with_options(
        &board,
        coordinator.id,
        ProviderId::Codex,
        true,
        SwarmPromptOptions {
            omit_mcp_fallback: true,
            omit_resumed_roster: omit_same_session,
        },
        &mut compact,
    )
    .unwrap();
    assert!(compact.contains(&format!("Swarm board {} (coordinator).", board.board_id)));
    assert!(!compact.contains("workers are waiting"));

    let omit_new_session = saved
        .as_ref()
        .is_some_and(|(s, h)| s == "sess-2" && h == &hash);
    assert!(!omit_new_session);
    let mut with_roster = "follow-up".to_owned();
    SwarmTurn::prepare_with_options(
        &board,
        coordinator.id,
        ProviderId::Codex,
        true,
        SwarmPromptOptions {
            omit_mcp_fallback: true,
            omit_resumed_roster: omit_new_session,
        },
        &mut with_roster,
    )
    .unwrap();
    assert!(with_roster.contains("1 workers are waiting"));
}

#[tokio::test]
async fn reviewer_enforces_plan_mode_worker_profile_and_rejects_worktree() {
    let dir = SwarmTestDir::new();
    let config = test_server_config(&dir.0);
    let state = crate::ServerState::new(config, "http://127.0.0.1".into()).unwrap();
    let (coordinator, _worker, _board_id) = setup_swarm_pair(&state, &dir.0).await;

    let rejected = state
        .coordinator
        .add_worker(
            coordinator.id,
            SwarmWorkerSpec {
                name: "badrev".into(),
                brief: "Review changes".into(),
                provider: None,
                model: None,
                effort: None,
                isolation: IsolationMode::Worktree,
                role: SwarmWorkerRole::Reviewer,
            },
            true,
        )
        .await;
    assert!(
        matches!(rejected, Err(CoreError::InvalidArgument(ref msg)) if msg.contains("worktree")),
        "expected worktree rejection for reviewer, got {rejected:?}"
    );

    let member = state
        .coordinator
        .add_worker(
            coordinator.id,
            SwarmWorkerSpec {
                name: "auditor".into(),
                brief: "Review changes in read-only mode".into(),
                provider: None,
                model: None,
                effort: None,
                isolation: IsolationMode::Shared,
                role: SwarmWorkerRole::Reviewer,
            },
            true,
        )
        .await
        .unwrap();
    assert_eq!(member.role, SwarmRole::Reviewer);

    let reviewer_thread = state.store.get_thread(member.thread_id).await.unwrap();
    assert_eq!(reviewer_thread.interaction_mode, InteractionMode::Plan);
    assert_eq!(
        OrchestratorBackend::tool_profile(&state.coordinator, member.thread_id).await,
        McpToolProfile::Worker
    );
    state.coordinator.interrupt_all().await;
}

#[tokio::test]
async fn non_coordinator_cannot_add_worker_via_actions_or_agent_api() {
    let dir = SwarmTestDir::new();
    let config = test_server_config(&dir.0);
    let state = crate::ServerState::new(config, "http://127.0.0.1".into()).unwrap();
    let (_coordinator, worker, board_id) = setup_swarm_pair(&state, &dir.0).await;

    let rejected = state
        .coordinator
        .add_worker(
            worker.id,
            SwarmWorkerSpec {
                name: "subworker".into(),
                brief: "Unauthorized spawn".into(),
                provider: None,
                model: None,
                effort: None,
                isolation: IsolationMode::Shared,
                role: SwarmWorkerRole::Worker,
            },
            true,
        )
        .await;
    assert!(
        matches!(rejected, Err(CoreError::InvalidArgument(ref msg)) if msg.contains("coordinator")),
        "expected coordinator-only rejection, got {rejected:?}"
    );

    let board = state
        .coordinator
        .get_board(worker.id)
        .await
        .unwrap()
        .unwrap();
    let mut prompt = "work".to_owned();
    let turn =
        SwarmTurn::prepare(&board, worker.id, ProviderId::Codex, false, &mut prompt).unwrap();
    let add_line = format!(
        r#"T3_SWARM_ACTION {board_id} {{"tool":"swarm_add_worker","name":"rogue","brief":"spawn"}}"#
    );
    let post_line = format!(
        r#"T3_SWARM_ACTION {board_id} {{"tool":"swarm_post_message","text":"@coordinator [done] ok"}}"#
    );
    let output = format!("done\n{add_line}\n{post_line}");
    let actions = turn.actions(&output);
    assert_eq!(actions.len(), 1);
    assert!(matches!(actions[0], super::actions::Action::Post { .. }));
    state.coordinator.interrupt_all().await;
}

#[tokio::test]
async fn user_board_message_resets_wake_depth_after_limit() {
    let dir = SwarmTestDir::new();
    let config = test_server_config(&dir.0);
    let state = crate::ServerState::new(config, "http://127.0.0.1".into()).unwrap();
    let (coordinator, _worker, _board_id) = setup_swarm_pair(&state, &dir.0).await;

    state
        .coordinator
        .record_delivery(
            coordinator.id,
            WakeDelivery {
                run_id: Uuid::new_v4(),
                from: 0,
                to: 1,
                redeliveries: 0,
                wake_depth: MAX_WAKE_DEPTH,
                mode_ceiling: None,
            },
        )
        .await
        .unwrap();

    let (_, result) = state
        .coordinator
        .post_message_outcome(coordinator.id, Some("user"), "@coder resume now".into())
        .await
        .unwrap();
    assert!(
        result.woken.iter().any(|name| name == "coder"),
        "expected user message to reset wake depth and wake coder, got {:?}",
        result.woken
    );
    state.coordinator.interrupt_all().await;
}
