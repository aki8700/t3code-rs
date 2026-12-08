use serde_json::Value;
use std::fmt::Write as _;
use t3_core::DiffSummary;

pub(super) fn format_threads_table(value: &Value) -> String {
    let Some(rows) = value.as_array() else {
        return format!("{value}\n");
    };
    if rows.is_empty() {
        return "No threads.\n".into();
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<36}  {:<12}  {:<24}  {:<19}  Title",
        "ID", "Status", "Model", "Updated"
    );
    for row in rows {
        let id = row["id"].as_str().unwrap_or("-");
        let status = row["status"].as_str().unwrap_or("-");
        let model = format_model_label(&row["model_selection"]);
        let updated = format_timestamp(row["updated_at"].as_str().unwrap_or("-"));
        let raw_title = row["title"].as_str().unwrap_or("");
        let title = if row["archived"].as_bool() == Some(true) {
            format!("{} (archived)", truncate_single_line(raw_title, 40))
        } else {
            truncate_single_line(raw_title, 50)
        };
        let _ = writeln!(
            out,
            "{:<36}  {:<12}  {:<24}  {:<19}  {}",
            truncate_single_line(id, 36),
            truncate_single_line(status, 12),
            truncate_single_line(&model, 24),
            updated,
            title
        );
    }
    out
}

pub(super) fn format_model_label(selection: &Value) -> String {
    let provider = selection["provider"].as_str().unwrap_or("");
    let model = selection["model"].as_str().unwrap_or("");
    match (provider.is_empty(), model.is_empty()) {
        (true, true) => "-".into(),
        (true, false) => model.into(),
        (false, true) => provider.into(),
        (false, false) => format!("{provider}/{model}"),
    }
}

pub(super) fn format_limits_table(value: &Value) -> String {
    let Some(providers) = value["providers"].as_array() else {
        return format!("{value}\n");
    };
    if providers.is_empty() {
        return "No provider limits.\n".into();
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<14}  {:<12}  {:<12}  {:<20}  {:>7}  {:>7}  Resets / Note",
        "Provider", "Plan", "Status", "Window", "Used", "Left"
    );
    for provider in providers {
        let label = provider["label"]
            .as_str()
            .or_else(|| provider["provider"].as_str())
            .unwrap_or("-");
        let plan = provider["plan"].as_str().unwrap_or("-");
        let status = provider["status"].as_str().unwrap_or("-");
        let message = provider["message"].as_str().unwrap_or("");
        let windows = provider["windows"].as_array();
        match windows {
            Some(windows) if !windows.is_empty() => {
                for (index, window) in windows.iter().enumerate() {
                    let window_label = window["label"].as_str().unwrap_or("-");
                    let used = format_percent(window["used_percent"].as_f64());
                    let left = format_percent(window["remaining_percent"].as_f64());
                    let resets = window["resets_at"]
                        .as_str()
                        .map(format_timestamp)
                        .unwrap_or_else(|| "-".into());
                    let note = if index == 0 && !message.is_empty() && resets == "-" {
                        truncate_single_line(message, 40)
                    } else {
                        resets
                    };
                    let _ = writeln!(
                        out,
                        "{:<14}  {:<12}  {:<12}  {:<20}  {:>7}  {:>7}  {}",
                        truncate_single_line(if index == 0 { label } else { "" }, 14),
                        truncate_single_line(if index == 0 { plan } else { "" }, 12),
                        truncate_single_line(if index == 0 { status } else { "" }, 12),
                        truncate_single_line(window_label, 20),
                        used,
                        left,
                        note
                    );
                }
            }
            _ => {
                let note = if message.is_empty() {
                    "-".into()
                } else {
                    truncate_single_line(message, 40)
                };
                let _ = writeln!(
                    out,
                    "{:<14}  {:<12}  {:<12}  {:<20}  {:>7}  {:>7}  {}",
                    truncate_single_line(label, 14),
                    truncate_single_line(plan, 12),
                    truncate_single_line(status, 12),
                    "-",
                    "-",
                    "-",
                    note
                );
            }
        }
    }
    out
}

pub(super) fn format_percent(value: Option<f64>) -> String {
    match value {
        Some(pct) => format!("{pct:.0}%"),
        None => "-".into(),
    }
}

