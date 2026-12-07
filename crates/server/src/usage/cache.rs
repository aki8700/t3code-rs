use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, BufReader},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration as StdDuration, Instant, SystemTime},
};

use chrono::{DateTime, Duration, Utc};
use t3_core::{CoreError, CoreResult, ProviderId};
use tokio::sync::Notify;

#[cfg(unix)]
use super::transcript_open_flags;
use super::{
    Sample, SessionContextUsage, UsageResponse,
    aggregate::aggregate,
    codex::find_codex_session_file,
    local_runs::{LocalRun, read_local_runs},
    session::{find_antigravity_session_file, find_claude_session_file, read_session_transcript},
    transcript::parse_transcript,
};

const SNAPSHOT_TTL: StdDuration = StdDuration::from_secs(15);
const SESSION_CTX_CACHE_MAX: usize = 256;
const SESSION_CTX_MISS_TTL: StdDuration = StdDuration::from_secs(10);

enum CachedSessionContext {
    Hit {
        path: PathBuf,
        modified: Option<SystemTime>,
        len: u64,
        usage: Option<SessionContextUsage>,
    },
    Miss {
        at: Instant,
    },
}

struct InFlightScan {
    notify: Notify,
    outcome: Mutex<Option<Result<(), String>>>,
}

impl InFlightScan {
    fn new() -> Self {
        Self {
            notify: Notify::new(),
            outcome: Mutex::new(None),
        }
    }

