//! Gemini's windows leave the accessibility tree while the display sleeps or the
//! screen is locked. The app keeps working, so callers wait instead of failing.
use std::time::{Duration, Instant};

/// Waits until windows can be read. Returns how long that took.
pub(super) async fn wait_until_readable() -> Duration {
    let started = Instant::now();
    if !hidden().await {
        return Duration::ZERO;
    }
    tracing::info!("display is asleep or locked; Gemini automation waits");
    while hidden().await {
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    // The windows come back shortly after the display does.
    tokio::time::sleep(Duration::from_secs(3)).await;
    started.elapsed()
}

#[cfg(any(test, not(target_os = "macos")))]
async fn hidden() -> bool {
    false
}

#[cfg(all(not(test), target_os = "macos"))]
async fn hidden() -> bool {
    core_graphics::display::CGDisplay::main().is_asleep() || locked().await
}

#[cfg(all(not(test), target_os = "macos"))]
async fn locked() -> bool {
    tokio::process::Command::new("/usr/sbin/ioreg")
        .args(["-n", "Root", "-d1"])
        .kill_on_drop(true)
        .output()
        .await
        .is_ok_and(|out| {
            String::from_utf8_lossy(&out.stdout).contains(r#""CGSSessionScreenIsLocked"=Yes"#)
        })
}
