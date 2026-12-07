//! Resume a terminal quota-limited swarm turn, including after a daemon restart.
use super::*;
use chrono::{DateTime, Duration, Local, NaiveTime, TimeZone};
use tokio::sync::oneshot;

pub(super) const CONTEXT_NOTICE: &str = "利用枠のリセット予定を記録しました";
const RESUME: &str = "[system] 利用枠が戻ったので再開します。";
pub(super) type Timers = StdMutex<HashMap<Uuid, (Uuid, oneshot::Sender<()>)>>;

pub(super) fn deadline(message: &str, ended: DateTime<Utc>) -> DateTime<Utc> {
    message_deadline(message, ended.with_timezone(&Local)).unwrap_or(ended + Duration::minutes(30))
}

fn message_deadline<T: TimeZone>(message: &str, ended: DateTime<T>) -> Option<DateTime<Utc>> {
    for (offset, key) in message.rmatch_indices("reset_at") {
        let tail = &message[offset + key.len()..];
        let raw = tail
            .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '=' | '"'))
            .split(|c: char| c.is_whitespace() || matches!(c, ')' | '}' | ']' | ',' | ';' | '"'))
            .next()?;
        if let Some(reset) = crate::provider_hold::parse_reset_at(raw) {
            return Some(reset);
        }
    }
    let lower = message.to_ascii_lowercase();
    if let Some((_, mut rest)) = lower.split_once("resets in ") {
        let mut seconds = 0i64;
        let mut found = false;
        loop {
            rest = rest.trim_start();
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            let Some(unit) = rest.as_bytes().get(digits) else {
                break;
            };
            let scale = match unit {
                b'h' => 3600,
                b'm' => 60,
                b's' => 1,
                _ => break,
            };
            let count = rest[..digits].parse::<i64>().ok()?;
            seconds = seconds.checked_add(count.checked_mul(scale)?)?;
            found = true;
            rest = &rest[digits + 1..];
        }
        if found {
            return ended
                .to_utc()
                .checked_add_signed(Duration::try_seconds(seconds)?);
        }
    }
    let (_, clock) = lower.split_once("try again at ")?;
    let mut words = clock.split_whitespace();
    let time = words.next()?;
    let period = words
        .next()?
        .trim_end_matches(|c: char| !c.is_ascii_alphabetic());
    let time = NaiveTime::parse_from_str(&format!("{time} {period}"), "%I:%M %p").ok()?;
    let mut day = ended.date_naive();
    if time < ended.time() {
        day = day.succ_opt()?;
    }
    ended
        .timezone()
        .from_local_datetime(&day.and_time(time))
        .earliest()
        .map(|t| t.to_utc())
}

impl RunCoordinator {
    async fn restore_provider_holds(&self) -> CoreResult<()> {
        let releases = self.0.store.load_provider_hold_releases().await?;
        for hold in self.0.store.list_active_provider_holds(Utc::now()).await? {
            let provider = serde_json::to_string(&hold.provider)
                .map_err(|error| CoreError::Storage(error.to_string()))?;
            if releases
                .get(&provider)
                .is_some_and(|released_at| hold.updated_at <= *released_at)
            {
                continue;
            }
            self.hold_provider(ProviderHold {
                provider: hold.provider,
                model: hold.model,
                until: hold.until,
                reason: hold.reason,
            });
        }
        let rows = self.0.store.list_rate_limited_runs().await?;
        for (provider, model, error, ended) in rows {
            let ended_at = DateTime::parse_from_rfc3339(&ended)
                .map_err(|error| CoreError::Storage(error.to_string()))?
                .with_timezone(&Utc);
            if releases
                .get(&provider)
                .is_some_and(|released_at| ended_at <= *released_at)
            {
                continue;
            }
            let provider = serde_json::from_str(&provider)
                .map_err(|error| CoreError::Storage(error.to_string()))?;
            if let Some(hold) = restored_provider_hold(provider, model, error, ended_at)
                && hold.until > Utc::now()
            {
                self.hold_provider(hold);
            }
        }
        Ok(())
    }

