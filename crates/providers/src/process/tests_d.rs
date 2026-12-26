//! Runs that accept follow-ups between the answers of one Claude process.
use super::*;
use crate::process::{BACKGROUND_GRACE, FOLLOWUP_LIMIT, stream::write_input};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream},
    sync::Notify,
    task::JoinHandle,
    time::sleep,
};

const RESULT: &str = r#"{"type":"result","subtype":"success","result":"ok"}"#;
const BACKGROUND: &str = r#"{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"b1","task_type":"local_bash"}]}"#;
const NO_BACKGROUND: &str = r#"{"type":"system","subtype":"background_tasks_changed","tasks":[]}"#;
const ANSWER_START: &str =
    r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"message_start"}}"#;
const SUBAGENT_OUTPUT: &str = r#"{"type":"assistant","parent_tool_use_id":"toolu_1","message":{"content":[{"type":"tool_use","id":"s1","name":"Bash","input":{"command":"ls"}}]}}"#;
const APPROVAL: &str = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"}}}"#;
const SECOND: Duration = Duration::from_secs(1);
const TICK: Duration = Duration::from_millis(1);

/// `read_events` on a fake stdout. Runs on the paused clock, so no test really waits.
struct Reader {
    stdout: DuplexStream,
    close: oneshot::Receiver<()>,
    stop: oneshot::Receiver<()>,
    events: mpsc::UnboundedReceiver<StreamEvent>,
    steered: Arc<Notify>,
    task: JoinHandle<io::Result<ReadOutcome>>,
}

impl Reader {
    fn new(followups: bool) -> Self {
        let (stdout, output) = tokio::io::duplex(64 * 1024);
        let (close_stdin, close) = oneshot::channel();
        let (stop_process, stop) = oneshot::channel();
        let (tx, events) = mpsc::unbounded_channel();
        let steered = Arc::new(Notify::new());
        let notify = Arc::clone(&steered);
        let task = tokio::spawn(async move {
            read_events(
                output,
                StreamReadContext {
                    provider: ProviderId::Claude,
                    secret: None,
                    tx: &tx,
                    steer: None,
                    control_requests: &ControlRequests::default(),
                    close_stdin,
                    stop_process,
                    idle_timeout: DEFAULT_IDLE_STDOUT_TIMEOUT,
                    tool_profile: t3_core::McpToolProfile::Orchestrator,
                    harness_kind: t3_core::HarnessKind::Standard,
                    followups: followups.then_some(&*notify),
                },
            )
            .await
        });
        Self {
            stdout,
            close,
            stop,
            events,
            steered,
            task,
        }
    }

    /// A reader whose first answer ended while a background task runs.
    async fn answered() -> Self {
        let mut reader = Self::new(true);
        reader.emit(&[BACKGROUND, ANSWER_START, RESULT]).await;
        assert!(reader.is_open());
        reader
    }

    async fn emit(&mut self, lines: &[&str]) {
        for line in lines {
            let line = format!("{line}\n");
            self.stdout.write_all(line.as_bytes()).await.unwrap();
        }
        sleep(TICK).await;
    }

    fn is_open(&mut self) -> bool {
        matches!(
            self.close.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        )
    }

    async fn exit(self) -> ReadOutcome {
        drop((self.stdout, self.stop));
        self.task.await.unwrap().unwrap()
    }
}

fn completed(outcome: &ReadOutcome) -> bool {
    matches!(
        outcome,
        ReadOutcome::Terminal(Some(StreamEvent::Completed { .. }))
            | ReadOutcome::StoppedAfterCompleted(_)
    )
}

#[tokio::test(start_paused = true)]
async fn stdin_closes_at_a_result_without_background_tasks() {
    // An older CLI never reports its background tasks.
    for lines in [&[RESULT][..], &[BACKGROUND, NO_BACKGROUND, RESULT]] {
        let mut reader = Reader::new(true);
        reader.emit(lines).await;
        assert!(!reader.is_open());
        assert!(completed(&reader.exit().await));
    }
}

#[tokio::test(start_paused = true)]
async fn stdin_closes_at_the_first_result_when_followups_are_off_or_the_answer_failed() {
    let limited = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected"}}"#;
    let failed = r#"{"type":"result","subtype":"error_during_execution","result":"boom"}"#;
    for (followups, line) in [(false, RESULT), (true, failed), (true, limited)] {
        let mut reader = Reader::new(followups);
        reader.emit(&[BACKGROUND, line]).await;
        assert!(!reader.is_open(), "{line}");
    }
}

#[tokio::test(start_paused = true)]
async fn stdin_stays_open_for_the_approvals_of_the_answer_after_the_last_task() {
    let mut reader = Reader::answered().await;
    reader.emit(&[NO_BACKGROUND, ANSWER_START, APPROVAL]).await;
    sleep(BACKGROUND_GRACE * 6).await;
    assert!(reader.is_open());
    reader.emit(&[RESULT]).await;
    assert!(!reader.is_open());
    assert!(completed(&reader.exit().await));
}

