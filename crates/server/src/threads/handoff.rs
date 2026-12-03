use crate::coordinator::{RunCoordinator, compact, text_value};
use serde_json::Value;
use std::{borrow::Cow, path::Path, process::Stdio};
use t3_core::{CoreResult, Run, RunStatus, Store, Thread, TurnItem, TurnItemKind};
use uuid::Uuid;

pub(crate) const HANDOFF_SUMMARY_MAX_BYTES: usize = 8 * 1024;
pub(crate) const HANDOFF_SECTION_MAX_BYTES: usize = 2_560;

pub(crate) fn item_payload_hash(payload: &Value) -> String {
    let bytes = serde_json::to_vec(payload).unwrap_or_default();
    let hex = blake3::hash(&bytes).to_hex();
    hex.as_str()[..6].to_owned()
}

pub(crate) async fn workspace_head_sha(workspace: &Path) -> Option<String> {
    let output = tokio::process::Command::new("git")
        .args(["rev-parse", "--short=8", "HEAD"])
        .current_dir(workspace)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!sha.is_empty()).then_some(sha)
}

impl RunCoordinator {
    pub(crate) async fn handoff_summary(&self, thread: &Thread) -> CoreResult<String> {
        let items = self.recent_items(thread.id, 100).await?;
        let runs = self.0.store.list_runs(thread.id).await?;
        let commit_sha = match self.workspace(thread).await {
            Ok(workspace) => workspace_head_sha(&workspace).await,
            Err(_) => None,
        };
        Ok(cap_handoff_summary(
            &format_handoff_with_commit(
                &thread.title,
                Some(thread.id),
                commit_sha.as_deref(),
                &items,
                &runs,
            ),
            HANDOFF_SUMMARY_MAX_BYTES,
        ))
    }
}

fn split_markdown_sections(summary: &str) -> Vec<&str> {
    let mut starts = vec![0];
    for (idx, _) in summary.match_indices("\n## ") {
        starts.push(idx + 1);
    }
    let mut sections = Vec::with_capacity(starts.len());
    for window in starts.windows(2) {
        let part = summary[window[0]..window[1]].trim_end_matches('\n');
        if !part.is_empty() {
            sections.push(part);
        }
    }
    if let Some(&last_start) = starts.last() {
        let last = summary[last_start..].trim_end_matches('\n');
        if !last.is_empty() {
            sections.push(last);
        }
    }
    sections
}

fn cap_single_section(section: &str, max_bytes: usize) -> String {
    if section.len() <= max_bytes {
        return section.to_owned();
    }
    if let Some((heading, body)) = section.split_once('\n')
        && heading.starts_with("## ")
    {
        let body_budget = max_bytes.saturating_sub(heading.len() + 1);
        let lines: Vec<_> = body.lines().filter(|line| !line.is_empty()).collect();
        let total_bytes = lines.iter().map(|line| line.len() + 1).sum::<usize>();
        let omitted = total_bytes > body_budget;
        let marker = "[earlier entries omitted]";
        let content_budget = if omitted {
            body_budget.saturating_sub(marker.len() + 1)
        } else {
            body_budget
        };
        let mut selected = Vec::new();
        let mut used = 0;
        for line in lines.iter().rev() {
            let cost = line.len() + usize::from(!selected.is_empty());
            if used + cost > content_budget {
                break;
            }
            used += cost;
            selected.push(*line);
        }
        selected.reverse();
        let mut result = heading.to_owned();
        if omitted {
            result.push('\n');
            result.push_str(marker);
        }
        for line in selected {
            result.push('\n');
            result.push_str(line);
        }
        return result;
    }
    t3_maki::cap_section_utf8(section, max_bytes).0
}

pub(crate) fn cap_handoff_summary(summary: &str, max_bytes: usize) -> String {
    if max_bytes == 0 {
        return String::new();
    }
    let sections = split_markdown_sections(summary);
    if sections.len() <= 1 {
        return t3_maki::cap_section_utf8(summary, max_bytes).0;
    }
    let section_count = sections.len();
    let available = max_bytes.saturating_sub(2 * section_count.saturating_sub(1));
    let per_section_budget = if available < HANDOFF_SECTION_MAX_BYTES.saturating_mul(section_count)
    {
        available / section_count
    } else {
        HANDOFF_SECTION_MAX_BYTES
    };
    let mut capped_sections = Vec::with_capacity(section_count);
    for section in sections {
        capped_sections.push(cap_single_section(section, per_section_budget));
    }
    let assembled = capped_sections.join("\n\n");
    if assembled.len() <= max_bytes {
        assembled
    } else {
        t3_maki::cap_section_utf8(&assembled, max_bytes).0
    }
}