    fn finish(&self, res: Result<(), String>) {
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

    async fn wait(&self) -> Result<(), String> {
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

struct InFlightScanGuard {
    cache: Arc<Mutex<UsageScanCache>>,
    flight: Arc<InFlightScan>,
    settled: bool,
}

impl Drop for InFlightScanGuard {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        let mut guard = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard
            .inflight
            .as_ref()
            .is_some_and(|cur| Arc::ptr_eq(cur, &self.flight))
        {
            guard.inflight = None;
        }
        drop(guard);
        self.flight.finish(Err("usage scan cancelled".into()));
    }
}

pub(super) struct ScanOutput {
    pub(super) seen: HashSet<PathBuf>,
    pub(super) updated_files: HashMap<PathBuf, CachedFile>,
    pub(super) scanned_at: DateTime<Utc>,
    pub(super) runs: Vec<LocalRun>,
}

#[derive(Default)]
pub(crate) struct UsageScanCache {
    files: HashMap<PathBuf, CachedFile>,
    snapshot: Option<UsageSnapshot>,
    session_ctx: HashMap<(ProviderId, String), CachedSessionContext>,
    inflight: Option<Arc<InFlightScan>>,
}

impl UsageScanCache {
    pub(crate) fn session_context_usage(
        &mut self,
        home: Option<&Path>,
        provider: ProviderId,
        session_id: &str,
    ) -> Option<SessionContextUsage> {
        let home = home?;
        if session_id.is_empty()
            || session_id.len() > 128
            || !session_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        {
            return None;
        }
        let key = (provider.clone(), session_id.to_owned());
        if let Some(entry) = self.session_ctx.get(&key) {
            match entry {
                CachedSessionContext::Hit {
                    path,
                    modified,
                    len,
                    usage,
                } => {
                    if let Ok(meta) = fs::symlink_metadata(path)
                        && meta.is_file()
                        && meta.modified().ok() == *modified
                        && meta.len() == *len
                    {
                        return *usage;
                    }
                }
                CachedSessionContext::Miss { at } => {
                    if at.elapsed() < SESSION_CTX_MISS_TTL {
                        return None;
                    }
                }
            }
        }
        let path = match provider {
            ProviderId::Claude => find_claude_session_file(home, session_id),
            ProviderId::Codex => find_codex_session_file(home, session_id),
            ProviderId::Antigravity => find_antigravity_session_file(home, session_id),
            _ => None,
        };
        if self.session_ctx.len() >= SESSION_CTX_CACHE_MAX && !self.session_ctx.contains_key(&key) {
            self.session_ctx.clear();
        }
        let Some(path) = path else {
            self.session_ctx
                .insert(key, CachedSessionContext::Miss { at: Instant::now() });
            return None;
        };
        let meta = fs::symlink_metadata(&path).ok()?;
        if !meta.is_file() {
            return None;
        }
        let usage = read_session_transcript(&path, provider);
        self.session_ctx.insert(
            key,
            CachedSessionContext::Hit {
                path,
                modified: meta.modified().ok(),
                len: meta.len(),
                usage,
            },
        );
        usage
    }
}

pub(super) struct CachedFile {
    pub(super) modified: Option<SystemTime>,
    pub(super) len: u64,
    pub(super) provider: ProviderId,
    pub(super) samples: Vec<Sample>,
}

struct UsageSnapshot {
    scanned_at: DateTime<Utc>,
    stamp: Instant,
    runs: Vec<LocalRun>,
    reports: HashMap<(u32, i32), UsageResponse>,
}

enum FlightRole {
    Hit(UsageResponse),
    Leader {
        flight: Arc<InFlightScan>,
        known_files: HashMap<PathBuf, (Option<SystemTime>, u64)>,
    },
    Follower(Arc<InFlightScan>),
}

impl UsageScanCache {
    fn snapshot_report(&mut self, days: u32, offset: i32) -> Option<UsageResponse> {
        let snapshot = self.snapshot.as_mut()?;
        Some(
            snapshot
                .reports
                .entry((days, offset))
                .or_insert_with(|| {
                    aggregate(
                        days,
                        offset,
                        snapshot.scanned_at,
                        self.files.values(),
                        &snapshot.runs,
                    )
                })
                .clone(),
        )
    }

    pub(super) async fn report_singleflight(
        cache: &Arc<Mutex<UsageScanCache>>,
        home: Option<&Path>,
        db: &Path,
        days: u32,
        offset: i32,
        refresh: bool,
    ) -> CoreResult<UsageResponse> {
        let home = home.map(Path::to_path_buf);
        let db = db.to_path_buf();
        Self::report_singleflight_with(cache, days, offset, refresh, move |known_files| {
            scan_usage_sources(home.as_deref(), &db, &known_files)
        })
        .await
    }

    pub(super) async fn report_singleflight_with<F>(
        cache: &Arc<Mutex<UsageScanCache>>,
        days: u32,
        offset: i32,
        refresh: bool,
        scan_fn: F,
    ) -> CoreResult<UsageResponse>
    where
        F: FnOnce(HashMap<PathBuf, (Option<SystemTime>, u64)>) -> CoreResult<ScanOutput>
            + Send
            + 'static,
    {
        let role = {
            let mut guard = cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !refresh
                && guard
                    .snapshot
                    .as_ref()
                    .is_some_and(|snapshot| snapshot.stamp.elapsed() < SNAPSHOT_TTL)
                && let Some(report) = guard.snapshot_report(days, offset)
            {
                FlightRole::Hit(report)
            } else if let Some(flight) = guard.inflight.as_ref() {
                FlightRole::Follower(Arc::clone(flight))
            } else {
                let flight = Arc::new(InFlightScan::new());
                guard.inflight = Some(Arc::clone(&flight));
                let known_files = guard
                    .files
                    .iter()
                    .map(|(path, cached)| (path.clone(), (cached.modified, cached.len)))
                    .collect();
                FlightRole::Leader {
                    flight,
                    known_files,
                }
            }
        };

        match role {
            FlightRole::Hit(report) => Ok(report),
            FlightRole::Follower(flight) => {
                flight.wait().await.map_err(CoreError::Internal)?;
                let mut guard = cache
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.snapshot_report(days, offset).ok_or_else(|| {
                    CoreError::Internal("usage snapshot missing after single-flight scan".into())
                })
            }
            FlightRole::Leader {
                flight,
                known_files,
            } => {
                let mut inflight_guard = InFlightScanGuard {
                    cache: Arc::clone(cache),
                    flight: Arc::clone(&flight),
                    settled: false,
                };
                let joined = tokio::task::spawn_blocking(move || scan_fn(known_files)).await;
                let scan_res = match joined {
                    Ok(res) => res,
                    Err(join_err) => Err(CoreError::Internal(join_err.to_string())),
                };
                match scan_res {
                    Ok(output) => {
                        let response = {
                            let mut guard = cache
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            guard.files.retain(|path, _| output.seen.contains(path));
                            guard.files.extend(output.updated_files);
                            guard.snapshot = Some(UsageSnapshot {
                                scanned_at: output.scanned_at,
                                runs: output.runs,
                                stamp: Instant::now(),
                                reports: HashMap::new(),
                            });
                            if guard
                                .inflight
                                .as_ref()
                                .is_some_and(|cur| Arc::ptr_eq(cur, &flight))
                            {
                                guard.inflight = None;
                            }
                            guard.snapshot_report(days, offset).ok_or_else(|| {
                                CoreError::Internal("usage snapshot missing after refresh".into())
                            })
                        };
                        match response {
                            Ok(report) => {
                                flight.finish(Ok(()));
                                inflight_guard.settled = true;
                                Ok(report)
                            }
                            Err(err) => {
                                flight.finish(Err(err.to_string()));
                                inflight_guard.settled = true;
                                Err(err)
                            }
                        }
                    }
                    Err(err) => {
                        let mut guard = cache
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if guard
                            .inflight
                            .as_ref()
                            .is_some_and(|cur| Arc::ptr_eq(cur, &flight))
                        {
                            guard.inflight = None;
                        }
                        drop(guard);
                        flight.finish(Err(err.to_string()));
                        inflight_guard.settled = true;
                        Err(err)
                    }
                }
            }
        }
    }
}

pub(super) fn scan_usage_sources(
    home: Option<&Path>,
    db: &Path,
    known_files: &HashMap<PathBuf, (Option<SystemTime>, u64)>,
) -> CoreResult<ScanOutput> {
    let mut seen = HashSet::new();
    let mut updated_files = HashMap::new();
    if let Some(home) = home {
        scan(
            home,
            ".claude",
            "projects",
            ProviderId::Claude,
            known_files,
            &mut seen,
            &mut updated_files,
        );
        scan(
            home,
            ".codex",
            "sessions",
            ProviderId::Codex,
            known_files,
            &mut seen,
            &mut updated_files,
        );
    }
    let scanned_at = Utc::now();
    let runs = read_local_runs(db, scanned_at - Duration::days(90))?;
    Ok(ScanOutput {
        seen,
        updated_files,
        scanned_at,
        runs,
    })
}

fn scan(
    home: &Path,
    config: &str,
    transcripts: &str,
    provider: ProviderId,
    known_files: &HashMap<PathBuf, (Option<SystemTime>, u64)>,
    seen: &mut HashSet<PathBuf>,
    updated_files: &mut HashMap<PathBuf, CachedFile>,
) {
    let config = home.join(config);
    if fs::symlink_metadata(&config).is_ok_and(|metadata| metadata.is_dir()) {
        scan_directory(
            config.join(transcripts),
            provider,
            known_files,
            seen,
            updated_files,
        );
    }
}

fn scan_directory(
    root: PathBuf,
    provider: ProviderId,
    known_files: &HashMap<PathBuf, (Option<SystemTime>, u64)>,
    seen: &mut HashSet<PathBuf>,
    updated_files: &mut HashMap<PathBuf, CachedFile>,
) {
    let mut directories = vec![root];
    while let Some(path) = directories.pop() {
        if !fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir()) {
            continue;
        }
        let Ok(entries) = fs::read_dir(path) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                directories.push(path);
            } else if kind.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension == "jsonl")
                && scan_file(&path, provider.clone(), known_files, updated_files).is_ok()
            {
                seen.insert(path);
            }
        }
    }
}

fn scan_file(
    path: &Path,
    provider: ProviderId,
    known_files: &HashMap<PathBuf, (Option<SystemTime>, u64)>,
    updated_files: &mut HashMap<PathBuf, CachedFile>,
) -> io::Result<()> {
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(transcript_open_flags()?);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a regular transcript",
        ));
    }
    let modified = metadata.modified().ok();
    let len = metadata.len();
    if known_files
        .get(path)
        .is_some_and(|&(cached_modified, cached_len)| {
            cached_modified == modified && cached_len == len
        })
    {
        return Ok(());
    }
    let samples = parse_transcript(BufReader::new(file), provider.clone())?;
    updated_files.insert(
        path.to_owned(),
        CachedFile {
            modified,
            len,
            provider,
            samples,
        },
    );
    Ok(())
}