#[tokio::test(start_paused = true)]
async fn quiet_grace_closes_stdin_when_no_result_follows_the_last_task() {
    let mut reader = Reader::answered().await;
    reader.emit(&[NO_BACKGROUND]).await;
    sleep(BACKGROUND_GRACE - SECOND).await;
    reader
        .emit(&[r#"{"type":"system","subtype":"status"}"#])
        .await;
    sleep(BACKGROUND_GRACE - SECOND).await;
    assert!(reader.is_open(), "output must restart the grace");
    sleep(SECOND).await;
    assert!(!reader.is_open());
    assert!(completed(&reader.exit().await));

    let mut reader = Reader::answered().await;
    reader.emit(&[NO_BACKGROUND, APPROVAL]).await;
    sleep(BACKGROUND_GRACE * 6).await;
    assert!(reader.is_open(), "an open approval must pause the grace");

    // A slow first token is not silence.
    let mut reader = Reader::answered().await;
    reader.emit(&[NO_BACKGROUND]).await;
    reader.steered.notify_one();
    sleep(BACKGROUND_GRACE * 6).await;
    assert!(reader.is_open(), "an accepted follow-up must end the grace");
}

#[tokio::test(start_paused = true)]
async fn stdin_closes_ten_minutes_after_the_last_answer_but_not_during_one() {
    let mut reader = Reader::answered().await;
    for _ in 0..9 {
        sleep(FOLLOWUP_LIMIT / 10).await;
        reader.emit(&[SUBAGENT_OUTPUT]).await;
    }
    assert!(reader.is_open());
    sleep(FOLLOWUP_LIMIT / 10).await;
    assert!(!reader.is_open());

    let mut reader = Reader::answered().await;
    sleep(FOLLOWUP_LIMIT - SECOND).await;
    reader.emit(&[ANSWER_START]).await;
    sleep(FOLLOWUP_LIMIT / 2).await;
    assert!(reader.is_open());
    reader.emit(&[RESULT]).await;
    sleep(FOLLOWUP_LIMIT - SECOND).await;
    assert!(reader.is_open());
    sleep(SECOND).await;
    assert!(!reader.is_open());
}

#[tokio::test(start_paused = true)]
async fn silent_background_task_is_stopped_at_the_idle_timeout_and_completes() {
    let reader = Reader::answered().await;
    let started = tokio::time::Instant::now();
    let (mut stop, stdout) = (reader.stop, reader.stdout);
    let outcome = reader.task.await.unwrap().unwrap();
    assert!(matches!(outcome, ReadOutcome::StoppedAfterCompleted(_)));
    assert!(started.elapsed() <= DEFAULT_IDLE_STDOUT_TIMEOUT);
    assert!(stop.try_recv().is_ok());
    drop(stdout);
}

#[tokio::test(start_paused = true)]
async fn next_answer_gets_new_watchdogs_and_its_own_wall_clock() {
    let call = r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"t","name":"Bash","input":{"command":"make"}}]}}"#;
    // The first answer used up most of the loop limit and hours of background work follow.
    let mut reader = Reader::new(true);
    reader.emit(&[BACKGROUND]).await;
    reader.emit(&[call; 7]).await;
    reader.emit(&[RESULT]).await;
    for _ in 0..12 {
        sleep(Duration::from_secs(600)).await;
        reader.emit(&[SUBAGENT_OUTPUT]).await;
    }
    reader.emit(&[ANSWER_START]).await;
    reader.emit(&[call; 7]).await;
    assert!(!reader.task.is_finished());
    reader.emit(&[call]).await;
    let outcome = reader.task.await.unwrap().unwrap();
    assert!(
        matches!(outcome, ReadOutcome::Stopped(message) if message.contains("tool call repetition"))
    );

    let mut reader = Reader::answered().await;
    reader.steered.notify_one();
    for _ in 0..5 {
        sleep(Duration::from_secs(600)).await;
        reader.emit(&[ANSWER_START]).await;
    }
    assert!(!reader.task.is_finished());
    sleep(Duration::from_secs(601)).await;
    let outcome = reader.task.await.unwrap().unwrap();
    assert!(matches!(outcome, ReadOutcome::Stopped(message) if message.contains("wall-clock")));
}