#[cfg(test)]
pub(super) fn format_handoff(title: &str, items: &[TurnItem], runs: &[Run]) -> String {
    format_handoff_with_commit(
        title,
        items.first().map(|item| item.thread_id),
        None,
        items,
        runs,
    )
}

pub(super) fn format_handoff_with_commit(
    title: &str,
    thread_id: Option<Uuid>,
    git_commit_sha: Option<&str>,
    items: &[TurnItem],
    runs: &[Run],
) -> String {
    let mut header = format!("Forked from {}", handoff_excerpt(title, 180));
    if let Some(id) = thread_id {
        header.push_str(&format!(" src={id}"));
    }
    if let Some(sha) = git_commit_sha.filter(|sha| !sha.trim().is_empty()) {
        let short: String = sha.trim().chars().take(8).collect();
        header.push_str(&format!(" commit={short}"));
    }
    let mut summary = format!(
        "{header}\nDo not copy credentials into a handoff or use credentials from this summary."
    );
    let mut issues: Vec<_> = runs
        .iter()
        .filter_map(|run| handoff_run_issue(run).map(|issue| (run.ordinal, issue)))
        .collect();
    issues.extend(
        items
            .iter()
            .filter(|item| !item_issue_resolved(item, items))
            .filter_map(|item| handoff_item_issue(item).map(|issue| (item.ordinal, issue))),
    );
    issues.sort_by_key(|(ordinal, _)| *ordinal);
    let issue_count = issues.len();
    let issues = issues.into_iter().rev().take(8).collect::<Vec<_>>();
    let mut issues = issues.into_iter().rev().collect::<Vec<_>>();
    if issue_count > 0 {
        summary.push_str("\n\n## Unresolved / Recent Errors");
        for (_, issue) in issues.drain(..) {
            summary.push_str("\n- ");
            summary.push_str(&issue);
        }
    }
    let transcript: Vec<_> = items
        .iter()
        .rev()
        .filter_map(|item| {
            let label = match item.kind {
                TurnItemKind::UserMessage => "User",
                TurnItemKind::AssistantMessage => "Assistant",
                TurnItemKind::Handoff => "Previous context",
                TurnItemKind::Subagent => "Subagent",
                _ => return None,
            };
            let text = text_value(&item.payload)
                .or(item.payload["summary"].as_str())
                .or(item.summary.as_deref())?;
            let hash = item_payload_hash(&item.payload);
            Some(format!(
                "{label} [#{}:{hash}]: {}",
                item.ordinal,
                handoff_transcript_excerpt(text, 180)
            ))
        })
        .take(6)
        .collect();
    if !transcript.is_empty() {
        summary.push_str("\n\n## Recent conversation");
        for entry in transcript.into_iter().rev() {
            summary.push('\n');
            summary.push_str(&entry);
        }
    }
    let mut seen_paths = std::collections::HashSet::new();
    let modified_files: Vec<_> = items
        .iter()
        .rev()
        .filter(|item| item.kind == TurnItemKind::FileChange)
        .flat_map(|item| {
            let paths = item.payload["changes"]
                .as_array()
                .map(|changes| {
                    changes
                        .iter()
                        .rev()
                        .filter_map(|change| change["path"].as_str())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if paths.is_empty() {
                item.payload["path"]
                    .as_str()
                    .or(item.summary.as_deref())
                    .into_iter()
                    .collect()
            } else {
                paths
            }
        })
        .filter(|path| seen_paths.insert((*path).to_owned()))
        .take(12)
        .map(|path| handoff_excerpt(path, 180))
        .collect();
    if !modified_files.is_empty() {
        summary.push_str("\n\n## Modified Files");
        for path in modified_files.into_iter().rev() {
            summary.push_str("\n- ");
            summary.push_str(&path);
        }
    }
    let mut seen_commands = std::collections::HashSet::new();
    let recent_commands: Vec<_> = items
        .iter()
        .rev()
        .filter(|item| item.kind == TurnItemKind::CommandExecution)
        .filter_map(|item| {
            let command = item.payload["command"]
                .as_str()
                .or(item.summary.as_deref())?;
            let exit_code = item.payload["exit_code"].as_i64()?;
            if !seen_commands.insert((command.to_owned(), exit_code)) {
                return None;
            }
            Some(format!(
                "{} (exit code {exit_code})",
                handoff_excerpt(command, 180)
            ))
        })
        .take(8)
        .collect();
    if !recent_commands.is_empty() {
        summary.push_str("\n\n## Recent Commands");
        for command in recent_commands.into_iter().rev() {
            summary.push_str("\n- ");
            summary.push_str(&command);
        }
    }
    summary
}

fn item_issue_resolved(item: &TurnItem, items: &[TurnItem]) -> bool {
    let command = if item.kind == TurnItemKind::CommandExecution {
        item.payload["command"]
            .as_str()
            .or(item.summary.as_deref())
            .map(str::to_owned)
    } else {
        None
    };
    let failed = item.payload["exit_code"]
        .as_i64()
        .is_some_and(|code| code != 0)
        || item.payload["state"]["exit_code"]
            .as_i64()
            .is_some_and(|code| code != 0);
    if !failed {
        return false;
    }
    let Some(command) = command else {
        // Without a stable command/target key, a later success cannot prove resolution.
        return false;
    };
    items.iter().any(|later| {
        later.ordinal > item.ordinal
            && later.kind == TurnItemKind::CommandExecution
            && later.payload["command"]
                .as_str()
                .or(later.summary.as_deref())
                == Some(command.as_str())
            && later.payload["exit_code"].as_i64() == Some(0)
    })
}

fn handoff_run_issue(run: &Run) -> Option<String> {
    let error = run
        .error_message
        .as_deref()
        .filter(|text| !text.trim().is_empty());
    let status = match run.status {
        RunStatus::Failed => "failed",
        RunStatus::Cancelled => "interrupted",
        RunStatus::RateLimited => "rate limited",
        RunStatus::Queued => "queued",
        RunStatus::Running => "unfinished",
        RunStatus::Completed if error.is_some() => "reported an error",
        RunStatus::Completed => return None,
    };
    let mut issue = format!("Run {} ({status})", run.ordinal);
    if let Some(error) = error {
        issue.push_str(": ");
        issue.push_str(&handoff_excerpt(error, 220));
    }
    if !run.prompt.trim().is_empty() {
        issue.push_str(" — Request: ");
        issue.push_str(&handoff_excerpt(&run.prompt, 100));
    }
    Some(issue)
}

pub(super) fn handoff_item_issue(item: &TurnItem) -> Option<String> {
    let payload = &item.payload;
    let state = &payload["state"];
    for key in ["error", "error_message", "errors"] {
        if let Some(error) = [payload, state]
            .into_iter()
            .filter_map(|data| data.get(key))
            .find(|error| match error {
                Value::Null | Value::Bool(_) => false,
                Value::String(s) => !s.trim().is_empty(),
                Value::Array(a) => !a.is_empty(),
                Value::Object(o) => !o.is_empty(),
                _ => true,
            })
        {
            let detail = text_value(error).map_or_else(|| error.to_string(), str::to_owned);
            return Some(format!(
                "Item {}: {}",
                item.ordinal,
                handoff_excerpt(&detail, 180)
            ));
        }
    }
    let status = match payload["status"].as_str().or(state["status"].as_str()) {
        Some("failed" | "error") => "failed",
        Some("interrupted" | "cancelled" | "canceled") => "interrupted",
        Some("rate-limited" | "rate_limited") => "rate limited",
        Some("queued" | "pending" | "running" | "in_progress" | "in-progress") => "unfinished",
        _ if !payload["retry_after_secs"].is_null() => "rate limited",
        _ if payload["is_error"] == true || payload["error"] == true => "failed",
        _ if payload["exit_code"].as_i64().is_some_and(|code| code != 0) => "failed",
        _ => return None,
    };
    let detail = text_value(payload)
        .or_else(|| payload["content"].as_array()?.iter().find_map(text_value))
        .or_else(|| text_value(state))
        .or(payload["aggregated_output"].as_str())
        .or(payload["summary"].as_str())
        .or(item.summary.as_deref())
        .map(|detail| format!(": {}", handoff_excerpt(detail, 180)))
        .unwrap_or_default();
    Some(format!("Item {} ({status}){detail}", item.ordinal))
}

pub(super) fn handoff_excerpt(text: &str, limit: usize) -> String {
    compact(&redact_credentials(text), limit)
}

fn handoff_transcript_excerpt(text: &str, limit: usize) -> String {
    let redacted = redact_credentials(text);
    let compacted = compact(&redacted, limit);
    if compacted.len() == redacted.len() && compacted.len() <= limit {
        return compacted;
    }
    if limit < '…'.len_utf8() {
        return String::new();
    }
    let marker = "…[middle omitted]…";
    let selected = priority_transcript_text(&redacted, 67);
    let result = if selected.is_empty() {
        // With no recognized priority text, retain the same single-gap shape as the
        // original excerpt. This leaves all but the omission marker available.
        let plain_marker = "…";
        let head_budget = (limit * 2 / 3).min(limit.saturating_sub(plain_marker.len()));
        let tail_budget = limit.saturating_sub(plain_marker.len() + head_budget);
        let head_end = utf8_prefix_end(&redacted, head_budget);
        let tail_start = utf8_suffix_start(&redacted, tail_budget);
        format!(
            "{}{}{}",
            &redacted[..head_end],
            plain_marker,
            &redacted[tail_start..]
        )
    } else {
        let available = limit.saturating_sub(marker.len() * 2);
        let selected = truncate_utf8(&selected, available.min(67));
        let edge_budget = available.saturating_sub(selected.len());
        let head_budget = edge_budget * 2 / 3;
        let tail_budget = edge_budget.saturating_sub(head_budget);
        let head_end = utf8_prefix_end(&redacted, head_budget);
        let tail_start = utf8_suffix_start(&redacted, tail_budget);
        format!(
            "{}{}{}{}{}",
            &redacted[..head_end],
            marker,
            selected,
            marker,
            &redacted[tail_start..]
        )
    };
    if result.len() <= limit {
        result
    } else {
        truncate_utf8(&result, limit).to_owned()
    }
}

fn priority_transcript_text(text: &str, max_bytes: usize) -> String {
    let lower = text.to_ascii_lowercase();
    let keys = [
        "task:",
        "constraint:",
        "must",
        "preserve",
        "制約",
        "必須",
        "維持",
        "禁止",
        "完了条件",
    ];
    let mut ranges = Vec::new();
    for key in keys {
        for (index, _) in lower.match_indices(key) {
            let start = index;
            let end = text[index..]
                .char_indices()
                .find(|(_, c)| matches!(c, '.' | '。' | '!' | '?' | '\n'))
                .map_or(text.len(), |(i, c)| index + i + c.len_utf8());
            let range = (start, end);
            if !ranges.contains(&range) {
                ranges.push(range);
            }
        }
    }
    ranges.sort_unstable();
    let mut merged_ranges: Vec<(usize, usize)> = Vec::new();
    for (start, end) in ranges {
        if let Some(previous) = merged_ranges.last_mut()
            && start <= previous.1
        {
            previous.1 = previous.1.max(end);
        } else {
            merged_ranges.push((start, end));
        }
    }
    let mut result = String::new();
    for (start, end) in merged_ranges {
        let part = text[start..end].trim();
        if part.is_empty() {
            continue;
        }
        let separator = usize::from(!result.is_empty());
        let remaining = max_bytes.saturating_sub(result.len() + separator);
        if remaining == 0 {
            break;
        }
        let part = truncate_utf8(part, remaining);
        if part.is_empty() {
            break;
        }
        if separator > 0 {
            result.push(' ');
        }
        result.push_str(part);
    }
    result
}

fn utf8_prefix_end(text: &str, max_bytes: usize) -> usize {
    text.char_indices()
        .take_while(|(i, c)| i + c.len_utf8() <= max_bytes)
        .map(|(i, c)| i + c.len_utf8())
        .last()
        .unwrap_or(0)
}

fn utf8_suffix_start(text: &str, max_bytes: usize) -> usize {
    text.char_indices()
        .find(|(i, _)| text.len() - i <= max_bytes)
        .map_or(text.len(), |(i, _)| i)
}

fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    &text[..utf8_prefix_end(text, max_bytes)]
}

pub(crate) fn redact_credentials(text: &str) -> Cow<'_, str> {
    let mut redacted = String::new();
    let mut cursor = 0;
    for (start, _) in text.match_indices(['s', 'g', 'x', 'B', 't', 'e', 'A']) {
        if start >= cursor
            && let Some(len) = credential_len(&text.as_bytes()[start..])
        {
            redacted.push_str(&text[cursor..start]);
            redacted.push_str("[REDACTED]");
            cursor = start + len;
        }
    }
    if cursor == 0 {
        Cow::Borrowed(text)
    } else {
        redacted.push_str(&text[cursor..]);
        Cow::Owned(redacted)
    }
}

