use super::*;
use std::os::unix::fs::PermissionsExt;

const SAVED_ID: &str = "sidebar.conversation.fixture";
const PROMPT: &str = "resume test";

async fn run_resume(task: bool, scenario: &str) -> (CoreResult<GeminiCliResponse>, Value) {
    let dir = std::env::temp_dir().join(format!("gemini-resume-{}", Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let bin = dir.join("cua.py");
    let state_file = bin.with_extension("json");
    std::fs::write(&bin, include_bytes!("../../tests/fixtures/gemini_cua.py")).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(
        &state_file,
        json!({
            "resume_case": scenario, "busy": 1, "sidebar": false, "chat": 0,
            "draft": "", "sent": "other history", "menu": false, "retried": true,
            "model": "hydrogen", "conversations": [["other history"], ["saved history"]],
            "submitted": []
        })
        .to_string(),
    )
    .unwrap();
    let result = ask_direct(GeminiCliRequest {
        cua_bin: &bin,
        prompt: PROMPT,
        model: Some("hydrogen"),
        effort: Some("high"),
        conversation: Some(SAVED_ID),
        task,
        folder: None,
        mcp_github: false,
        auto_approve: false,
    })
    .await;
    let state: Value = serde_json::from_slice(&std::fs::read(state_file).unwrap()).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    (result, state)
}

#[tokio::test]
async fn resume_recovers_exact_conversation_after_incomplete_sidebar_reads() {
    let results = tokio::join!(
        run_resume(false, "truncated"),
        run_resume(true, "truncated")
    );
    for (result, state) in [results.0, results.1] {
        let response = result.unwrap();
        assert_eq!(response.conversation, SAVED_ID);
        assert_eq!(
            state["conversations"],
            json!([["other history"], ["saved history", PROMPT]])
        );
        assert_eq!(state["submitted"], json!([PROMPT]));
    }
}

#[tokio::test]
async fn resume_never_sends_to_similar_or_unconfirmed_conversation() {
    for task in [false, true] {
        for scenario in ["missing", "stuck"] {
            let (result, state) = run_resume(task, scenario).await;
            let error = result.unwrap_err().to_string();
            if scenario == "missing" {
                assert!(error.contains("/gemini --new"), "{error}");
            }
            assert_eq!(state["submitted"], json!([]));
            assert_eq!(
                state["conversations"],
                json!([["other history"], ["saved history"]])
            );
            assert_eq!(state["chat"], 0);
            assert_eq!(state["draft"], "");
        }
    }
}

#[tokio::test]
async fn resumed_task_reports_provider_failure_without_resending() {
    let (result, state) = run_resume(true, "offline").await;
    assert!(result.unwrap_err().to_string().contains("回答できません"));
    assert_eq!(state["submitted"], json!([PROMPT]));
}