    pub(super) fn quota_reset_time(
        &self,
        selection: &ModelSelection,
        message: &str,
        outcome: &Outcome,
        now: DateTime<Utc>,
    ) -> DateTime<Utc> {
        let reset = outcome
            .reset_at
            .as_deref()
            .and_then(crate::provider_hold::parse_reset_at)
            .or_else(|| message_deadline(message, now.with_timezone(&Local)))
            .or(outcome.limited_until)
            .filter(|reset| *reset > now);
        self.0
            .holds
            .blocking(selection, None)
            .map(|(hold, _)| hold.until)
            .into_iter()
            .chain(reset)
            .max()
            .unwrap_or(now + Duration::minutes(30))
    }

    pub(super) fn cancel_quota_timer(&self, thread_id: Uuid) {
        self.0
            .quota_timers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&thread_id);
    }

    pub(super) fn schedule_quota_resume(
        &self,
        thread_id: Uuid,
        run_id: Uuid,
        until: DateTime<Utc>,
    ) {
        if !self.0.settings.get().auto_resume_limited_threads {
            return;
        }
        let (cancel, cancelled) = oneshot::channel();
        self.0
            .quota_timers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(thread_id, (run_id, cancel));
        let weak = Arc::downgrade(&self.0);
        let delay = (until - Utc::now()).to_std().unwrap_or_default();
        tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = cancelled => return,
                _ = tokio::time::sleep(delay) => {}
            }
            if let Some(inner) = weak.upgrade()
                && let Err(error) = RunCoordinator(inner)
                    .resume_limited_member(thread_id, run_id)
                    .await
            {
                tracing::warn!(%error,%thread_id,%run_id,"Could not resume quota-limited swarm member");
            }
        });
    }

    async fn resume_limited_member(&self, thread_id: Uuid, run_id: Uuid) -> CoreResult<()> {
        let guard = self.lock_thread(thread_id).await;
        {
            let mut timers = self
                .0
                .quota_timers
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if !timers
                .get(&thread_id)
                .is_some_and(|(id, timer)| *id == run_id && timer.is_closed())
            {
                return Ok(());
            }
            timers.remove(&thread_id);
        }
        if self.ensure_accepting_runs().is_err()
            || !self.0.settings.get().auto_resume_limited_threads
            || self.active().contains_key(&thread_id)
        {
            return Ok(());
        }
        let Some(run) = self.limited_turns(Some(thread_id)).await?.pop() else {
            return Ok(());
        };
        if run.id != run_id {
            return Ok(());
        }
        let thread = self.0.store.get_thread(thread_id).await?;
        let context = self.quota_prompt_context(thread_id, run_id).await?;
        let selection = context.model_selection.unwrap_or(run.model_selection);
        if let Some((hold, _)) = self.0.holds.blocking(&selection, None) {
            self.schedule_quota_resume(thread_id, run_id, hold.until);
            return Ok(());
        }
        let instruction = if run.role == "coordinator" {
            "swarm_read_board で未読の掲示板を読み、中断前の依頼を続けてください。"
        } else {
            "中断前の依頼を続けてください。"
        };
        let prompt = if run.prompt.starts_with(RESUME) {
            run.prompt
        } else {
            format!("{RESUME} {instruction}\n\n{}", run.prompt)
        };
        self.send_locked(
            &guard,
            thread,
            Message {
                prompt,
                behavior: Some(FollowUpBehavior::Queue),
                auto_wake: true,
                mode_ceiling: context.mode_ceiling,
                attachment_ids: context.attachment_ids,
                model_selection: Some(selection),
            },
            context.wake_depth,
            false,
        )
        .await?;
        Ok(())
    }

    async fn quota_prompt_context(
        &self,
        thread_id: Uuid,
        run_id: Uuid,
    ) -> CoreResult<ResumeContext> {
        let ordinal = self
            .0
            .store
            .quota_prompt_context_ordinal(run_id, CONTEXT_NOTICE)
            .await?;
        let Some(ordinal) = ordinal else {
            return Ok(ResumeContext::default());
        };
        let (items, _, _) = self
            .0
            .store
            .list_turn_items_page(thread_id, 1, ordinal.checked_add(1))
            .await?;
        match items.into_iter().find(|item| item.run_id == run_id) {
            Some(item) => {
                serde_json::from_value(item.payload).map_err(|e| CoreError::Storage(e.to_string()))
            }
            None => Ok(ResumeContext::default()),
        }
    }

    async fn limited_turns(&self, thread_id: Option<Uuid>) -> CoreResult<Vec<LimitedTurn>> {
        let encoded = self
            .0
            .store
            .list_limited_swarm_turns(thread_id, CONTEXT_NOTICE)
            .await?;
        encoded
            .iter()
            .map(|text| {
                serde_json::from_str(text).map_err(|error| CoreError::Storage(error.to_string()))
            })
            .collect()
    }

    pub(crate) async fn restore_quota_resumes(&self, excluded: &HashSet<Uuid>) -> CoreResult<()> {
        self.restore_provider_holds().await?;
        for run in self.limited_turns(None).await? {
            let _guard = self.lock_thread(run.thread_id).await;
            let until = deadline(&run.error, run.ended);
            self.ensure_quota_notice(
                run.board_id,
                &run.name,
                run.id,
                run.status,
                run.ended,
                until,
            )
            .await?;
            if run.latest != 0 && !excluded.contains(&run.thread_id) {
                self.schedule_quota_resume(run.thread_id, run.id, until);
            }
        }
        Ok(())
    }

    pub(super) async fn ensure_quota_notice(
        &self,
        board_id: Uuid,
        name: &str,
        run_id: Uuid,
        status: RunStatus,
        ended: DateTime<Utc>,
        until: DateTime<Utc>,
    ) -> CoreResult<()> {
        let signature = format!("worker {name} ended ({status:?}) without posting");
        let present = self
            .0
            .store
            .has_quota_notice(board_id, run_id, ended, &signature)
            .await?;
        if !present {
            self.0
                .store
                .append_swarm_message_with_run(
                    board_id,
                    "system".into(),
                    format!("[system] {name} run {run_id} ended ({status:?}). 利用枠のリセット予定 {until}"),
                    vec![],
                    Some(run_id),
                )
                .await?;
        }
        Ok(())
    }
}

