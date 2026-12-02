mod actions;
mod board;
mod prompt;
mod wake;

#[cfg(test)]
mod tests;

pub(crate) use actions::Action;
pub(crate) use prompt::{
    SwarmPromptOptions, SwarmPromptSections, SwarmTurn, assemble_turn_prompt,
    can_omit_mcp_fallback, is_swarm_command, previous_run_had_mcp_error, resumed_roster_text,
    swarm_roster_hash,
};
pub(crate) use wake::{WakeDeliveries, WakeDelivery, silent_end_text_with_context};

use t3_core::{CoreError, CoreResult, SwarmBoardSnapshot, SwarmMember};
use uuid::Uuid;

pub(super) const MAX_WAKE_DEPTH: u8 = 8;
pub(super) const MAX_MESSAGE_BYTES: usize = 4096;
pub(super) const ENDED_ERROR_CHARS: usize = 200;

pub(super) fn live_member(board: &SwarmBoardSnapshot, thread_id: Uuid) -> CoreResult<&SwarmMember> {
    let member = board
        .members
        .iter()
        .find(|member| member.thread_id == thread_id)
        .ok_or_else(|| CoreError::NotFound("swarm member".into()))?;
    if member.state == "killed" {
        return Err(CoreError::InvalidArgument("swarm worker is killed".into()));
    }
    Ok(member)
}

pub(super) fn validate_text(text: &str) -> CoreResult<()> {
    if text.trim().is_empty() || text.len() > MAX_MESSAGE_BYTES {
        return Err(CoreError::InvalidArgument(format!(
            "swarm message must contain 1 to {MAX_MESSAGE_BYTES} bytes; write the details to a file and post a summary with its path"
        )));
    }
    Ok(())
}

pub(super) fn name_byte(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
}

pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 24
        && (name.as_bytes()[0].is_ascii_lowercase() || name.as_bytes()[0].is_ascii_digit())
        && name.bytes().all(name_byte)
}

pub(super) fn mentions_in(text: &str) -> Vec<String> {
    let mut mentions = Vec::new();
    for (at, _) in text.match_indices('@') {
        if text[..at]
            .chars()
            .next_back()
            .is_some_and(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '@'))
        {
            continue;
        }
        let tail = &text[at + 1..];
        let end = tail.bytes().take_while(|&byte| name_byte(byte)).count();
        let name = &tail[..end];
        if valid_name(name)
            && !tail[end..]
                .chars()
                .next()
                .is_some_and(char::is_alphanumeric)
            && !mentions.iter().any(|seen| seen == name)
        {
            mentions.push(name.to_owned());
        }
    }
    mentions
}
