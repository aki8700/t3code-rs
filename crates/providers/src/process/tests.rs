#[cfg(unix)]
use super::startup;
use super::{
    ActiveProcess, ActiveRunMap, ControlRequests, DEFAULT_IDLE_STDOUT_TIMEOUT, Input, StdinMsg,
    TOOL_FAILURE_LOOP_NOTICE, command,
    lifecycle::{
        GroupCleanup, RunGuard, classify_group_signal_error, interrupt, parse_idle_timeout,
        send_control_response, send_steer, signal_group, wait_for_exit,
    },
    run::{TurnProcessConfig, run_turn_with_idle_timeout},
    stream::{
        ReadOutcome, StreamReadContext, detect_fatal_stderr_limit, normalize_process_start_time,
        process_start_time, read_events, read_tail_watching_limit,
    },
    warn_agent_of_tool_failure,
};
use crate::{ClaudeDriver, CodexDriver, OpenCodeDriver, test_request};
use serde_json::{Value, json};
use std::{
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Duration,
};
use t3_core::{
    protocol::StreamEvent,
    traits::ProviderDriver,
    types::{McpInjectionSpec, PendingResponse, ProviderId, TurnItemKind},
};
use tokio::sync::{mpsc, oneshot, watch};
use uuid::Uuid;

pub(super) struct Fixture(pub(super) PathBuf);

impl Fixture {
    pub(super) fn new(script: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("t3-provider-fixture-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("cli");
        fs::write(&file, format!("#!/bin/sh\nset -eu\n{script}\n")).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
        Self(dir)
    }

    pub(super) fn binary(&self) -> PathBuf {
        self.0.join("cli")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) async fn receive(rx: &mut mpsc::UnboundedReceiver<StreamEvent>) -> Option<StreamEvent> {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap();
        if matches!(event, Some(StreamEvent::ProcessStarted { .. })) {
            continue;
        }
        return event;
    }
}

pub(super) async fn assert_processes_exited(pid: u32, grandchild: i32) {
    let pids = format!("{pid},{grandchild}");
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let output = command(Path::new("ps"))
                .args(["-o", "stat=", "-p", &pids])
                .output()
                .await
                .unwrap();
            // A killed descendant can briefly remain as a zombie until its new parent reaps it.
            if output.stderr.is_empty()
                && String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .all(|status| status.trim_start().starts_with('Z'))
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("a process is still running after group cleanup");
}

pub(super) async fn check_group_cleanup(interrupt_turn: bool) {
    let fixture = Fixture::new(
        r#"
trap '' TERM
/bin/sleep 60 &
printf '{"type":"system","session_id":"%s:%s"}\n' "$$" "$!"
wait
"#,
    );
    let driver = ClaudeDriver::new(fixture.binary());
    let req = test_request(ProviderId::Claude);
    let id = req.run_id;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let running = driver.clone();
    let task = tokio::spawn(async move { running.run_turn(req, tx).await });
    let Some(StreamEvent::SessionStarted {
        provider_session_id,
    }) = receive(&mut rx).await
    else {
        panic!("fixture did not start");
    };
    let (pid, grandchild) = provider_session_id.split_once(':').unwrap();
    let pid = pid.parse().unwrap();
    let grandchild = grandchild.parse().unwrap();
    // SAFETY: getpgid only queries process metadata.
    #[expect(
        unsafe_code,
        reason = "test queries child process group ID via libc::getpgid"
    )]
    let pgid = unsafe { libc::getpgid(grandchild) };
    assert_eq!(pgid, pid as i32);
    if interrupt_turn {
        driver.interrupt(id).await.unwrap();
        let event = receive(&mut rx).await;
        assert!(
            matches!(event, Some(StreamEvent::Failed { message, .. }) if message == "interrupted")
        );
        task.await.unwrap().unwrap();
    } else {
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
    }
    assert!(!driver.send_steer(id, "late".into()).await.unwrap());
    assert_processes_exited(pid, grandchild).await;
}

pub(super) async fn assert_idle_group_cleanup(wait_script: &str, expected_failure: &str) {
    let fixture = Fixture::new(&format!(
        r#"
/bin/sleep 60 >/dev/null &
printf '{{"type":"system","session_id":"%s:%s"}}\n' "$$" "$!"
{wait_script}
"#,
    ));
    let active = ActiveRunMap::default();
    let run_id = Uuid::new_v4();
    let mut cmd = command(&fixture.binary());
    cmd.arg("--print").arg("hello");
    let (tx, mut rx) = mpsc::unbounded_channel();
    tokio::time::timeout(
        Duration::from_secs(3),
        run_turn_with_idle_timeout(
            &active,
            run_id,
            TurnProcessConfig::new(
                ProviderId::Claude,
                cmd,
                Input::None,
                None,
                t3_core::McpToolProfile::Orchestrator,
            ),
            tx,
            Duration::from_secs(1),
        ),
    )
    .await
    .expect("idle timeout must terminate hung CLI")
    .unwrap();

    let first = receive(&mut rx).await;
    let Some(StreamEvent::SessionStarted {
        provider_session_id,
    }) = first
    else {
        panic!("expected fixture session, received {first:?}");
    };
    let (pid, grandchild) = provider_session_id.split_once(':').unwrap();
    assert_processes_exited(pid.parse().unwrap(), grandchild.parse().unwrap()).await;
    assert!(matches!(
        receive(&mut rx).await,
        Some(StreamEvent::Failed { message, .. }) if message.contains(expected_failure)
    ));
    assert!(receive(&mut rx).await.is_none());
    assert!(active.lock().unwrap().is_empty());
}

