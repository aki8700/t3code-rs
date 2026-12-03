use super::*;

#[derive(Debug, Clone)]
pub(super) struct VerifyFailure {
    pub(super) command: String,
    pub(super) exit_code: Option<i32>,
    pub(super) timed_out: bool,
    pub(super) tail: String,
    pub(super) summary: String,
    pub(super) signature: String,
}

#[derive(Debug, Clone)]
pub(super) struct SettleNotice {
    pub(super) summary: String,
    pub(super) payload: Value,
}

pub(super) struct SettleInput<'a> {
    pub(super) cancelled: bool,
    pub(super) shutting_down_run: bool,
    pub(super) result_error: Option<String>,
    pub(super) outcome_terminal: Option<(RunStatus, Option<String>)>,
    pub(super) outcome_failure_class: Option<FailureClass>,
    pub(super) outcome_hard_rate_limited: bool,
    pub(super) outcome_had_side_effects: bool,
    pub(super) current_selection: &'a ModelSelection,
    pub(super) thread_modes: (RuntimeMode, InteractionMode),
    pub(super) mode_ceiling: Option<(RuntimeMode, InteractionMode)>,
    pub(super) original_prompt: String,
    pub(super) attachment_ids: &'a [Uuid],
    pub(super) notify_parent: bool,
    pub(super) wake_depth: u8,
    pub(super) verify_fix_depth: u8,
    pub(super) last_verify_signature: Option<String>,
    pub(super) verify_dead_ends: Vec<VerifyDeadEnd>,
    pub(super) verify_max_auto_fixes: u8,
    pub(super) verify_failure: Option<VerifyFailure>,
    pub(super) verify_failed_error: Option<String>,
    pub(super) gate_audit_findings: Vec<crate::verify::GateAuditFinding>,
    pub(super) fallback_attempts: u8,
    pub(super) fallback_candidate: Option<(ModelSelection, u8)>,
}

pub(super) struct SettleDecision {
    pub(super) status: RunStatus,
    pub(super) error: Option<String>,
    pub(super) error_class: Option<FailureClass>,
    pub(super) verify_passed: bool,
    pub(super) notices: Vec<SettleNotice>,
    pub(super) scheduled_auto_followup: Option<(Message, QueuedMeta)>,
}

pub(super) fn is_terminal_limit(
    terminal: Option<&(RunStatus, Option<String>)>,
    failure_class: Option<FailureClass>,
) -> bool {
    matches!(terminal, Some((RunStatus::RateLimited, _)))
        || (matches!(terminal, Some((RunStatus::Failed, _)))
            && failure_class == Some(FailureClass::UsageLimit))
}

pub(super) fn thread_status_for_run(status: RunStatus) -> ThreadStatus {
    match status {
        RunStatus::Completed => ThreadStatus::Completed,
        RunStatus::Cancelled => ThreadStatus::Interrupted,
        RunStatus::RateLimited => ThreadStatus::RateLimited,
        _ => ThreadStatus::Failed,
    }
}