fn sanitize_single_line(input: &str) -> String {
    let sanitized: String = input
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    sanitized.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn format_timestamp(ts: &str) -> String {
    let clean = sanitize_single_line(ts);
    if clean.len() >= 19 && clean.is_ascii() {
        clean[..19].replace('T', " ")
    } else {
        truncate_single_line(&clean, 19)
    }
}

pub(super) fn truncate_single_line(input: &str, max_chars: usize) -> String {
    let collapsed = sanitize_single_line(input);
    let count = collapsed.chars().count();
    if count <= max_chars {
        return collapsed;
    }
    if max_chars <= 3 {
        return collapsed.chars().take(max_chars).collect();
    }
    let prefix: String = collapsed.chars().take(max_chars - 3).collect();
    format!("{prefix}...")
}

pub(super) fn format_diff_output(diff: &DiffSummary, include_patch: bool) -> String {
    let mut out = String::new();
    if !diff.git_managed {
        let _ = writeln!(out, "Workspace is not managed by Git.");
        return out;
    }
    let branch = diff.branch.as_deref().unwrap_or("-");
    if diff.clean || diff.files.is_empty() {
        let _ = writeln!(out, "Workspace clean (branch: {branch}).");
        return out;
    }
    let _ = writeln!(
        out,
        "Branch: {}  Files: {}  +{} -{}",
        branch,
        diff.files.len(),
        diff.total_additions,
        diff.total_deletions
    );
    let _ = writeln!(out, "{:<10}  {:>6}  {:>6}  Path", "Status", "+Add", "-Del");
    for file in &diff.files {
        let adds = format!("+{}", file.additions);
        let dels = format!("-{}", file.deletions);
        let _ = writeln!(
            out,
            "{:<10}  {:>6}  {:>6}  {}",
            truncate_single_line(&file.status, 10),
            adds,
            dels,
            file.path
        );
    }
    if include_patch {
        for file in &diff.files {
            if file.patch.is_empty() {
                continue;
            }
            let _ = writeln!(out, "\n--- {} ({}) ---", file.path, file.status);
            out.push_str(&file.patch);
            if !file.patch.ends_with('\n') {
                out.push('\n');
            }
        }
    }
    out
}

pub(super) fn merge_has_conflict(value: &Value) -> bool {
    value["merged"].as_bool() != Some(true)
        || value["conflict_files"]
            .as_array()
            .is_some_and(|files| !files.is_empty())
}

pub(super) fn format_merge_result(value: &Value) -> String {
    let mut out = String::new();
    let merged = value["merged"].as_bool().unwrap_or(false);
    let branch = value["branch"].as_str().unwrap_or("-");
    let child_id = value["child_thread_id"].as_str().unwrap_or("-");
    let summary = value["summary"].as_str().unwrap_or("");
    let cleaned_up = value["cleaned_up"].as_bool().unwrap_or(false);
    let conflicts: Vec<&str> = value["conflict_files"]
        .as_array()
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    if merged && conflicts.is_empty() {
        let _ = writeln!(out, "Merged branch {branch} (child {child_id})");
        if !summary.is_empty() {
            let _ = writeln!(out, "Summary: {summary}");
        }
        let _ = writeln!(
            out,
            "Cleanup: {}",
            if cleaned_up { "cleaned up" } else { "retained" }
        );
    } else {
        let _ = writeln!(out, "Merge conflict on branch {branch} (child {child_id})");
        if !summary.is_empty() {
            let _ = writeln!(out, "Summary: {summary}");
        }
        if !conflicts.is_empty() {
            let _ = writeln!(out, "Conflict files:");
            for path in conflicts {
                let _ = writeln!(out, "  - {path}");
            }
        }
    }
    out
}

pub(super) fn format_monitor_table(value: &Value) -> String {
    let active_runs = value["active_runs"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let pending_requests = value["pending_requests"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let queued_threads = value["queued_thread_ids"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let active_shells = value["active_shells"].as_u64().unwrap_or(0);

    let mut out = String::new();
    let _ = writeln!(
        out,
        "Active runs: {}  Pending approvals: {}  Queued threads: {}  Active shells: {}",
        active_runs.len(),
        pending_requests.len(),
        queued_threads.len(),
        active_shells
    );

    if !active_runs.is_empty() {
        let _ = writeln!(out, "\nActive runs:");
        let _ = writeln!(
            out,
            "{:<36}  {:<36}  {:<12}  {:<24}  {:>7}  Title",
            "Thread", "Run", "Status", "Model", "Pending"
        );
        for run in active_runs {
            let thread_id = run["thread_id"].as_str().unwrap_or("-");
            let run_id = run["run_id"].as_str().unwrap_or("-");
            let status = run["status"].as_str().unwrap_or("-");
            let model = format_model_label(&run["model_selection"]);
            let pending = run["pending_count"].as_u64().unwrap_or(0);
            let title = truncate_single_line(run["title"].as_str().unwrap_or(""), 40);
            let _ = writeln!(
                out,
                "{:<36}  {:<36}  {:<12}  {:<24}  {:>7}  {}",
                truncate_single_line(thread_id, 36),
                truncate_single_line(run_id, 36),
                truncate_single_line(status, 12),
                truncate_single_line(&model, 24),
                pending,
                title
            );
        }
    }

    if !pending_requests.is_empty() {
        let _ = writeln!(out, "\nPending approvals:");
        let _ = writeln!(
            out,
            "{:<36}  {:<36}  {:<16}  {:<19}  Title",
            "Request", "Thread", "Kind", "Created"
        );
        for req in pending_requests {
            let id = req["id"].as_str().unwrap_or("-");
            let thread_id = req["thread_id"].as_str().unwrap_or("-");
            let kind = req["kind"].as_str().unwrap_or("-");
            let created = format_timestamp(req["created_at"].as_str().unwrap_or("-"));
            let title = truncate_single_line(req["title"].as_str().unwrap_or(""), 44);
            let _ = writeln!(
                out,
                "{:<36}  {:<36}  {:<16}  {:<19}  {}",
                truncate_single_line(id, 36),
                truncate_single_line(thread_id, 36),
                truncate_single_line(kind, 16),
                created,
                title
            );
        }
    }

    if !queued_threads.is_empty() {
        let _ = writeln!(out, "\nQueued threads:");
        for thread_id in queued_threads {
            let label = thread_id.as_str().unwrap_or("-");
            let _ = writeln!(out, "  - {label}");
        }
    }

    out
}