pub(super) async fn run_claude_fixture(script: &str, idle: Duration) -> Vec<StreamEvent> {
    let fixture = Fixture::new(script);
    let (tx, mut rx) = mpsc::unbounded_channel();
    tokio::time::timeout(
        Duration::from_secs(5),
        run_turn_with_idle_timeout(
            &ActiveRunMap::default(),
            Uuid::new_v4(),
            TurnProcessConfig::new(
                ProviderId::Claude,
                command(&fixture.binary()),
                Input::None,
                None,
                t3_core::McpToolProfile::Orchestrator,
            ),
            tx,
            idle,
        ),
    )
    .await
    .expect("idle timeout must end the run")
    .unwrap();
    let mut events = Vec::new();
    while let Some(event) = receive(&mut rx).await {
        events.push(event);
    }
    events
}

pub(super) fn assert_completed_after_t3d_stop(events: &[StreamEvent]) {
    assert!(
        matches!(events.last(), Some(StreamEvent::Completed { final_text: Some(text) }) if text == "ok"),
        "{events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            StreamEvent::Item { kind: TurnItemKind::SystemNotice, summary: Some(summary), .. }
                if summary.contains("t3d stopped")
        )),
        "{events:?}"
    );
}

// A CLI can emit its turn result and then stay alive (e.g. waiting on a
// background task). Killing it is t3d's cleanup, not a provider failure.

/// Runs a Claude turn whose CLI asks permission to run `ls -la`, answers it through
/// `respond_request`, and returns the single line the CLI read back from stdin.
pub(super) async fn answer_control_request(approved: bool, payload: Value) -> Value {
    let fixture = Fixture::new(
        r#"
case " $* " in
    *" --permission-mode default --permission-prompt-tool stdio "*) ;;
    *) exit 9 ;;
esac
IFS= read -r first
printf '%s\n' '{"type":"control_request","request_id":"cli-req-1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls -la"}}}'
IFS= read -r answer
printf '%s\n' "$answer" > "$(dirname "$0")/answer.json"
printf '%s\n' '{"type":"result","result":"ok"}'
if IFS= read -r unexpected; then
    exit 17
fi
"#,
    );
    let driver = ClaudeDriver::new(fixture.binary());
    let req = test_request(ProviderId::Claude);
    let run_id = req.run_id;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let running = driver.clone();
    let task = tokio::spawn(async move { running.run_turn(req, tx).await });

    let Some(StreamEvent::PendingApproval { request }) = receive(&mut rx).await else {
        panic!("expected a pending approval");
    };
    assert_eq!(request.title, "Bash");
    assert_eq!(request.payload["command"], "ls -la");
    let resp = PendingResponse {
        request_id: request.id,
        approved,
        payload,
    };
    assert!(driver.respond_request(run_id, resp.clone()).await.unwrap());
    // The request is consumed once answered, so a repeated answer is refused.
    assert!(!driver.respond_request(run_id, resp).await.unwrap());
    assert!(matches!(
        receive(&mut rx).await,
        Some(StreamEvent::Completed { .. })
    ));
    task.await.unwrap().unwrap();

    let answer = fs::read_to_string(fixture.0.join("answer.json")).unwrap();
    serde_json::from_str(&answer).unwrap()
}

#[tokio::test]
async fn poisoned_active_run_map_and_failing_process_continue_without_panicking() {
    let active = ActiveRunMap::default();
    let poison_target = Arc::clone(&active);
    let _ = std::thread::spawn(move || {
        let _guard = poison_target.lock().unwrap();
        panic!("simulate mutex poison");
    })
    .join();
    assert!(active.is_poisoned());

    // Control operations on a poisoned ActiveRunMap must not panic.
    let missing = Uuid::new_v4();
    assert!(!send_steer(&active, missing, "hello".into()));
    assert!(!send_control_response(
        &active,
        missing,
        &PendingResponse {
            request_id: Uuid::new_v4(),
            approved: true,
            payload: Value::Null,
        },
    ));
    interrupt(&active, missing).await.unwrap();

    // A process exiting immediately with a failure status must report Failed without panicking.
    let failing = Fixture::new("exit 1");
    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn_with_idle_timeout(
        &active,
        Uuid::new_v4(),
        TurnProcessConfig::new(
            ProviderId::Claude,
            command(&failing.binary()),
            Input::None,
            None,
            t3_core::McpToolProfile::Orchestrator,
        ),
        tx,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    let mut saw_failed = false;
    while let Some(event) = receive(&mut rx).await {
        if matches!(event, StreamEvent::Failed { .. }) {
            saw_failed = true;
        }
    }
    assert!(saw_failed, "expected Failed event from exiting CLI");

    // Subsequent turns continue normally on the recovered ActiveRunMap.
    let succeeding = Fixture::new(r#"printf '{"type":"result","result":"recovered"}\n'"#);
    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn_with_idle_timeout(
        &active,
        Uuid::new_v4(),
        TurnProcessConfig::new(
            ProviderId::Claude,
            command(&succeeding.binary()),
            Input::None,
            None,
            t3_core::McpToolProfile::Orchestrator,
        ),
        tx,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    let mut completed = None;
    while let Some(event) = receive(&mut rx).await {
        if let StreamEvent::Completed { final_text } = event {
            completed = final_text;
        }
    }
    assert_eq!(completed.as_deref(), Some("recovered"));
}

#[path = "idle_timeout_tests.rs"]
mod idle_timeout_tests;
#[path = "tests_a.rs"]
mod tests_a;
#[path = "tests_b.rs"]
mod tests_b;
#[path = "tests_c.rs"]
mod tests_c;
#[path = "tests_d.rs"]
mod tests_d;
