use super::{MAX_MESSAGE_BYTES, live_member};
use std::fmt::Write;
use t3_core::{
    CoreResult, InteractionMode, ProviderId, Run, RunStatus, RuntimeMode, SwarmBoardSnapshot,
    SwarmMemberState, SwarmRole,
};
use uuid::Uuid;

pub(super) fn append_live_members(out: &mut String, board: &SwarmBoardSnapshot) {
    out.push_str("Members: ");
    let mut first = true;
    for member in board
        .members
        .iter()
        .filter(|member| member.state != SwarmMemberState::Killed)
    {
        if !first {
            out.push_str(", ");
        }
        first = false;
        let _ = write!(out, "{} ({})", member.name, member.state);
    }
    out.push('\n');
}

fn append_resumed_members(out: &mut String, board: &SwarmBoardSnapshot, thread_id: Uuid) {
    let workers = board
        .members
        .iter()
        .filter(|member| {
            member.role != SwarmRole::Coordinator
                && member.state != SwarmMemberState::Killed
                && member.thread_id != thread_id
        })
        .collect::<Vec<_>>();
    let active = workers
        .iter()
        .filter(|member| member.state != SwarmMemberState::Waiting)
        .copied()
        .collect::<Vec<_>>();
    let waiting = workers.len() - active.len();
    if active.is_empty() {
        let _ = writeln!(
            out,
            "Members: {waiting} workers are waiting. Use swarm_status to see their names."
        );
    } else {
        out.push_str("Active member updates: ");
        for (index, member) in active.iter().enumerate() {
            if index > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "{} ({})", member.name, member.state);
        }
        let _ = writeln!(
            out,
            "; {waiting} other workers are waiting. Use swarm_status to see the full roster."
        );
    }
}

