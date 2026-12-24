//! Exit codes below 20 guarantee that the helper never pressed Send.
use super::*;
use tokio::io::AsyncWriteExt;

pub(super) enum Press {
    Unavailable,
    Attempted,
}

async fn run(args: &[&str], text: Option<&str>) -> Option<i32> {
    if cfg!(test) || !cfg!(target_os = "macos") {
        return Some(10);
    }
    let helper = std::env::current_exe().ok()?.with_file_name("t3-gemini-ax");
    let mut child = match Command::new(helper)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return Some(10),
    };
    timeout(Duration::from_secs(10), async {
        if let Some(prompt) = text {
            let mut input = child.stdin.take()?;
            input.write_all(prompt.as_bytes()).await.ok()?;
        }
        child.wait().await.ok()?.code()
    })
    .await
    .ok()
    .flatten()
}

pub(super) async fn model(model: &str) -> bool {
    run(&["model", model], None).await == Some(0)
}

pub(super) async fn submit(prompt: &str) -> CoreResult<Press> {
    match run(&["submit"], Some(prompt)).await {
        Some(10..=14) => Ok(Press::Unavailable),
        Some(15) => Err(failure(
            "送信直前に入力欄か送信ボタンが変化したため中止しました",
        )),
        _ => Ok(Press::Attempted),
    }
}

pub(super) async fn type_prompt(prompt: &str) -> CoreResult<bool> {
    match run(&["type"], Some(prompt)).await {
        Some(10..=14) => Ok(false),
        Some(0) => Ok(true),
        _ => Err(failure(
            "Gemini の入力欄を確認できないため下書きを保護しました",
        )),
    }
}

/// Called under the desktop lock. Hold a shared lease through the entire task,
/// including the interval in which another process is free to use the UI.
pub(super) async fn task_lease() -> CoreResult<Option<std::fs::File>> {
    if cfg!(test) || !cfg!(target_os = "macos") {
        return Ok(None);
    }
    let lease = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(std::env::temp_dir().join("t3-gemini-tasks.lock"))
        .map_err(|e| failure(&e.to_string()))?;
    if std::env::var("T3_GEMINI_IDLE_RESTART").as_deref() == Ok("1") && lease.try_lock().is_ok() {
        if run(&["maintain"], None).await == Some(0) {
            let status = Command::new("/usr/bin/open")
                .args(["-g", "-j", "-a", "Gemini"])
                .status()
                .await
                .map_err(|e| failure(&e.to_string()))?;
            if !status.success() {
                return Err(failure("Gemini を再起動できません"));
            }
        }
        lease.unlock().map_err(|e| failure(&e.to_string()))?;
    }
    lease
        .try_lock_shared()
        .map_err(|e| failure(&e.to_string()))?;
    Ok(Some(lease))
}