#[tokio::test(start_paused = true)]
async fn unfinished_next_answer_does_not_count_as_completed() {
    assert!(completed(&Reader::answered().await.exit().await));

    let mut reader = Reader::answered().await;
    reader.emit(&[ANSWER_START]).await;
    assert!(matches!(reader.exit().await, ReadOutcome::Terminal(None)));

    let reader = Reader::answered().await;
    reader.steered.notify_one();
    sleep(TICK).await;
    assert!(matches!(reader.exit().await, ReadOutcome::Terminal(None)));

    // Accepted after stdout closed, before the process was gone.
    let Reader {
        stdout,
        stop,
        steered,
        task,
        ..
    } = Reader::answered().await;
    drop(stdout);
    sleep(TICK).await;
    steered.notify_one();
    drop(stop);
    assert!(matches!(
        task.await.unwrap().unwrap(),
        ReadOutcome::Terminal(None)
    ));

    let reader = Reader::answered().await;
    sleep(Duration::from_secs(500)).await;
    reader.steered.notify_one();
    let (stdout, _stop) = (reader.stdout, reader.stop);
    let started = tokio::time::Instant::now();
    let outcome = reader.task.await.unwrap().unwrap();
    assert!(matches!(outcome, ReadOutcome::Stopped(_)));
    assert!(started.elapsed() >= DEFAULT_IDLE_STDOUT_TIMEOUT);
    drop(stdout);
}

#[tokio::test(start_paused = true)]
async fn each_result_ends_its_own_answer() {
    let mut reader = Reader::answered().await;
    let second = r#"{"type":"result","subtype":"success","result":"second"}"#;
    reader.emit(&[NO_BACKGROUND, ANSWER_START, second]).await;
    let mut answers = Vec::new();
    while let Ok(event) = reader.events.try_recv() {
        if let StreamEvent::AnswerCompleted { final_text } = event {
            answers.push(final_text.unwrap());
        }
    }
    assert_eq!(answers, ["ok", "second"]);
    // The text was already delivered, so the end of the run must not repeat it.
    assert!(matches!(
        reader.exit().await,
        ReadOutcome::Terminal(Some(StreamEvent::Completed { final_text: None }))
    ));
}

#[tokio::test]
async fn closing_stdin_writes_every_accepted_message_first() {
    for _ in 0..20 {
        let mut child = command(Path::new("/bin/cat"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let (steer, receiver) = mpsc::unbounded_channel();
        let (close, closed) = oneshot::channel();
        let sender = tokio::spawn(async move {
            let mut accepted = 0;
            let mut close = Some(close);
            // Larger than the pipe, so the writer is behind when stdin is closed.
            while steer.send(StdinMsg::Steer("x".repeat(1024))).is_ok() {
                accepted += 1;
                if accepted == 200 {
                    close.take().unwrap().send(()).unwrap();
                }
                tokio::task::yield_now().await;
            }
            accepted
        });
        let mut output = String::new();
        let (written, read) = tokio::join!(
            write_input(
                child.stdin.take(),
                Input::StreamJson(json!("first")),
                receiver,
                closed
            ),
            stdout.read_to_string(&mut output),
        );
        written.unwrap();
        read.unwrap();
        let accepted: usize = sender.await.unwrap();
        assert!(accepted >= 200);
        assert_eq!(output.lines().count(), accepted + 1);
        child.wait().await.unwrap();
    }
}

#[tokio::test]
async fn process_that_dies_during_the_next_answer_fails_the_run() {
    for (code, expected) in [(0, "without a turn result"), (3, "exit status: 3")] {
        let fixture = Fixture::new(&format!(
            "IFS= read -r first\nprintf '%s\\n' '{BACKGROUND}' '{RESULT}'\n\
             IFS= read -r next\nprintf '%s\\n' '{ANSWER_START}'\nexit {code}"
        ));
        let driver = ClaudeDriver::new(fixture.binary());
        let mut req = test_request(ProviderId::Claude);
        req.keep_open_for_followups = true;
        let id = req.run_id;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let running = driver.clone();
        let task = tokio::spawn(async move { running.run_turn(req, tx).await });
        assert!(matches!(
            receive(&mut rx).await,
            Some(StreamEvent::AnswerCompleted { .. })
        ));
        assert!(driver.send_steer(id, "next".into()).await.unwrap());
        let event = receive(&mut rx).await;
        assert!(
            matches!(&event, Some(StreamEvent::Failed { message, .. }) if message.contains(expected)),
            "{event:?}"
        );
        task.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn other_providers_close_stdin_at_their_result() {
    let fixture = Fixture::new(&format!(
        "IFS= read -r first\nprintf '%s\\n' '{BACKGROUND}' '{{\"type\":\"result\",\"subtype\":\"success\",\"response\":\"ok\"}}'\n\
         if IFS= read -r extra; then exit 17; fi"
    ));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let config = TurnProcessConfig::new(
        ProviderId::Antigravity,
        command(&fixture.binary()),
        Input::StreamJson(json!("hello")),
        None,
        t3_core::McpToolProfile::Orchestrator,
    )
    .with_followups(true);
    tokio::time::timeout(
        Duration::from_secs(5),
        run_turn_with_idle_timeout(
            &ActiveRunMap::default(),
            Uuid::new_v4(),
            config,
            tx,
            DEFAULT_IDLE_STDOUT_TIMEOUT,
        ),
    )
    .await
    .expect("stdin must close at the result")
    .unwrap();
    while let Some(event) = receive(&mut rx).await {
        assert!(!matches!(event, StreamEvent::AnswerCompleted { .. }));
    }
}
