pub(super) fn validate(text: &str) -> super::CoreResult<()> {
    let normalized = text.trim().to_ascii_lowercase().replace('’', "'");
    let normalized = normalized
        .strip_prefix("gemini の回答\n")
        .or_else(|| normalized.strip_prefix("gemini said\n"))
        .unwrap_or(&normalized);
    let message = normalized.trim_matches(['*', '※', ' ', '.', '。']);
    if matches!(
        message,
        "現在、gemini は回答できません"
            | "現在、geminiは回答できません"
            | "現在、gemini は回答できません。しばらくしてからもう一度お試しください"
            | "現在、geminiは回答できません。しばらくしてからもう一度お試しください"
            | "gemini can't respond right now"
            | "gemini can't respond right now. please try again later"
            | "gemini can't respond right now. try again later"
            | "gemini isn't able to respond right now. try again later"
            | "gemini isn't able to respond right now. please try again later"
    ) {
        return Err(super::failure(
            "現在、Gemini は回答できません。しばらくしてからもう一度お試しください。",
        ));
    }

    // A diagnostic quoted in a successful report is not a failed turn.
    let first = message.lines().next().unwrap_or_default();
    let disconnected = first.contains("remote_tool_device_unreachable")
        || first.contains("client stream disconnected");
    if matches!(
        message,
        "remote_tool_device_unreachable" | "client stream disconnected"
    ) || (disconnected
        && [
            "現在、ローカル mac への接続が切断",
            "現在、ローカルmacへの接続が切断",
            "mac への接続が切断",
            "macへの接続が切断",
            "mac側ストリーム切断",
            "i couldn't complete",
            "i was unable to complete",
            "the connection to the local mac was lost",
            "error: remote_tool_device_unreachable",
            "error: client stream disconnected",
        ]
        .iter()
        .any(|prefix| first.starts_with(prefix)))
    {
        return Err(super::failure(
            "Gemini と Mac の接続が切断されました（REMOTE_TOOL_DEVICE_UNREACHABLE）。作業の完了を確認できません。",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::validate;

    #[test]
    fn rejects_provider_outages() {
        for text in [
            "現在、Gemini は回答できません。しばらくしてからもう一度お試しください。",
            "Gemini can't respond right now. Please try again later.",
            "Gemini isn’t able to respond right now. Try again later.",
        ] {
            assert!(validate(text).is_err(), "{text}");
        }
    }

    #[test]
    fn rejects_device_disconnects() {
        for text in [
            "現在、ローカル Mac への接続が切断（REMOTE_TOOL_DEVICE_UNREACHABLE / Client stream disconnected）しているため、実行できません。",
            "※ Mac側ストリーム切断（REMOTE_TOOL_DEVICE_UNREACHABLE）が続いたため、中断しました。",
            "REMOTE_TOOL_DEVICE_UNREACHABLE",
            "Client stream disconnected.",
            "I couldn't complete the task because the Mac disconnected (REMOTE_TOOL_DEVICE_UNREACHABLE).",
        ] {
            assert!(validate(text).is_err(), "{text}");
        }
    }

    #[test]
    fn allows_reports_that_discuss_errors() {
        for text in [
            "完了。REMOTE_TOOL_DEVICE_UNREACHABLE の検出を追加しました。",
            "REMOTE_TOOL_DEVICE_UNREACHABLE は通信障害を示す識別子です。",
            "Client stream disconnected is the message under test.",
            "「現在、Gemini は回答できません。しばらくしてからもう一度お試しください。」を検出します。",
            "Tests pass.\nClient stream disconnected.",
        ] {
            validate(text).unwrap();
        }
    }
}
