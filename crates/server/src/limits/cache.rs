use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex},
    time::{Duration as StdDuration, Instant},
};

use chrono::{DateTime, Duration, Utc};
use t3_core::{CoreError, ProviderId, ServerConfig};
use tokio::sync::{Mutex as AsyncMutex, Notify};
use uuid::Uuid;

use super::{
    CodexResetError, ConsumeResetCreditResponse, LimitSource, LimitStatus, ProviderUsageLimits,
    UsageLimitWindow, UsageLimitsResponse, WindowKind, antigravity::probe_antigravity,
    consume_codex_reset_credit_rpc, iso, parse_provider_key, probe_claude, probe_codex,
    provider_key, provider_label, unavailable,
};

const LIMITS_CACHE_TTL: StdDuration = StdDuration::from_secs(60);
/// A stale snapshot older than this is not served; the caller waits for a fresh probe.
const LIMITS_MAX_STALE: StdDuration = StdDuration::from_secs(600);

#[derive(Debug, Clone)]
struct RuntimeRateLimit {
    recorded_at: DateTime<Utc>,
    resets_at: Option<DateTime<Utc>>,
    message: String,
}

struct CachedLimits {
    stamp: Instant,
    response: UsageLimitsResponse,
}

struct InFlightLimits {
    notify: Notify,
    outcome: StdMutex<Option<Result<UsageLimitsResponse, String>>>,
}

impl InFlightLimits {
    fn new() -> Self {
        Self {
            notify: Notify::new(),
            outcome: StdMutex::new(None),
        }
    }

    fn finish(&self, res: Result<UsageLimitsResponse, String>) {
        let mut guard = self
            .outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.is_none() {
            *guard = Some(res);
        }
        drop(guard);
        self.notify.notify_waiters();
    }

    async fn wait(&self) -> Result<UsageLimitsResponse, String> {
        loop {
            let notified = self.notify.notified();
            {
                let guard = self
                    .outcome
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(res) = guard.as_ref() {
                    return res.clone();
                }
            }
            notified.await;
        }
    }
}

struct InFlightLimitsGuard<'a> {
    cache: &'a UsageLimitsCache,
    flight: Arc<InFlightLimits>,
    settled: bool,
}

impl Drop for InFlightLimitsGuard<'_> {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        let mut guard = self
            .cache
            .inflight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard
            .as_ref()
            .is_some_and(|cur| Arc::ptr_eq(cur, &self.flight))
        {
            *guard = None;
        }
        drop(guard);
        self.flight.finish(Err("limits fetch cancelled".into()));
    }
}

enum LimitsRole {
    Leader(Arc<InFlightLimits>),
    Follower(Arc<InFlightLimits>),
}

#[derive(Default)]
pub(crate) struct UsageLimitsCache {
    cached: StdMutex<Option<CachedLimits>>,
    inflight: StdMutex<Option<Arc<InFlightLimits>>>,
    /// Serializes Codex reset credit redemption and reuses the pending idempotency key on timeout.
    codex_reset_key: AsyncMutex<Option<String>>,
    runtime: StdMutex<HashMap<ProviderId, RuntimeRateLimit>>,
}

impl UsageLimitsCache {
    pub(crate) fn record_runtime_limit(
        &self,
        provider: ProviderId,
        retry_after_secs: Option<u64>,
        message: &str,
    ) {
        let now = Utc::now();
        let resets_at = retry_after_secs
            .filter(|secs| *secs > 0)
            .and_then(|secs| i64::try_from(secs).ok())
            .map(|secs| now + Duration::seconds(secs));
        let mut map = self
            .runtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.insert(
            provider,
            RuntimeRateLimit {
                recorded_at: now,
                resets_at,
                message: message.to_owned(),
            },
        );
    }

    /// Like `fetch`, but a stale snapshot is returned at once while a probe refreshes it behind the
    /// request. Only a cold cache, a very old snapshot or `refresh` waits for the CLIs.
    pub(crate) async fn fetch_swr(
        self: &Arc<Self>,
        config: &Arc<ServerConfig>,
        home: Option<PathBuf>,
        refresh: bool,
    ) -> UsageLimitsResponse {
        if !refresh {
            let snapshot = self
                .cached
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_ref()
                .filter(|entry| entry.stamp.elapsed() < LIMITS_MAX_STALE)
                .map(|entry| {
                    (
                        entry.stamp.elapsed() >= LIMITS_CACHE_TTL,
                        entry.response.clone(),
                    )
                });
            if let Some((stale, response)) = snapshot {
                if stale {
                    let this = Arc::clone(self);
                    let config = Arc::clone(config);
                    tokio::spawn(async move {
                        this.fetch(&config, home.as_deref(), true).await;
                    });
                }
                return self.overlay_runtime(response);
            }
        }
        self.fetch(config, home.as_deref(), refresh).await
    }

