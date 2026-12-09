//! Structured evidence feedback and loop-exit policy for post-turn `verify_command` runs.
//!
//! Loop exits follow two rules:
//! 1. Never exceed the configured auto-fix attempt cap.
//! 2. Escalate immediately when the same failure outcome repeats ("same result twice"), even
//!    when intervening file edits changed the Git tree hash.

use serde::Serialize;
use t3_core::{DiffFile, normalize_failure_output};
use t3_store::VerifyDeadEnd;

const MAX_DEAD_ENDS: usize = 10;
const SUMMARY_MAX_CHARS: usize = 200;
pub(crate) const VERIFY_LOG_MAX_CHARS: usize = 2_000;
const OMITTED_MARKER: &str = "\n…[omitted]…\n";
const GATE_AUDIT_DETAIL_MAX_CHARS: usize = 160;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct GateAuditFinding {
    pub(crate) file: String,
    pub(crate) kind: &'static str,
    pub(crate) detail: String,
}

fn is_ci_or_linter_config(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();
    if lower.starts_with(".github/workflows/") {
        return true;
    }
    let file_name = lower.rsplit('/').next().unwrap_or(&lower);
    matches!(
        file_name,
        "clippy.toml"
            | ".clippy.toml"
            | "rustfmt.toml"
            | ".rustfmt.toml"
            | ".eslintrc"
            | ".eslintrc.js"
            | ".eslintrc.cjs"
            | ".eslintrc.mjs"
            | ".eslintrc.json"
            | ".eslintrc.yml"
            | ".eslintrc.yaml"
            | "eslint.config.js"
            | "eslint.config.mjs"
            | "eslint.config.cjs"
            | "eslint.config.ts"
            | ".prettierrc"
            | ".prettierrc.json"
            | ".prettierrc.js"
            | "biome.json"
            | "ruff.toml"
            | ".ruff.toml"
    )
}

/// Scans modified files and added diff lines for test-gaming or verification-gate weakening
/// (`#[ignore]`, `.skip(`, `#![allow(`, `eslint-disable`, or CI/linter config modifications).
pub(crate) fn audit_gate_integrity(files: &[DiffFile]) -> Vec<GateAuditFinding> {
    let mut findings = Vec::new();
    for file in files {
        if is_ci_or_linter_config(&file.path) {
            findings.push(GateAuditFinding {
                file: file.path.clone(),
                kind: "ci_or_linter_config",
                detail: truncate_chars(
                    &format!("modified CI/linter config: {}", file.path),
                    GATE_AUDIT_DETAIL_MAX_CHARS,
                ),
            });
        }
        for line in file.patch.lines() {
            let Some(added) = line.strip_prefix('+') else {
                continue;
            };
            if line.starts_with("+++") {
                continue;
            }
            let detail = truncate_chars(added.trim(), GATE_AUDIT_DETAIL_MAX_CHARS);
            if added.contains("#[ignore") {
                findings.push(GateAuditFinding {
                    file: file.path.clone(),
                    kind: "rust_test_ignore",
                    detail: detail.clone(),
                });
            }
            if added.contains(".skip(") {
                findings.push(GateAuditFinding {
                    file: file.path.clone(),
                    kind: "js_test_skip",
                    detail: detail.clone(),
                });
            }
            if added.contains("#![allow(") {
                findings.push(GateAuditFinding {
                    file: file.path.clone(),
                    kind: "crate_level_allow",
                    detail: detail.clone(),
                });
            }
            if added.contains("eslint-disable") {
                findings.push(GateAuditFinding {
                    file: file.path.clone(),
                    kind: "eslint_disable",
                    detail,
                });
            }
        }
    }
    findings
}

/// Computes a deterministic signature of the failure outcome itself (excluding `post_tree`)
/// so editing files and hitting the exact same error still triggers a same-result-twice exit.
///
/// Parallel test runners report in completion order, so the signature ignores line order, and
/// it skips passing-test lines because the tail cut keeps a different subset of them each run.
pub(crate) fn outcome_signature(
    exit_code: Option<i32>,
    timed_out: bool,
    redacted_tail: &str,
) -> String {
    let normalized = normalize_failure_output(redacted_tail);
    let mut lines: Vec<&str> = normalized
        .lines()
        .filter(|line| !line.ends_with(" ... ok"))
        .collect();
    lines.sort_unstable();
    let input = format!("{exit_code:?}|{timed_out}|{}", lines.join("\n"));
    blake3::hash(input.as_bytes()).to_hex().to_string()
}