pub(super) fn decide_terminal(input: SettleInput<'_>) -> SettleDecision {
    let mut error_class = None;
    let (mut status, mut error) = if input.cancelled && !input.shutting_down_run {
        (RunStatus::Cancelled, Some("Interrupted".into()))
    } else if let Some(message) = input.result_error
        && !input.shutting_down_run
    {
        error_class = Some(classify_harness_failure(
            input.current_selection.provider.clone(),
            &message,
            None,
        ));
        (RunStatus::Failed, Some(message))
    } else {
        match input.outcome_terminal {
            Some(terminal) => {
                error_class = input.outcome_failure_class;
                terminal
            }
            None => {
                error_class = Some(FailureClass::HarnessError);
                (
                    RunStatus::Failed,
                    Some("provider ended without a completion event".into()),
                )
            }
        }
    };

    let mut notices = Vec::new();
    let mut scheduled_auto_followup = None;
    let mut verify_passed = true;

    if status == RunStatus::Completed
        && let Some(failure) = input.verify_failure
    {
        verify_passed = false;
        let max_fixes = input.verify_max_auto_fixes;
        let repeated = crate::verify::is_repeated_outcome(
            &failure.signature,
            input.last_verify_signature.as_deref(),
            &input.verify_dead_ends,
        );
        if input.verify_fix_depth < max_fixes && !repeated {
            let next_depth = input.verify_fix_depth + 1;
            let fix_prompt = crate::verify::build_fix_prompt(&crate::verify::FixPromptContext {
                command: &failure.command,
                exit_code: failure.exit_code,
                timed_out: failure.timed_out,
                summary: &failure.summary,
                redacted_tail: &failure.tail,
                next_attempt: next_depth,
                max_attempts: max_fixes,
                dead_ends: &input.verify_dead_ends,
            });
            let next_dead_ends = crate::verify::record_dead_end(
                input.verify_dead_ends,
                next_depth,
                failure.signature.clone(),
                failure.exit_code,
                failure.timed_out,
                failure.summary.clone(),
            );
            let notice = format!(
                "verify_command が失敗したため自動修正を試行します ({next_depth}/{max_fixes})"
            );
            notices.push(SettleNotice {
                summary: notice.clone(),
                payload: json!({
                    "message": notice,
                    "verify_fix_depth": next_depth,
                    "verify_max_auto_fixes": max_fixes,
                    "saw": failure.summary,
                    "dead_ends_count": next_dead_ends.len(),
                }),
            });
            scheduled_auto_followup = Some((
                Message {
                    prompt: fix_prompt,
                    behavior: None,
                    attachment_ids: Vec::new(),
                    model_selection: Some(input.current_selection.clone()),
                    auto_wake: false,
                    mode_ceiling: None,
                },
                QueuedMeta {
                    notify_parent: input.notify_parent,
                    wake_depth: input.wake_depth,
                    mode_ceiling: Some(input.mode_ceiling.unwrap_or(input.thread_modes)),
                    verify_fix_depth: next_depth,
                    last_verify_signature: Some(failure.signature),
                    verify_dead_ends: next_dead_ends,
                    fallback_attempts: input.fallback_attempts,
                },
            ));
        } else {
            let (reason, notice, err_msg) = if repeated {
                (
                    "same_result_twice",
                    format!(
                        "verify_command が同じ失敗を繰り返したため自動修正を打ち切りエスカレーションします（{}）",
                        failure.summary
                    ),
                    format!(
                        "verify_command repeated the same failure (escalated): {}",
                        failure.summary
                    ),
                )
            } else {
                (
                    "max_attempts_reached",
                    format!(
                        "verify_command が自動修正上限（{max_fixes} 回）に達したためエスカレーションします（{}）",
                        failure.summary
                    ),
                    input
                        .verify_failed_error
                        .unwrap_or_else(|| "verify_command failed".into()),
                )
            };
            if max_fixes > 0 {
                notices.push(SettleNotice {
                    summary: notice.clone(),
                    payload: json!({
                        "message": notice,
                        "reason": reason,
                        "verify_fix_depth": input.verify_fix_depth,
                        "verify_max_auto_fixes": max_fixes,
                        "saw": failure.summary,
                        "dead_ends": input.verify_dead_ends,
                    }),
                });
            }
            status = RunStatus::Failed;
            error = Some(err_msg);
            error_class = Some(FailureClass::HarnessError);
        }
    } else if status == RunStatus::RateLimited
        && input.outcome_hard_rate_limited
        && !input.outcome_had_side_effects
        && let Some((fallback_model, next_fallback_idx)) = input.fallback_candidate
    {
        let notice = format!(
            "クォータ上限を検知したためフォールバックモデル {}/{} へ自動切替します",
            fallback_model.provider.as_str(),
            fallback_model.model
        );
        notices.push(SettleNotice {
            summary: notice.clone(),
            payload: json!({
                "message": notice,
                "fallback_provider": fallback_model.provider,
                "fallback_model": fallback_model.model,
            }),
        });
        scheduled_auto_followup = Some((
            Message {
                prompt: input.original_prompt,
                behavior: None,
                attachment_ids: input.attachment_ids.to_vec(),
                model_selection: Some(fallback_model),
                auto_wake: false,
                mode_ceiling: None,
            },
            QueuedMeta {
                notify_parent: input.notify_parent,
                wake_depth: input.wake_depth,
                mode_ceiling: Some(input.mode_ceiling.unwrap_or(input.thread_modes)),
                verify_fix_depth: input.verify_fix_depth,
                last_verify_signature: input.last_verify_signature,
                verify_dead_ends: input.verify_dead_ends,
                fallback_attempts: next_fallback_idx,
            },
        ));
    }

    if !input.gate_audit_findings.is_empty() {
        let escalated = input.verify_fix_depth > 0;
        let count = input.gate_audit_findings.len();
        let notice = if escalated {
            format!(
                "gate_audit: 自動修正（depth {}）中に検証ゲート弱体化の疑いを {count} 件検出したためエスカレーションします",
                input.verify_fix_depth
            )
        } else {
            format!("gate_audit: 検証ゲート整合性の懸念を {count} 件検出しました")
        };
        notices.push(SettleNotice {
            summary: notice.clone(),
            payload: json!({
                "type": "gate_audit",
                "message": notice,
                "verify_fix_depth": input.verify_fix_depth,
                "escalated": escalated,
                "findings": input.gate_audit_findings,
            }),
        });
        if escalated {
            scheduled_auto_followup = None;
            verify_passed = false;
            status = RunStatus::Failed;
            error = Some(format!(
                "gate_audit escalated during verify auto-fix (depth {}): detected {count} integrity finding(s)",
                input.verify_fix_depth
            ));
            error_class = Some(FailureClass::HarnessError);
        }
    }

    SettleDecision {
        status,
        error,
        error_class,
        verify_passed,
        notices,
        scheduled_auto_followup,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection(provider: ProviderId, model: &str) -> ModelSelection {
        ModelSelection {
            provider,
            model: model.into(),
            ..ModelSelection::default()
        }
    }

    fn base_input<'a>(
        current_selection: &'a ModelSelection,
        attachment_ids: &'a [Uuid],
    ) -> SettleInput<'a> {
        SettleInput {
            cancelled: false,
            shutting_down_run: false,
            result_error: None,
            outcome_terminal: Some((RunStatus::Completed, None)),
            outcome_failure_class: None,
            outcome_hard_rate_limited: false,
            outcome_had_side_effects: false,
            current_selection,
            thread_modes: (RuntimeMode::AutoAcceptEdits, InteractionMode::Default),
            mode_ceiling: None,
            original_prompt: "fix the bug".into(),
            attachment_ids,
            notify_parent: true,
            wake_depth: 1,
            verify_fix_depth: 0,
            last_verify_signature: None,
            verify_dead_ends: Vec::new(),
            verify_max_auto_fixes: 3,
            verify_failure: None,
            verify_failed_error: None,
            gate_audit_findings: Vec::new(),
            fallback_attempts: 0,
            fallback_candidate: None,
        }
    }

    fn sample_verify_failure(signature: &str) -> VerifyFailure {
        VerifyFailure {
            command: "cargo test".into(),
            exit_code: Some(101),
            timed_out: false,
            tail: "test failed".into(),
            summary: "exit 101".into(),
            signature: signature.into(),
        }
    }

    #[test]
    fn cancelled_turn_becomes_cancelled_unless_shutting_down() {
        let sel = selection(ProviderId::Mock, "mock");
        let mut input = base_input(&sel, &[]);
        input.cancelled = true;

        let decision = decide_terminal(input);
        assert_eq!(decision.status, RunStatus::Cancelled);
        assert_eq!(decision.error.as_deref(), Some("Interrupted"));
        assert!(decision.verify_passed);
        assert!(decision.scheduled_auto_followup.is_none());
        assert_eq!(
            thread_status_for_run(decision.status),
            ThreadStatus::Interrupted
        );
    }

    #[test]
    fn missing_terminal_event_fails_as_harness_error() {
        let sel = selection(ProviderId::Mock, "mock");
        let mut input = base_input(&sel, &[]);
        input.outcome_terminal = None;

        let decision = decide_terminal(input);
        assert_eq!(decision.status, RunStatus::Failed);
        assert_eq!(decision.error_class, Some(FailureClass::HarnessError));
        assert_eq!(
            decision.error.as_deref(),
            Some("provider ended without a completion event")
        );
        assert_eq!(thread_status_for_run(decision.status), ThreadStatus::Failed);
    }

    #[test]
    fn verify_failure_schedules_auto_followup_below_limit() {
        let sel = selection(ProviderId::Mock, "mock");
        let mut input = base_input(&sel, &[]);
        input.verify_failure = Some(sample_verify_failure("sig-1"));
        input.verify_failed_error =
            Some("verify_command failed (exit Some(101)): cargo test".into());

        let decision = decide_terminal(input);
        assert_eq!(decision.status, RunStatus::Completed);
        assert!(!decision.verify_passed);
        assert_eq!(decision.notices.len(), 1);
        let (msg, meta) = decision
            .scheduled_auto_followup
            .expect("expected auto follow-up");
        assert_eq!(meta.verify_fix_depth, 1);
        assert_eq!(meta.last_verify_signature.as_deref(), Some("sig-1"));
        assert_eq!(meta.verify_dead_ends.len(), 1);
        assert_eq!(
            meta.mode_ceiling,
            Some((RuntimeMode::AutoAcceptEdits, InteractionMode::Default))
        );
        assert_eq!(msg.model_selection, Some(sel));
    }

    #[test]
    fn repeated_verify_failure_escalates_instead_of_retrying() {
        let sel = selection(ProviderId::Mock, "mock");
        let mut input = base_input(&sel, &[]);
        input.verify_fix_depth = 1;
        input.last_verify_signature = Some("sig-1".into());
        input.verify_failure = Some(sample_verify_failure("sig-1"));

        let decision = decide_terminal(input);
        assert_eq!(decision.status, RunStatus::Failed);
        assert_eq!(decision.error_class, Some(FailureClass::HarnessError));
        assert!(!decision.verify_passed);
        assert!(decision.scheduled_auto_followup.is_none());
        assert_eq!(decision.notices.len(), 1);
        assert_eq!(decision.notices[0].payload["reason"], "same_result_twice");
    }

    #[test]
    fn hard_rate_limit_without_side_effects_switches_to_fallback_model() {
        let sel = selection(ProviderId::Codex, "gpt-5");
        let fallback = selection(ProviderId::Claude, "claude-sonnet-4-5");
        let attachment_id = Uuid::new_v4();
        let attachments = [attachment_id];
        let mut input = base_input(&sel, &attachments);
        input.outcome_terminal = Some((RunStatus::RateLimited, Some("quota exceeded".into())));
        input.outcome_failure_class = Some(FailureClass::UsageLimit);
        input.outcome_hard_rate_limited = true;
        input.fallback_candidate = Some((fallback.clone(), 1));

        let decision = decide_terminal(input);
        assert_eq!(decision.status, RunStatus::RateLimited);
        assert_eq!(decision.notices.len(), 1);
        let (msg, meta) = decision
            .scheduled_auto_followup
            .expect("expected fallback follow-up");
        assert_eq!(msg.prompt, "fix the bug");
        assert_eq!(msg.attachment_ids, vec![attachment_id]);
        assert_eq!(msg.model_selection, Some(fallback));
        assert_eq!(meta.fallback_attempts, 1);
        assert_eq!(
            thread_status_for_run(decision.status),
            ThreadStatus::RateLimited
        );
    }

    #[test]
    fn is_terminal_limit_detects_rate_limited_and_usage_limit_failure() {
        assert!(is_terminal_limit(
            Some(&(RunStatus::RateLimited, None)),
            None
        ));
        assert!(is_terminal_limit(
            Some(&(RunStatus::Failed, Some("limit".into()))),
            Some(FailureClass::UsageLimit)
        ));
        assert!(!is_terminal_limit(
            Some(&(RunStatus::Failed, Some("other".into()))),
            Some(FailureClass::HarnessError)
        ));
    }

    #[test]
    fn gate_audit_records_notice_on_initial_turn_and_escalates_during_verify_fix() {
        let sel = selection(ProviderId::Mock, "mock");
        let finding = crate::verify::GateAuditFinding {
            file: "crates/core/src/lib.rs".into(),
            kind: "rust_test_ignore",
            detail: "#[ignore]".into(),
        };

        // Initial turn (verify_fix_depth == 0): records gate_audit notice without failing.
        let mut initial = base_input(&sel, &[]);
        initial.verify_fix_depth = 0;
        initial.gate_audit_findings = vec![finding.clone()];
        let initial_decision = decide_terminal(initial);
        assert_eq!(initial_decision.status, RunStatus::Completed);
        assert!(initial_decision.verify_passed);
        assert_eq!(initial_decision.notices.len(), 1);
        assert_eq!(initial_decision.notices[0].payload["type"], "gate_audit");
        assert_eq!(initial_decision.notices[0].payload["escalated"], false);

        // During verify auto-fix (verify_fix_depth > 0): escalates to RunStatus::Failed.
        let mut fix_turn = base_input(&sel, &[]);
        fix_turn.verify_fix_depth = 1;
        fix_turn.gate_audit_findings = vec![finding];
        let fix_decision = decide_terminal(fix_turn);
        assert_eq!(fix_decision.status, RunStatus::Failed);
        assert_eq!(fix_decision.error_class, Some(FailureClass::HarnessError));
        assert!(!fix_decision.verify_passed);
        assert!(fix_decision.scheduled_auto_followup.is_none());
        assert_eq!(fix_decision.notices.len(), 1);
        assert_eq!(fix_decision.notices[0].payload["type"], "gate_audit");
        assert_eq!(fix_decision.notices[0].payload["escalated"], true);
    }
}
