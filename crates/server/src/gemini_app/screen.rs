//! Gemini's windows leave the accessibility tree while the display sleeps or the
//! screen is locked. The app keeps working, so callers wait instead of failing.
use std::time::{Duration, Instant};

/// Keeps the display on until the returned process is dropped. With the display
/// asleep a task makes no progress and reports nothing, for hours if nobody looks.
pub(super) fn keep_on() -> Option<tokio::process::Child> {
    if cfg!(test) || !cfg!(target_os = "macos") {
        return None;
    }
    // -u also wakes a display that is already asleep; -w covers a killed t3d.
    tokio::process::Command::new("/usr/bin/caffeinate")
        .args(["-diu", "-w", &std::process::id().to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .inspect_err(|error| tracing::warn!(%error, "cannot keep the display on"))
        .ok()
}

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