pub(crate) fn is_swarm_command(prompt: &str) -> bool {
    prompt.split_whitespace().next() == Some("/swarm")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SwarmPromptOptions {
    pub(crate) omit_mcp_fallback: bool,
    pub(crate) omit_resumed_roster: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SwarmPromptSections {
    pub(crate) static_prefix: Option<String>,
    pub(crate) identity_header: Option<String>,
    pub(crate) dynamic_suffix: Option<String>,
    pub(crate) sent_roster_hash: Option<String>,
}

/// Single rollback-friendly guard for omitting text `T3_SWARM_ACTION` fallback instructions.
/// Fallback instructions are omitted only when Swarm MCP is injected, auto-approved for the
/// provider/mode without prompting, and the preceding run did not fail with an MCP error.
pub(crate) fn can_omit_mcp_fallback(
    provider: &ProviderId,
    runtime_mode: RuntimeMode,
    interaction_mode: InteractionMode,
    mcp_injected: bool,
    previous_mcp_error: bool,
) -> bool {
    if !mcp_injected || previous_mcp_error || interaction_mode == InteractionMode::Plan {
        return false;
    }
    match provider {
        ProviderId::Claude => matches!(
            runtime_mode,
            RuntimeMode::FullAccess | RuntimeMode::AutoAcceptEdits
        ),
        ProviderId::Codex | ProviderId::OpenCode => runtime_mode == RuntimeMode::FullAccess,
        // agy loads t3rs from its own registry, so injection alone does not guarantee it.
        ProviderId::Antigravity
        | ProviderId::GeminiApp
        | ProviderId::GeminiWeb
        | ProviderId::Mock
        | ProviderId::Unknown(_) => false,
    }
}

pub(crate) fn previous_run_had_mcp_error(previous_run: Option<&Run>) -> bool {
    let Some(run) = previous_run else {
        return false;
    };
    if run.status != RunStatus::Failed {
        return false;
    }
    run.error_message.as_deref().is_some_and(|message| {
        let lower = message.to_ascii_lowercase();
        lower.contains("mcp") || lower.contains("t3rs") || lower.contains("connection")
    })
}

pub(crate) fn swarm_roster_hash(roster: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in roster.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

pub(crate) fn resumed_roster_text(board: &SwarmBoardSnapshot, thread_id: Uuid) -> String {
    let mut out = String::new();
    append_resumed_members(&mut out, board, thread_id);
    out
}

/// Assembles a turn prompt in cache-friendly prefix order:
/// `Project instructions` (static) -> `Swarm static role instructions` -> `Handoff` (semi-dynamic)
/// -> `member identity + Current request / brief` (dynamic) -> `Members` (dynamic tail).
pub(crate) fn assemble_turn_prompt(
    project_instructions: Option<&str>,
    swarm_sections: Option<&SwarmPromptSections>,
    handoff: Option<&str>,
    request_prompt: &str,
    claude_slash: bool,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(instructions) = project_instructions.filter(|s| !s.trim().is_empty()) {
        parts.push(format!("Project instructions:\n{instructions}"));
    }
    if let Some(prefix) = swarm_sections
        .and_then(|s| s.static_prefix.as_deref())
        .filter(|s| !s.is_empty())
    {
        parts.push(prefix.trim_end_matches('\n').to_owned());
    }
    if let Some(handoff) = handoff.filter(|s| !s.is_empty()) {
        parts.push(handoff.to_owned());
    }
    let identity = swarm_sections.and_then(|s| s.identity_header.as_deref());
    let dynamic_body = if claude_slash {
        identity.map(str::to_owned)
    } else if handoff.is_some() {
        Some(match identity {
            Some(id) => format!("{id}\nCurrent request:\n{request_prompt}"),
            None => format!("Current request:\n{request_prompt}"),
        })
    } else {
        Some(match identity {
            Some(id) => format!("{id}\n{request_prompt}"),
            None => request_prompt.to_owned(),
        })
    };
    if let Some(body) = dynamic_body.filter(|s| !s.is_empty()) {
        parts.push(body);
    }
    if let Some(suffix) = swarm_sections
        .and_then(|s| s.dynamic_suffix.as_deref())
        .filter(|s| !s.is_empty())
    {
        parts.push(suffix.trim_end_matches('\n').to_owned());
    }
    parts.join("\n\n")
}

pub(crate) struct SwarmTurn {
    pub(crate) board_id: Uuid,
    pub(super) gemini_worker: bool,
    pub(crate) worker_name: Option<String>,
    pub(super) marker: Option<String>,
}

impl SwarmTurn {
    #[cfg(test)]
    pub(crate) fn prepare(
        board: &SwarmBoardSnapshot,
        thread_id: Uuid,
        provider: ProviderId,
        resumed: bool,
        prompt: &mut String,
    ) -> CoreResult<Self> {
        Self::prepare_with_options(
            board,
            thread_id,
            provider,
            resumed,
            SwarmPromptOptions::default(),
            prompt,
        )
    }

    #[cfg(test)]
    pub(crate) fn prepare_with_options(
        board: &SwarmBoardSnapshot,
        thread_id: Uuid,
        provider: ProviderId,
        resumed: bool,
        options: SwarmPromptOptions,
        prompt: &mut String,
    ) -> CoreResult<Self> {
        let (turn, sections) =
            Self::prepare_sections(board, thread_id, provider, resumed, options)?;
        *prompt = assemble_turn_prompt(None, Some(&sections), None, prompt, false);
        Ok(turn)
    }

    pub(crate) fn prepare_sections(
        board: &SwarmBoardSnapshot,
        thread_id: Uuid,
        provider: ProviderId,
        resumed: bool,
        options: SwarmPromptOptions,
    ) -> CoreResult<(Self, SwarmPromptSections)> {
        Self::prepare_sections_with_lookup(board, thread_id, provider, resumed, options, |key| {
            std::env::var(key).ok()
        })
    }

    pub(super) fn prepare_sections_with_lookup(
        board: &SwarmBoardSnapshot,
        thread_id: Uuid,
        provider: ProviderId,
        resumed: bool,
        options: SwarmPromptOptions,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> CoreResult<(Self, SwarmPromptSections)> {
        let member = live_member(board, thread_id)?;
        let marker = (!matches!(provider, ProviderId::Mock | ProviderId::GeminiApp))
            .then(|| format!("T3_SWARM_ACTION {}", board.board_id));
        let turn = Self {
            board_id: board.board_id,
            gemini_worker: provider == ProviderId::GeminiApp
                && member.role != SwarmRole::Coordinator,
            worker_name: (member.role != SwarmRole::Coordinator).then(|| member.name.clone()),
            marker,
        };
        if provider == ProviderId::GeminiApp {
            return Ok((turn, SwarmPromptSections::default()));
        }
        let mut suffix = if resumed {
            format!("Swarm board {} ({}).\n", board.board_id, member.name)
        } else {
            String::new()
        };
        // These CLI providers use the Worker watchdog for both worker and reviewer turns.
        if matches!(member.role, SwarmRole::Worker | SwarmRole::Reviewer)
            && matches!(
                provider,
                ProviderId::Claude
                    | ProviderId::Codex
                    | ProviderId::OpenCode
                    | ProviderId::Antigravity
            )
        {
            let (tool_calls, wall) = t3_providers::worker_turn_limits(lookup);
            let seconds = wall.as_secs();
            let _ = writeln!(
                suffix,
                "Turn budget resets each turn. The watchdog stops at {tool_calls} tool calls or {seconds} seconds of active time (excluding approval waits). Before either limit, post partial progress to @coordinator if work remains, then end your turn. Reserve a tool call for the report."
            );
        }
        if resumed {
            let sent_roster_hash = if turn.marker.is_some() {
                let roster = resumed_roster_text(board, thread_id);
                let hash = swarm_roster_hash(&roster);
                if !options.omit_resumed_roster {
                    suffix.push_str(&roster);
                }
                Some(hash)
            } else {
                None
            };
            return Ok((
                turn,
                SwarmPromptSections {
                    static_prefix: None,
                    identity_header: None,
                    dynamic_suffix: Some(suffix),
                    sent_roster_hash,
                },
            ));
        }
        let coordinator = member.role == SwarmRole::Coordinator;
        let reviewer = member.role == SwarmRole::Reviewer;
        let report = format!(
            "Work on the assigned brief. Prefer code_index, code_slice, and code_grep over reading whole large files. When finished or blocked, call swarm_post_message once with text starting with @coordinator [done] followed by result:, verified: (commands run and their outcome, or not verified), blockers: and files:. Send one post within the limit of {MAX_MESSAGE_BYTES} bytes (about 1300 Japanese characters); write longer details to a file and list its path. End your turn after posting. Reply to subsequent updates only when you have new information."
        );
        let review = format!(
            "Act as an independent read-only Reviewer in Plan mode. Do not modify files. Prefer code_index, code_slice, and code_grep, and code_diff to inspect changes. When finished, call swarm_post_message once with text starting with @coordinator [review] followed by verdict: pass|fail|uncertain, blocking: (blocking issues or none), non_blocking: (minor notes or none), evidence: (file:line or command output), and next_step: accept|revise|human_review. Send one post within the limit of {MAX_MESSAGE_BYTES} bytes (about 1300 Japanese characters); write longer details to a file and list its path. End your turn after posting. Reply to subsequent updates only when you have new information."
        );
        let lead = format!(
            "Coordinate work using swarm_status, swarm_add_worker, swarm_post_message, swarm_read_board and swarm_kill_worker. Run independent slices in parallel with separate worker contexts. Each brief states the objective, the output expected, boundaries (files or scope the worker owns), an effort budget and a stop condition. When a worker ends without reporting or repeats a result, change the brief or model, or stop it, instead of resending the same request. Keep passed work frozen, and escalate no-undo merges (migrations/secrets/deploy) to the human. Mentions wake the named member. After assigning work, end your turn and wait for results addressed to @coordinator. Each brief and post has a limit of {MAX_MESSAGE_BYTES} bytes (about 1300 Japanese characters); put a longer brief in a file and send its path."
        );
        let instructions = if coordinator {
            lead
        } else if reviewer {
            review
        } else {
            report
        };
        let mut static_prefix = format!("Swarm board {}.\n{instructions}\n", board.board_id);
        if let Some(marker) = &turn.marker {
            if !options.omit_mcp_fallback {
                let examples = if coordinator {
                    r#"{"tool":"swarm_add_worker","name":"reviewer","brief":"Review the changes"}
{"tool":"swarm_post_message","text":"@reviewer Focus on error handling"}
{"tool":"swarm_kill_worker","name":"reviewer"}"#
                } else if reviewer {
                    r#"{"tool":"swarm_post_message","text":"@coordinator [review] verdict: pass blocking: none non_blocking: none evidence: ... next_step: accept"}"#
                } else {
                    r#"{"tool":"swarm_post_message","text":"@coordinator [done] result: ... verified: ... blockers: none files: ..."}"#
                };
                static_prefix.push_str("When swarm MCP is unavailable or requires approval, return plain action lines at the end of your response. The daemon runs those actions after the turn. Use only the lines needed, with your own arguments, and only one method per action.\n");
                if provider == ProviderId::GeminiWeb {
                    // The rendered Gemini answer drops markdown escapes such as `\"`.
                    static_prefix.push_str("Put those action lines in one code block at the very end, so their JSON keeps its backslashes.\n");
                }
                for example in examples.lines() {
                    let _ = writeln!(static_prefix, "{marker} {example}");
                }
            }
            append_live_members(&mut suffix, board);
        }
        Ok((
            turn,
            SwarmPromptSections {
                static_prefix: Some(static_prefix),
                identity_header: Some(format!("You are {}.", member.name)),
                dynamic_suffix: (!suffix.is_empty()).then_some(suffix),
                sent_roster_hash: None,
            },
        ))
    }
}