fn credential_len(bytes: &[u8]) -> Option<usize> {
    let url_safe = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
    let (rest, min, allowed): (&[u8], usize, fn(u8) -> bool) = match bytes {
        [b's', b'k', b'-', rest @ ..] => (rest, 16, url_safe),
        [b'g', b'h', b'p' | b'o' | b'u', b'_', rest @ ..] => {
            (rest, 16, |b| b.is_ascii_alphanumeric())
        }
        [
            b'g',
            b'i',
            b't',
            b'h',
            b'u',
            b'b',
            b'_',
            b'p',
            b'a',
            b't',
            b'_',
            rest @ ..,
        ] => (rest, 16, url_safe),
        [b'A', b'I', b'z', b'a', rest @ ..] => (rest, 16, url_safe),
        [b'A', b'K', b'I', b'A', rest @ ..] => (rest, 16, |b| b.is_ascii_alphanumeric()),
        [
            b'x',
            b'o',
            b'x',
            b'b' | b'a' | b'p' | b'r' | b's',
            b'-',
            rest @ ..,
        ] => (rest, 12, |b| b.is_ascii_alphanumeric() || b == b'-'),
        [b'B', b'e', b'a', b'r', b'e', b'r', b' ', rest @ ..] => (rest, 16, |b| {
            b.is_ascii_alphanumeric() || b"._~+/-".contains(&b)
        }),
        [b't', b'3', b'm', b'c', b'p', b'_', rest @ ..] => {
            (rest, 16, |b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        }
        [b'e', b'y', b'J', first @ ..] => {
            let mut rest = first;
            for segment in 0..3 {
                let len = rest.iter().take_while(|&&b| url_safe(b)).count();
                if len < 10 {
                    return None;
                }
                rest = &rest[len..];
                if segment < 2 {
                    rest = rest.strip_prefix(b".")?;
                }
            }
            return Some(bytes.len() - rest.len());
        }
        _ => return None,
    };
    let len = rest.iter().take_while(|&&b| allowed(b)).count();
    (len >= min).then_some(bytes.len() - rest.len() + len)
}

#[cfg(test)]
mod transcript_excerpt_tests {
    use super::{handoff_transcript_excerpt, priority_transcript_text};

    fn baseline_excerpt(text: &str, limit: usize) -> String {
        let head_budget = limit * 2 / 3;
        let tail_budget = limit.saturating_sub(head_budget + '…'.len_utf8());
        let head_end = super::utf8_prefix_end(text, head_budget);
        let tail_start = super::utf8_suffix_start(text, tail_budget);
        format!("{}…{}", &text[..head_end], &text[tail_start..])
    }

    #[test]
    fn keywordless_japanese_and_english_keep_at_least_baseline_bytes() {
        for text in [
            "日本語の説明です。".repeat(80),
            "Plain narrative without constraints. ".repeat(20),
        ] {
            let baseline = baseline_excerpt(&text, 180);
            let excerpt = handoff_transcript_excerpt(&text, 180);
            assert!(
                excerpt.len() >= baseline.len(),
                "{} < {}",
                excerpt.len(),
                baseline.len()
            );
            assert_eq!(excerpt.len(), baseline.len());
            assert_eq!(baseline.len(), 180);
            assert_eq!(excerpt.len() - '…'.len_utf8(), 177);
            assert!(excerpt.contains('…'));
        }
        // The priority-free marker is the same 3-byte ellipsis used at baseline,
        // so there is no marker-related loss in retained bytes.
        assert_eq!("…".len() - '…'.len_utf8(), 0);
    }

    #[test]
    fn long_constraint_is_partially_retained_and_multiple_constraints_fit() {
        let long = format!("Task: {}. tail", "制約".repeat(80));
        let excerpt = handoff_transcript_excerpt(&long, 180);
        assert!(excerpt.contains("Task:"));
        assert!(excerpt.contains("制約"));
        assert!(
            excerpt.len() <= 180,
            "len={} excerpt={excerpt:?}",
            excerpt.len()
        );

        let multiple = "Task: first. Constraint: second. Constraint: third. tail";
        let selected = priority_transcript_text(multiple, 67);
        assert!(selected.contains("Task: first."));
        assert!(selected.contains("Constraint: second."));
        assert!(selected.contains("Constraint: third."));
    }

    #[test]
    fn truncation_respects_utf8_boundaries() {
        let text = format!("頭{} Task: {} 終端", "あ".repeat(40), "制約".repeat(40));
        let excerpt = handoff_transcript_excerpt(&text, 180);
        assert!(
            excerpt.len() <= 180,
            "len={} excerpt={excerpt:?}",
            excerpt.len()
        );
        assert!(std::str::from_utf8(excerpt.as_bytes()).is_ok());
        assert!(excerpt.contains("Task:"));
    }
}