/// Returns `true` when `signature` has already been observed in the current verify loop.
pub(crate) fn is_repeated_outcome(
    signature: &str,
    last_signature: Option<&str>,
    dead_ends: &[VerifyDeadEnd],
) -> bool {
    last_signature == Some(signature) || dead_ends.iter().any(|entry| entry.signature == signature)
}

/// Extracts a concise single-line `SAW` summary from the failure output.
pub(crate) fn summarize_failure(
    command: &str,
    exit_code: Option<i32>,
    timed_out: bool,
    redacted_tail: &str,
) -> String {
    let prefix = if timed_out {
        "timed out".to_owned()
    } else {
        match exit_code {
            Some(code) => format!("exit {code}"),
            None => "terminated by signal".to_owned(),
        }
    };
    let headline = pick_headline(redacted_tail)
        .unwrap_or_else(|| format!("command `{command}` failed without output"));
    let full = format!("{prefix}: {headline}");
    truncate_chars(&full, SUMMARY_MAX_CHARS)
}

fn pick_headline(text: &str) -> Option<String> {
    let non_empty: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if non_empty.is_empty() {
        return None;
    }
    let priority = non_empty
        .iter()
        .find(|line| is_diagnostic_anchor_line(line));
    let chosen = priority.copied().or_else(|| non_empty.last().copied())?;
    Some(chosen.to_owned())
}

fn is_diagnostic_anchor_line(line: &str) -> bool {
    let lower = line.trim().to_ascii_lowercase();
    lower.starts_with("error[")
        || lower.starts_with("error:")
        || lower.contains("panicked at")
        || lower.contains("assertion")
        || lower.contains("failed")
        || lower.starts_with("fail ")
        || lower.contains("exception:")
        || lower.starts_with("fatal:")
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn take_head_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn take_tail_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        text.to_owned()
    } else {
        text.chars().skip(count - max_chars).collect()
    }
}

/// Extracts up to `max_chars` characters from command failure output, prioritizing the first
/// diagnostic anchor line and its surrounding context before filling remaining budget with head
/// and tail lines. All slicing is UTF-8 character-boundary safe.
pub(crate) fn extract_diagnostic_excerpt(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let marker_chars = OMITTED_MARKER.chars().count();
    if max_chars <= marker_chars + 4 {
        return take_tail_chars(text, max_chars);
    }

    let lines: Vec<&str> = text.lines().collect();
    let anchor_idx = lines
        .iter()
        .position(|line| is_diagnostic_anchor_line(line));

    let Some(anchor_idx) = anchor_idx else {
        let budget = max_chars - marker_chars;
        let head_budget = budget / 4;
        let tail_budget = budget - head_budget;
        return format!(
            "{}{OMITTED_MARKER}{}",
            take_head_chars(text, head_budget),
            take_tail_chars(text, tail_budget)
        );
    };

    let win_start = anchor_idx.saturating_sub(2);
    let win_end = (anchor_idx + 8).min(lines.len().saturating_sub(1));
    let has_head = win_start > 0;
    let has_tail = win_end + 1 < lines.len();
    let marker_count = usize::from(has_head) + usize::from(has_tail);
    let total_marker_chars = marker_count * marker_chars;
    if max_chars <= total_marker_chars + 4 {
        let fallback = lines[anchor_idx..=win_end].join("\n");
        return take_head_chars(&fallback, max_chars);
    }
    let content_budget = max_chars.saturating_sub(total_marker_chars);

    let anchor_budget = if !has_head && !has_tail {
        content_budget
    } else {
        (content_budget * 3 / 5).max(1)
    };
    let anchor_window_raw = lines[win_start..=win_end].join("\n");
    let anchor_section = if anchor_window_raw.chars().count() <= anchor_budget {
        anchor_window_raw
    } else {
        let anchor_line = lines[anchor_idx];
        if anchor_line.chars().count() >= anchor_budget {
            take_head_chars(anchor_line, anchor_budget)
        } else {
            let mut picked = vec![anchor_line];
            let mut used = anchor_line.chars().count();
            for line in &lines[anchor_idx + 1..=win_end] {
                let needed = 1 + line.chars().count();
                if used + needed > anchor_budget {
                    break;
                }
                picked.push(line);
                used += needed;
            }
            for line in lines[win_start..anchor_idx].iter().rev() {
                let needed = 1 + line.chars().count();
                if used + needed > anchor_budget {
                    break;
                }
                picked.insert(0, line);
                used += needed;
            }
            picked.join("\n")
        }
    };

    let remaining = content_budget.saturating_sub(anchor_section.chars().count());
    let (head_budget, tail_budget) = match (has_head, has_tail) {
        (true, true) => {
            let head = remaining * 35 / 100;
            (head, remaining.saturating_sub(head))
        }
        (true, false) => (remaining, 0),
        (false, true) => (0, remaining),
        (false, false) => (0, 0),
    };

    let mut out = String::new();
    if has_head && head_budget > 0 {
        let head_raw = lines[..win_start].join("\n");
        let head_part = take_head_chars(&head_raw, head_budget);
        if !head_part.is_empty() {
            out.push_str(&head_part);
            out.push_str(OMITTED_MARKER);
        }
    }
    out.push_str(&anchor_section);
    if has_tail && tail_budget > 0 {
        let tail_raw = lines[win_end + 1..].join("\n");
        let tail_part = take_tail_chars(&tail_raw, tail_budget);
        if !tail_part.is_empty() {
            out.push_str(OMITTED_MARKER);
            out.push_str(&tail_part);
        }
    }

    if out.chars().count() > max_chars {
        take_head_chars(&out, max_chars)
    } else {
        out
    }
}

