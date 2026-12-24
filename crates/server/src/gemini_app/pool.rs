//! A slot contains only a bootstrap turn. Claim it before touching the UI.
//! A cancelled or uncertain submission must never return the slot to the pool.
use super::*;
use std::fs;

#[test]
fn only_one_process_can_claim_a_slot() {
    let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
    publish(&root, "sidebar.conversation.test", "seed").unwrap();
    let claims = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8).map(|_| scope.spawn(|| claim(&root))).collect();
        workers
            .into_iter()
            .filter_map(|w| w.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        claims,
        [("sidebar.conversation.test".into(), "seed".into())]
    );
    fs::remove_dir_all(root).unwrap();
}

fn root() -> PathBuf {
    ServerConfig::default().data_dir.join("gemini-ready")
}

fn publish(dir: &Path, id: &str, seed: &str) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join(Uuid::new_v4().to_string());
    fs::write(&path, json!([id, seed]).to_string())?;
    fs::rename(&path, path.with_extension("ready"))
}

fn claim(dir: &Path) -> Option<(String, String)> {
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "ready") {
            continue;
        }
        let claimed = path.with_extension(Uuid::new_v4().to_string());
        if fs::rename(path, &claimed).is_err() {
            continue;
        }
        let slot = fs::read(&claimed)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<(String, String)>(&bytes).ok());
        let _ = fs::remove_file(claimed);
        if let Some((id, seed)) = slot
            && id.starts_with("sidebar.conversation.")
            && !seed.is_empty()
        {
            return Some((id, seed));
        }
    }
    None
}

pub(super) async fn take(desktop: &mut Desktop<'_>) -> CoreResult<Option<String>> {
    if cfg!(test) {
        return Ok(None);
    }
    let Some((id, seed)) = claim(&root()) else {
        return Ok(None);
    };
    desktop.chat_window().await?;
    composer_without_foreign_draft(desktop).await?;
    if select_conversation(desktop, &id).await.is_err() {
        return Ok(None);
    }
    let state = desktop.sidebar(false).await?;
    let controls = nodes(&state);
    if snapshot_complete(&state) && is_seed(&controls, &seed) {
        return Ok(Some(id));
    }
    Ok(None)
}

fn is_seed(controls: &[&Value], seed: &str) -> bool {
    let mut questions = controls.iter().filter(|n| n["role"] == "AXHeading");
    questions
        .next()
        .is_some_and(|n| matches_prompt(&n["description"], seed))
        && questions.count() <= 1
        && button(controls, "stop_button").is_none()
        && answer(controls, seed).is_some_and(|text| ready(&text))
}

fn ready(text: &str) -> bool {
    text.trim_end()
        .lines()
        .next_back()
        .is_some_and(|line| line.trim() == "READY")
}

#[test]
fn seed_allows_a_response_heading_but_no_other_turns() {
    let seed = json!({"role":"AXHeading","description":"seed"});
    let row = json!({"role":"AXRow","children":[{"role":"AXHeading","description":"Gemini"},{"role":"AXStaticText","value":"READY"}]});
    let title = &row["children"][0];
    assert!(is_seed(&[&seed, &row, title], "seed"));
    assert!(!is_seed(&[&seed, &row, title, &seed], "seed"));
    assert!(!is_seed(&[&seed, &row, title], "another"));
    assert!(!ready("NOT READY"));
}

pub async fn prepare_pool(
    bin: &Path,
    count: u8,
    model: &str,
    effort: Option<&str>,
) -> CoreResult<()> {
    for _ in 0..count {
        let seed = format!(
            "T3 ready {}. ツールを使わず READY とだけ回答してください。",
            Uuid::new_v4()
        );
        let response = ask_direct(GeminiCliRequest {
            cua_bin: bin,
            prompt: &seed,
            model: Some(model),
            effort,
            conversation: None,
            task: true,
            folder: None,
            mcp_github: false,
            auto_approve: false,
        })
        .await?;
        if !ready(&response.answer) {
            return Err(failure("Gemini の待機確認に失敗しました"));
        }
        publish(&root(), &response.conversation, &seed).map_err(|e| failure(&e.to_string()))?;
    }
    Ok(())
}
