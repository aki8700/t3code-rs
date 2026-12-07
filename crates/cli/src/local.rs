use crate::CliResult;
use std::{
    collections::HashSet,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};
use t3_core::{DbStats, OrchModelStat, ServerConfig, Store};
use t3_store::SqliteStore;

/// Reports worktree directories that no thread references, and removes them with `apply`.
/// Best-effort: a missing worktrees directory or a failed removal never fails the command.
/// Git keeps its own registry of worktrees, so `git worktree prune` in the source repo
/// is still needed afterwards to drop stale metadata.
pub(super) async fn gc_orphan_worktrees(store: &SqliteStore, worktrees_dir: &Path, apply: bool) {
    let entries = match fs::read_dir(worktrees_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return,
        Err(error) => {
            eprintln!(
                "Skipped worktree gc in {}: {error}",
                worktrees_dir.display()
            );
            return;
        }
    };
    let threads = match store.list_threads(None, true, usize::MAX).await {
        Ok(threads) => threads,
        Err(error) => {
            eprintln!("Skipped worktree gc: {error}");
            return;
        }
    };
    let referenced: HashSet<PathBuf> = threads
        .iter()
        .filter_map(|thread| thread.worktree_path.as_deref().map(canonical_or_self))
        .collect();
    let orphans: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .filter(|path| !referenced.contains(&canonical_or_self(path)))
        .collect();
    if orphans.is_empty() {
        println!("No orphan worktrees in {}", worktrees_dir.display());
        return;
    }
    for path in &orphans {
        if apply {
            match fs::remove_dir_all(path) {
                Ok(()) => println!("Removed orphan worktree {}", path.display()),
                Err(error) => eprintln!(
                    "Could not remove orphan worktree {}: {error}",
                    path.display()
                ),
            }
        } else {
            println!("Orphan worktree {}", path.display());
        }
    }
    if !apply {
        println!(
            "Run with --apply to remove {} orphan worktree(s).",
            orphans.len()
        );
    }
}

pub(super) fn canonical_or_self(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

pub(super) fn local_config(data_dir: Option<PathBuf>) -> ServerConfig {
    let mut cfg = ServerConfig::default();
    if let Some(dir) = data_dir {
        cfg.data_dir = dir;
    }
    cfg
}

pub(super) fn local_store(data_dir: Option<PathBuf>) -> CliResult<SqliteStore> {
    let cfg = local_config(data_dir);
    t3_core::create_private_dir(&cfg.data_dir)?;
    Ok(SqliteStore::open(cfg.db_path(), cfg.storage)?)
}

pub(super) fn print_stats(models: &[OrchModelStat], db: &DbStats) {
    println!(
        "{:<14} {:<32} {:>7} {:>7} {:>7} {:>9} {:>10} {:>12} {:>12} {:>12} {:>12} {:>12}",
        "Provider",
        "Model",
        "Runs",
        "Done",
        "Failed",
        "Success",
        "Avg ms",
        "Input tokens",
        "Out tokens",
        "Cache read",
        "Cache write",
        "Reasoning"
    );
    for row in models {
        println!(
            "{:<14} {:<32} {:>7} {:>7} {:>7} {:>8.1}% {:>10.0} {:>12} {:>12} {:>12} {:>12} {:>12}",
            row.provider.as_str(),
            row.model,
            row.total_runs,
            row.completed_runs,
            row.failed_runs,
            row.success_rate * 100.0,
            row.avg_duration_ms,
            row.total_input_tokens,
            row.total_output_tokens,
            row.total_cache_read_tokens,
            row.total_cache_creation_tokens,
            row.total_reasoning_tokens
        );
    }
    println!();
    for (label, count) in [
        ("Database bytes", db.db_size_bytes),
        ("Threads", db.threads_count),
        ("Runs", db.runs_count),
        ("Items", db.turn_items_count),
        ("Raw payload bytes", db.raw_payload_bytes),
        ("Stored payload bytes", db.stored_payload_bytes),
        ("Deduplicated blobs", db.dedup_blobs_count),
        ("Attachments", db.attachments_count),
    ] {
        println!("{label:<24} {count:>12}");
    }
    println!(
        "{:<24} {:>12.2}",
        "Stored / raw ratio", db.compression_ratio
    );
}