fn restored_provider_hold(
    provider: ProviderId,
    model: String,
    error: String,
    ended: DateTime<Utc>,
) -> Option<ProviderHold> {
    let lower = error.to_ascii_lowercase();
    if !lower.contains("limit") {
        return None;
    }
    let until = deadline(&error, ended);
    let model = crate::provider_hold::limit_model(&provider, &model, &error);
    (until > ended).then_some(ProviderHold {
        provider,
        model,
        until,
        reason: error,
    })
}

#[derive(Deserialize)]
struct LimitedTurn {
    id: Uuid,
    thread_id: Uuid,
    board_id: Uuid,
    role: String,
    latest: u8,
    name: String,
    ended: DateTime<Utc>,
    status: RunStatus,
    prompt: String,
    error: String,
    model_selection: ModelSelection,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ResumeContext {
    wake_depth: u8,
    mode_ceiling: Option<(RuntimeMode, InteractionMode)>,
    attachment_ids: Vec<Uuid>,
    model_selection: Option<ModelSelection>,
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("t3-quota-hold-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn startup_restores_a_persisted_non_swarm_provider_hold() {
        let dir = TempDir::new();
        let config = ServerConfig {
            data_dir: dir.0.join("server"),
            enabled_providers: vec![ProviderId::Mock],
            ..ServerConfig::default()
        };
        let state = crate::ServerState::new(config, "http://127.0.0.1".into()).unwrap();
        let project = state
            .store
            .create_project("quota restore".into(), dir.0.clone())
            .await
            .unwrap();
        let now = Utc::now();
        let selection = ModelSelection {
            provider: ProviderId::Mock,
            model: "mock".into(),
            ..ModelSelection::default()
        };
        let thread_id = Uuid::new_v4();
        state
            .store
            .create_thread(Thread {
                id: thread_id,
                project_id: project.id,
                parent_thread_id: None,
                relationship: None,
                title: "limited".into(),
                model_selection: selection.clone(),
                runtime_mode: RuntimeMode::AutoAcceptEdits,
                interaction_mode: InteractionMode::Plan,
                status: ThreadStatus::RateLimited,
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
        let run_id = Uuid::new_v4();
        t3_store::insert_test_rate_limited_run(
            &state.config.db_path(),
            run_id,
            thread_id,
            &ProviderId::Mock,
            "mock",
            "usage_limit: reset_at: 2030-11-30T01:00:00Z",
            now,
        )
        .unwrap();

        state
            .coordinator
            .restore_quota_resumes(&HashSet::new())
            .await
            .unwrap();
        let (hold, _) = state
            .coordinator
            .0
            .holds
            .blocking(&selection, None)
            .expect("startup restores the persisted provider hold");
        assert_eq!(hold.provider, ProviderId::Mock);
        assert_eq!(
            hold.until,
            "2030-11-30T01:00:00Z".parse::<DateTime<Utc>>().unwrap()
        );
    }

    #[tokio::test]
    async fn provider_release_survives_two_restarts_and_keeps_later_limits() {
        async fn record_limit(
            state: &crate::ServerState,
            project_id: Uuid,
            provider: ProviderId,
            model: &str,
        ) {
            let now = Utc::now();
            let thread_id = Uuid::new_v4();
            state
                .store
                .create_thread(Thread {
                    id: thread_id,
                    project_id,
                    parent_thread_id: None,
                    relationship: None,
                    title: format!("limited {model}"),
                    model_selection: ModelSelection {
                        provider: provider.clone(),
                        model: model.into(),
                        ..ModelSelection::default()
                    },
                    runtime_mode: RuntimeMode::AutoAcceptEdits,
                    interaction_mode: InteractionMode::Plan,
                    status: ThreadStatus::RateLimited,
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
            t3_store::insert_test_rate_limited_run(
                &state.config.db_path(),
                Uuid::new_v4(),
                thread_id,
                &provider,
                model,
                &format!("{model} limit: reset_at: 2030-11-30T01:00:00Z"),
                now,
            )
            .unwrap();
        }

        fn selection(provider: ProviderId, model: &str) -> ModelSelection {
            ModelSelection {
                provider,
                model: model.into(),
                ..ModelSelection::default()
            }
        }

        let dir = TempDir::new();
        let config = ServerConfig {
            data_dir: dir.0.join("server"),
            enabled_providers: vec![ProviderId::Mock],
            ..ServerConfig::default()
        };
        let state = crate::ServerState::new(config.clone(), "http://127.0.0.1".into()).unwrap();
        let project = state
            .store
            .create_project("release restore".into(), dir.0.clone())
            .await
            .unwrap();
        record_limit(&state, project.id, ProviderId::Codex, "codex-haiku-model").await;
        record_limit(&state, project.id, ProviderId::Claude, "claude-other-model").await;
        record_limit(&state, project.id, ProviderId::Mock, "mock").await;
        state.coordinator.restore_provider_holds().await.unwrap();
        let queued_thread_id = Uuid::new_v4();
        let queued_selection = selection(ProviderId::Mock, "mock");
        let now = Utc::now();
        state
            .store
            .create_thread(Thread {
                id: queued_thread_id,
                project_id: project.id,
                parent_thread_id: None,
                relationship: None,
                title: "queued behind reset".into(),
                model_selection: queued_selection,
                runtime_mode: RuntimeMode::AutoAcceptEdits,
                interaction_mode: InteractionMode::Plan,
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
        state.coordinator.set_pause_all(true).await.unwrap();
        let queued_run_id = state
            .coordinator
            .send(
                queued_thread_id,
                Message {
                    prompt: "run once after restart".into(),
                    ..Message::default()
                },
                false,
            )
            .await
            .unwrap();
        assert_eq!(
            state
                .store
                .list_queued_runs(queued_thread_id)
                .await
                .unwrap()
                .len(),
            1,
            "the mock run remains queued while its hold and pause are active"
        );
        state
            .coordinator
            .release_provider_hold(ProviderId::Codex)
            .await;
        state
            .coordinator
            .release_provider_hold(ProviderId::Mock)
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        record_limit(&state, project.id, ProviderId::Codex, "codex-opus-model").await;
        drop(state);

        for restart in 1..=2 {
            let state = crate::ServerState::new(config.clone(), "http://127.0.0.1".into()).unwrap();
            state.coordinator.restore_provider_holds().await.unwrap();
            state.coordinator.resume_queued_runs().await.unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if state
                        .store
                        .list_runs(queued_thread_id)
                        .await
                        .unwrap()
                        .iter()
                        .any(|run| run.id == queued_run_id && run.status == RunStatus::Completed)
                    {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("released queued mock run starts promptly after restart");
            let holds = &state.coordinator.0.holds;
            assert!(
                holds
                    .blocking(&selection(ProviderId::Codex, "codex-haiku-model"), None)
                    .is_none(),
                "released Codex hold must stay cleared on restart {restart}"
            );
            for (provider, model) in [
                (ProviderId::Codex, "codex-opus-model"),
                (ProviderId::Claude, "claude-other-model"),
            ] {
                assert!(
                    holds
                        .blocking(&selection(provider.clone(), model), None)
                        .is_some(),
                    "unreleased/new hold {provider:?}/{model} must survive restart {restart}"
                );
            }
            let runs = state.store.list_runs(queued_thread_id).await.unwrap();
            assert_eq!(
                runs.iter().filter(|run| run.id == queued_run_id).count(),
                1,
                "the queued mock run has one persisted start after restart {restart}"
            );
            assert_eq!(
                runs.iter()
                    .find(|run| run.id == queued_run_id)
                    .unwrap()
                    .status,
                RunStatus::Completed,
                "the queued mock run starts immediately after restart {restart}"
            );
            drop(state);
        }

        t3_store::drop_provider_hold_releases_table(&config.db_path()).unwrap();
        let state = crate::ServerState::new(config, "http://127.0.0.1".into()).unwrap();
        let table_exists =
            t3_store::has_provider_hold_releases_table(&state.config.db_path()).unwrap();
        assert!(
            table_exists,
            "opening an existing pre-change database creates the release table"
        );
        drop(state);
    }

    #[test]
    fn restored_provider_holds_keep_provider_and_model_scope_without_shortening() {
        let ended = "2026-11-30T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let hold = restored_provider_hold(
            ProviderId::Claude,
            "claude-opus-5-5".into(),
            "You've reached your Opus limit (reset_at: 2030-11-30T01:00:00Z)".into(),
            ended,
        )
        .unwrap();
        assert_eq!(hold.provider, ProviderId::Claude);
        assert_eq!(hold.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(
            hold.until,
            "2030-11-30T01:00:00Z".parse::<DateTime<Utc>>().unwrap()
        );

        let holds = ProviderHolds::default();
        let mut later = hold.clone();
        later.until = "2030-11-30T02:00:00Z".parse().unwrap();
        assert!(holds.record(later.clone()));
        assert!(!holds.record(hold));
        let selection = ModelSelection {
            provider: ProviderId::Claude,
            model: "claude-opus-5-5".into(),
            ..ModelSelection::default()
        };
        assert_eq!(
            holds.blocking(&selection, None).unwrap().0.until,
            later.until
        );

        let generic = restored_provider_hold(
            ProviderId::Claude,
            "claude-opus-5-5".into(),
            "usage limit resets at 2030-11-30T01:00:00Z".into(),
            ended,
        )
        .unwrap();
        assert_eq!(generic.model, None);
        assert!(
            restored_provider_hold(
                ProviderId::Claude,
                "claude-opus-5-5".into(),
                "ordinary failure".into(),
                ended,
            )
            .is_none()
        );
    }

    #[test]
    fn parses_resets_relative_to_the_original_local_failure_time() {
        let ended = DateTime::parse_from_rfc3339("2026-11-28T13:01:00+09:00").unwrap();
        for (message, expected) in [
            ("try again at 1:35 PM.", "2026-11-28T04:35:00Z"),
            ("try again at 12:15 AM.", "2026-11-28T15:15:00Z"),
            ("Resets in 4h23m", "2026-11-28T08:24:00Z"),
            (
                "usage limit (reset_at: 2026-11-29T06:00:00Z)",
                "2026-11-29T06:00:00Z",
            ),
            (
                r#"{"type":"usage_limit","reset_at":1795932000}"#,
                "2026-11-29T06:00:00Z",
            ),
        ] {
            assert_eq!(
                message_deadline(message, ended),
                Some(expected.parse().unwrap())
            );
        }
        assert_eq!(
            deadline("unknown", ended.to_utc()),
            "2026-11-28T04:31:00Z".parse::<DateTime<Utc>>().unwrap()
        );
    }
}