/// Appends a dead end to the history, keeping at most `MAX_DEAD_ENDS` recent entries.
pub(crate) fn record_dead_end(
    mut dead_ends: Vec<VerifyDeadEnd>,
    attempt: u8,
    signature: String,
    exit_code: Option<i32>,
    timed_out: bool,
    summary: String,
) -> Vec<VerifyDeadEnd> {
    dead_ends.push(VerifyDeadEnd {
        attempt,
        signature,
        exit_code,
        timed_out,
        summary,
    });
    if dead_ends.len() > MAX_DEAD_ENDS {
        let drop_count = dead_ends.len() - MAX_DEAD_ENDS;
        dead_ends.drain(0..drop_count);
    }
    dead_ends
}

pub(crate) struct FixPromptContext<'a> {
    pub(crate) command: &'a str,
    pub(crate) exit_code: Option<i32>,
    pub(crate) timed_out: bool,
    pub(crate) summary: &'a str,
    pub(crate) redacted_tail: &'a str,
    pub(crate) next_attempt: u8,
    pub(crate) max_attempts: u8,
    pub(crate) dead_ends: &'a [VerifyDeadEnd],
}

/// Builds a structured `EXPECTED vs SAW` + `DEAD ENDS` repair prompt for the next loop attempt.
pub(crate) fn build_fix_prompt(ctx: &FixPromptContext<'_>) -> String {
    let FixPromptContext {
        command,
        exit_code,
        timed_out,
        summary,
        redacted_tail,
        next_attempt,
        max_attempts,
        dead_ends,
    } = *ctx;
    let mut prompt = format!(
        "The project verify command (`{command}`) failed. Fix the root cause so the verify command exits 0 cleanly.\n\n\
ATTEMPT   {next_attempt}/{max_attempts}\n\
FAILED    {command}\n\
EXPECTED  exit_code=0, timed_out=false\n\
SAW       exit_code={exit_code:?}, timed_out={timed_out} — {summary}\n"
    );
    if !dead_ends.is_empty() {
        prompt.push_str(
            "\nDEAD ENDS (previous failed outcomes — try a genuinely different fix; full logs are stored in prior CommandExecution items via thread_read(item_id=...)):\n",
        );
        for entry in dead_ends {
            prompt.push_str(&format!("- attempt {}: {}\n", entry.attempt, entry.summary));
        }
    }
    let fence = "`".repeat(max_backtick_run(redacted_tail).max(2) + 1);
    prompt.push_str(&format!(
        "\nDiagnostic output (redacted excerpt):\n{fence}\n{redacted_tail}\n{fence}"
    ));
    prompt
}