    pub(crate) async fn fetch(
        &self,
        config: &ServerConfig,
        home: Option<&Path>,
        refresh: bool,
    ) -> UsageLimitsResponse {
        match self
            .fetch_with(refresh, || async {
                Ok(probe_all(config, home, &self.runtime).await)
            })
            .await
        {
            Ok(response) => response,
            Err(_) => {
                let fallback = self
                    .cached
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .as_ref()
                    .map(|cached| cached.response.clone())
                    .unwrap_or_else(|| UsageLimitsResponse {
                        checked_at: iso(Utc::now()),
                        providers: Vec::new(),
                    });
                self.overlay_runtime(fallback)
            }
        }
    }

    pub(super) async fn fetch_with<F, Fut>(
        &self,
        refresh: bool,
        probe: F,
    ) -> Result<UsageLimitsResponse, CoreError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<UsageLimitsResponse, CoreError>>,
    {
        let role = {
            if !refresh {
                let cached = self
                    .cached
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(entry) = cached.as_ref()
                    && entry.stamp.elapsed() < LIMITS_CACHE_TTL
                {
                    return Ok(self.overlay_runtime(entry.response.clone()));
                }
            }
            let mut inflight = self
                .inflight
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(existing) = inflight.as_ref() {
                LimitsRole::Follower(Arc::clone(existing))
            } else {
                let flight = Arc::new(InFlightLimits::new());
                *inflight = Some(Arc::clone(&flight));
                LimitsRole::Leader(flight)
            }
        };

        match role {
            LimitsRole::Follower(flight) => {
                let response = flight.wait().await.map_err(CoreError::Provider)?;
                Ok(self.overlay_runtime(response))
            }
            LimitsRole::Leader(flight) => {
                let mut guard = InFlightLimitsGuard {
                    cache: self,
                    flight: Arc::clone(&flight),
                    settled: false,
                };
                match probe().await {
                    Ok(response) => {
                        {
                            let mut cached = self
                                .cached
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            *cached = Some(CachedLimits {
                                stamp: Instant::now(),
                                response: response.clone(),
                            });
                        }
                        {
                            let mut inflight = self
                                .inflight
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            if inflight
                                .as_ref()
                                .is_some_and(|cur| Arc::ptr_eq(cur, &flight))
                            {
                                *inflight = None;
                            }
                        }
                        flight.finish(Ok(response.clone()));
                        guard.settled = true;
                        Ok(self.overlay_runtime(response))
                    }
                    Err(err) => {
                        {
                            let mut inflight = self
                                .inflight
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            if inflight
                                .as_ref()
                                .is_some_and(|cur| Arc::ptr_eq(cur, &flight))
                            {
                                *inflight = None;
                            }
                        }
                        flight.finish(Err(err.to_string()));
                        guard.settled = true;
                        Err(err)
                    }
                }
            }
        }
    }

    pub(crate) async fn consume_codex_reset_credit(
        &self,
        config: &ServerConfig,
        home: Option<&Path>,
    ) -> Result<ConsumeResetCreditResponse, CoreError> {
        let mut pending = self.codex_reset_key.lock().await;
        let idempotency_key = pending
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        *pending = Some(idempotency_key.clone());

        let outcome =
            match consume_codex_reset_credit_rpc(&config.providers.codex_bin, &idempotency_key)
                .await
            {
                Ok(outcome) => {
                    *pending = None;
                    outcome
                }
                Err(CodexResetError::Settled(msg)) => {
                    *pending = None;
                    return Err(CoreError::Provider(msg));
                }
                Err(CodexResetError::Timeout(msg)) => {
                    // Keep pending idempotency key so a user retry is idempotent.
                    return Err(CoreError::Provider(msg));
                }
            };
        drop(pending);

        if outcome == "reset" {
            let mut map = self
                .runtime
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            map.remove(&ProviderId::Codex);
        }
        let limits = self.fetch(config, home, true).await;
        let message = match outcome.as_str() {
            "reset" => "リセットを適用しました。上限枠が回復しました。",
            "nothingToReset" => "現在リセットが必要な上限枠はありません。",
            "noCredit" => "利用可能なリセットクレジットがありません。",
            "alreadyRedeemed" => "このリセットクレジットは既に使用済みです。",
            _ => "リセットクレジットの処理が完了しました。",
        }
        .to_owned();

        Ok(ConsumeResetCreditResponse {
            outcome,
            message,
            limits,
        })
    }

