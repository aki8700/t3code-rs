pub(super) fn validate(_text: &str) -> super::CoreResult<()> {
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