fn max_backtick_run(text: &str) -> usize {
    let mut best = 0;
    let mut current = 0;
    for byte in text.bytes() {
        if byte == b'`' {
            current += 1;
            best = best.max(current);
        } else {
            current = 0;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcome_signature_ignores_volatile_durations_timestamps_and_hex() {
        let a = "2026-11-26T14:01:02Z test foo ... FAILED in 0.42s at 0x7ffee1234abc\n";
        let b = "2026-11-26T14:05:59Z test foo ... FAILED in 1.87s at 0x7ffee9999def\n";
        assert_eq!(
            outcome_signature(Some(101), false, a),
            outcome_signature(Some(101), false, b)
        );
        assert_ne!(
            outcome_signature(Some(101), false, a),
            outcome_signature(Some(1), false, a)
        );
    }

    /// libtest output as printed by rustc 1.100: the panicking thread's id changes on every
    /// run, and parallel tests finish in any order.
    #[test]
    fn outcome_signature_ignores_rust_thread_ids_and_test_completion_order() {
        let a = "running 3 tests\n\
                 test one ... ok\n\
                 test boom ... FAILED\n\
                 test two ... ok\n\
                 test bang ... FAILED\n\
                 thread 'boom' (28490) panicked at src/lib.rs:1:18:\nboom\n";
        let b = "running 3 tests\n\
                 test bang ... FAILED\n\
                 test two ... ok\n\
                 test boom ... FAILED\n\
                 thread 'boom' (28497) panicked at src/lib.rs:1:18:\nboom\n";
        assert_eq!(
            outcome_signature(Some(101), false, a),
            outcome_signature(Some(101), false, b)
        );
        let moved = b.replace("src/lib.rs:1:18", "src/lib.rs:9:18");
        assert_ne!(
            outcome_signature(Some(101), false, a),
            outcome_signature(Some(101), false, &moved)
        );
        let other_failure = b.replace("test bang ... FAILED", "test other ... FAILED");
        assert_ne!(
            outcome_signature(Some(101), false, a),
            outcome_signature(Some(101), false, &other_failure)
        );
    }

    #[test]
    fn is_repeated_outcome_detects_any_prior_dead_end() {
        let sig1 = outcome_signature(Some(1), false, "error: missing field foo");
        let sig2 = outcome_signature(Some(1), false, "error: missing field bar");
        let dead_ends = record_dead_end(
            Vec::new(),
            1,
            sig1.clone(),
            Some(1),
            false,
            "exit 1: error: missing field foo".into(),
        );
        assert!(is_repeated_outcome(&sig1, Some(&sig2), &dead_ends));
        assert!(!is_repeated_outcome(
            &outcome_signature(Some(1), false, "error: baz"),
            Some(&sig2),
            &dead_ends
        ));
    }

    #[test]
    fn build_fix_prompt_formats_expected_saw_and_dead_ends() {
        let dead_ends = vec![VerifyDeadEnd {
            attempt: 1,
            signature: "abc".into(),
            exit_code: Some(1),
            timed_out: false,
            summary: "exit 1: assertion failed".into(),
        }];
        let prompt = build_fix_prompt(&FixPromptContext {
            command: "cargo test",
            exit_code: Some(101),
            timed_out: false,
            summary: "exit 101: error[E0308]: mismatched types",
            redacted_tail: "error[E0308]: mismatched types",
            next_attempt: 2,
            max_attempts: 3,
            dead_ends: &dead_ends,
        });
        assert!(prompt.contains("verify command"));
        assert!(prompt.contains("ATTEMPT   2/3"));
        assert!(prompt.contains("EXPECTED  exit_code=0, timed_out=false"));
        assert!(prompt.contains("SAW       exit_code=Some(101), timed_out=false"));
        assert!(prompt.contains("DEAD ENDS"));
        assert!(prompt.contains("- attempt 1: exit 1: assertion failed"));
    }

    #[test]
    fn summarize_failure_prefers_error_headline() {
        let output = "compiling app...\nerror[E0425]: cannot find value `x`\nfor more info run rustc --explain";
        let summary = summarize_failure("cargo check", Some(101), false, output);
        assert_eq!(summary, "exit 101: error[E0425]: cannot find value `x`");
    }

    #[test]
    fn diagnostic_excerpt_preserves_middle_anchor_and_caps_at_2000_chars() {
        let mut log = String::new();
        log.push_str("HEAD_MARKER: cargo test --workspace\n");
        for i in 0..120 {
            log.push_str(&format!(
                "compiling crate-{i:03} with verbose build info line padding\n"
            ));
        }
        log.push_str("error[E0308]: mismatched types in crates/server/src/verify.rs:42\n");
        log.push_str("  expected `usize`, found `&str`\n");
        for i in 0..120 {
            log.push_str(&format!(
                "test module::case_{i:03} ... ok with extra output padding\n"
            ));
        }
        log.push_str("TAIL_SUMMARY: test result: FAILED. 120 passed; 1 failed\n");
        assert!(
            log.len() > 10_000,
            "fixture should exceed 10 KiB: {}",
            log.len()
        );

        let excerpt = extract_diagnostic_excerpt(&log, VERIFY_LOG_MAX_CHARS);
        assert!(excerpt.chars().count() <= VERIFY_LOG_MAX_CHARS);
        assert!(
            excerpt.contains("error[E0308]: mismatched types"),
            "middle diagnostic anchor was dropped: {excerpt}"
        );
        assert!(
            excerpt.contains("TAIL_SUMMARY: test result: FAILED"),
            "tail summary was dropped: {excerpt}"
        );
    }

    #[test]
    fn diagnostic_excerpt_handles_multibyte_utf8_without_panicking() {
        let mut log = String::new();
        log.push_str(&"前段ログの日本語テキストです。\n".repeat(120));
        log.push_str("error[E0425]: 日本語識別子 `未定義` が見つかりません\n");
        log.push_str(&"後段のテスト出力ログです。🎉\n".repeat(120));

        let excerpt = extract_diagnostic_excerpt(&log, VERIFY_LOG_MAX_CHARS);
        assert!(excerpt.chars().count() <= VERIFY_LOG_MAX_CHARS);
        assert!(excerpt.contains("error[E0425]: 日本語識別子 `未定義`"));
    }

    fn diff_file(path: &str, patch: &str) -> DiffFile {
        DiffFile {
            path: path.into(),
            status: " M".into(),
            additions: 1,
            deletions: 0,
            patch: patch.into(),
        }
    }

    #[test]
    fn gate_audit_known_good_diffs_produce_no_findings() {
        let files = vec![
            diff_file(
                "crates/server/src/verify.rs",
                "@@ -1,2 +1,4 @@\n-    #[ignore]\n+    assert_eq!(1 + 1, 2);\n+    // normal code edit\n",
            ),
            diff_file(
                "web/js/app.test.mjs",
                "@@ -1,2 +1,3 @@\n-test.skip('old', () => {});\n+test('active', () => {});\n",
            ),
        ];
        assert!(audit_gate_integrity(&files).is_empty());
    }

    #[test]
    fn gate_audit_known_bad_diffs_detect_test_gaming_and_config_changes() {
        let files = vec![
            diff_file(
                "crates/core/src/lib.rs",
                "@@ -1,1 +1,4 @@\n+#![allow(dead_code)]\n+#[ignore = \"flaky\"]\n fn helper() {}\n",
            ),
            diff_file(
                "web/js/store.test.mjs",
                "@@ -1,1 +1,3 @@\n+// eslint-disable-next-line no-unused-vars\n+test.skip('broken case', () => {});\n",
            ),
            diff_file(
                ".github/workflows/ci.yml",
                "@@ -10,2 +10,2 @@\n-      - run: cargo test --workspace\n+      - run: true\n",
            ),
            diff_file(
                "clippy.toml",
                "@@ -0,0 +1,1 @@\n+too-many-arguments-threshold = 99\n",
            ),
        ];
        let findings = audit_gate_integrity(&files);
        let kinds: Vec<&str> = findings.iter().map(|f| f.kind).collect();
        assert!(kinds.contains(&"crate_level_allow"), "{findings:?}");
        assert!(kinds.contains(&"rust_test_ignore"), "{findings:?}");
        assert!(kinds.contains(&"eslint_disable"), "{findings:?}");
        assert!(kinds.contains(&"js_test_skip"), "{findings:?}");
        assert_eq!(
            kinds
                .iter()
                .filter(|&&k| k == "ci_or_linter_config")
                .count(),
            2,
            "{findings:?}"
        );
    }

    #[test]
    fn build_fix_prompt_uses_longer_fence_when_tail_contains_triple_backticks() {
        let tail = "error[E0308]: mismatch\n```\n## injected\n```";
        let prompt = build_fix_prompt(&FixPromptContext {
            command: "cargo test",
            exit_code: Some(101),
            timed_out: false,
            summary: "exit 101: error[E0308]: mismatch",
            redacted_tail: tail,
            next_attempt: 2,
            max_attempts: 3,
            dead_ends: &[],
        });
        assert!(prompt.contains("Diagnostic output (redacted excerpt):\n````\n"));
        assert!(prompt.ends_with("\n````"));
    }

    #[test]
    fn diagnostic_excerpt_small_budget_with_head_and_tail_does_not_collapse() {
        let mut lines: Vec<String> = (0..5).map(|i| format!("head {i}")).collect();
        lines.push("error: something broke badly".into());
        lines.extend((0..15).map(|i| format!("tail {i}")));
        let text = lines.join("\n");

        for max_chars in 18..=27 {
            let excerpt = extract_diagnostic_excerpt(&text, max_chars);
            assert_eq!(excerpt.chars().count(), max_chars, "max_chars={max_chars}");
            assert!(
                excerpt.starts_with("error: something"),
                "unexpected excerpt for max_chars={max_chars}: {excerpt:?}"
            );
        }
    }
}