    pub(super) fn overlay_runtime(&self, mut response: UsageLimitsResponse) -> UsageLimitsResponse {
        let now = Utc::now();
        let active = active_runtime_limits(&self.runtime, now);
        if active.is_empty() {
            return response;
        }
        for entry in &mut response.providers {
            let Some(pid) = parse_provider_key(&entry.provider) else {
                continue;
            };
            if let Some(rt) = active.get(&pid)
                && entry.windows.is_empty()
            {
                entry.status = LimitStatus::Ok;
                entry.source = LimitSource::Runtime;
                entry.checked_at = iso(rt.recorded_at);
                entry.message = Some(rt.message.clone());
                entry.windows = vec![runtime_window(rt)];
            }
        }
        response
    }
}

fn active_runtime_limits(
    store: &StdMutex<HashMap<ProviderId, RuntimeRateLimit>>,
    now: DateTime<Utc>,
) -> HashMap<ProviderId, RuntimeRateLimit> {
    let mut map = store
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.retain(|_, entry| match entry.resets_at {
        Some(resets) => resets > now,
        None => now - entry.recorded_at < Duration::minutes(15),
    });
    map.clone()
}

fn runtime_window(rt: &RuntimeRateLimit) -> UsageLimitWindow {
    UsageLimitWindow {
        id: "runtime".into(),
        kind: WindowKind::Session,
        label: "レート制限中".into(),
        used_percent: 100.0,
        remaining_percent: 0.0,
        window_duration_mins: None,
        resets_at: rt.resets_at.map(iso),
    }
}

async fn probe_all(
    config: &ServerConfig,
    home: Option<&Path>,
    runtime: &StdMutex<HashMap<ProviderId, RuntimeRateLimit>>,
) -> UsageLimitsResponse {
    let now = Utc::now();
    let checked_at = iso(now);
    let mut order = Vec::new();
    let mut seen = HashSet::new();
    for provider in &config.enabled_providers {
        if *provider != ProviderId::Mock && seen.insert(provider.clone()) {
            order.push(provider.clone());
        }
    }

    let wants_claude = order.contains(&ProviderId::Claude);
    let wants_codex = order.contains(&ProviderId::Codex);
    let wants_antigravity = order.contains(&ProviderId::Antigravity);
    let claude_bin = config.providers.claude_bin.clone();
    let codex_bin = config.providers.codex_bin.clone();
    let home_owned = home.map(Path::to_path_buf);

    let wants_gemini = config.computer_use_enabled
        || order.contains(&ProviderId::GeminiWeb)
        || order.contains(&ProviderId::GeminiApp);
    let (claude_res, codex_res, antigravity_res, gemini) = tokio::join!(
        async {
            if wants_claude {
                Some(probe_claude(&claude_bin, now).await)
            } else {
                None
            }
        },
        async {
            if wants_codex {
                Some(probe_codex(&codex_bin, home_owned.as_deref(), now).await)
            } else {
                None
            }
        },
        async {
            if wants_antigravity {
                Some(probe_antigravity(&config.providers.antigravity_bin, now).await)
            } else {
                None
            }
        },
        async {
            if wants_gemini {
                Some(super::gemini::probe(config, now).await)
            } else {
                None
            }
        },
    );

    let active_rt = active_runtime_limits(runtime, now);
    let mut providers = Vec::with_capacity(order.len());
    for provider in order {
        let mut item = match provider.clone() {
            ProviderId::Claude => claude_res.clone().unwrap_or_else(|| {
                unavailable(provider.clone(), now, "Claude CLI の確認に失敗しました")
            }),
            ProviderId::Codex => codex_res.clone().unwrap_or_else(|| {
                unavailable(provider.clone(), now, "Codex CLI の確認に失敗しました")
            }),
            ProviderId::Antigravity => antigravity_res.clone().unwrap_or_else(|| {
                unavailable(
                    provider.clone(),
                    now,
                    "Antigravity CLI の確認に失敗しました",
                )
            }),
            ProviderId::OpenCode => ProviderUsageLimits {
                provider: provider_key(provider.clone()).into(),
                label: provider_label(provider.clone()).into(),
                plan: None,
                status: LimitStatus::Unsupported,
                source: LimitSource::None,
                checked_at: checked_at.clone(),
                message: Some(
                    "OpenCode はローカルモデル・外部プロバイダー経由のため上限照会に非対応です。"
                        .into(),
                ),
                reset_credits: None,
                windows: Vec::new(),
            },
            ProviderId::Unknown(_)
            | ProviderId::GeminiApp
            | ProviderId::GeminiWeb
            | ProviderId::Mock => continue,
        };
        if provider != ProviderId::Antigravity
            && item.windows.is_empty()
            && let Some(rt) = active_rt.get(&provider)
        {
            item.status = LimitStatus::Ok;
            item.source = LimitSource::Runtime;
            item.checked_at = iso(rt.recorded_at);
            item.message = Some(rt.message.clone());
            item.windows = vec![runtime_window(rt)];
        }
        providers.push(item);
    }

    providers.extend(gemini);
    UsageLimitsResponse {
        checked_at,
        providers,
    }
}
