use crate::{ServerState, VERSION, coordinator::RunCoordinator};
use axum::{
    Extension,
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    response::Response,
};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use std::collections::{HashSet, VecDeque};
use t3_core::{
    AuthIdentity, SequencedWsServerMessage, TELEMETRY_ENABLED, WsClientMessage, WsServerMessage,
};
use tokio_stream::wrappers::{BroadcastStream, errors::BroadcastStreamRecvError};
use uuid::Uuid;

pub(crate) const CONTROL_LANE_CAP: usize = 256;
pub(crate) const DELTA_LANE_CAP: usize = 128;

pub(crate) fn serialize_with_seq(
    message: &WsServerMessage,
    seq: u64,
) -> serde_json::Result<String> {
    serde_json::to_string(&SequencedWsServerMessage {
        message: message.clone(),
        seq,
    })
}

/// Three-lane bounded per-client outbound queue:
/// 1. Control lane (never dropped by delta bursts; drained first).
/// 2. Latest-state lane (`RunUsageUpdated` coalesced per thread_id).
/// 3. Droppable delta lane (`Delta`, `ShellOutput`, `TurnItemAdded`; drops oldest & schedules `Resync`).
#[derive(Debug, Default)]
pub(crate) struct ClientLaneQueue {
    control: VecDeque<WsServerMessage>,
    latest: Vec<(Uuid, WsServerMessage)>,
    delta: VecDeque<WsServerMessage>,
    events_lost: bool,
    pending_resync: bool,
}

impl ClientLaneQueue {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub(crate) fn events_lost(&self) -> bool {
        self.events_lost
    }

    /// When the control lane is full, send its oldest message before accepting more input.
    #[must_use = "send the returned control message before accepting more input"]
    pub(crate) fn push(&mut self, msg: WsServerMessage) -> Option<WsServerMessage> {
        match &msg {
            WsServerMessage::RunUsageUpdated { thread_id, .. } => {
                let thread_id = *thread_id;
                if let Some((_, slot)) = self
                    .latest
                    .iter_mut()
                    .find(|(existing_id, _)| *existing_id == thread_id)
                {
                    *slot = msg;
                } else {
                    self.latest.push((thread_id, msg));
                }
            }
            WsServerMessage::Delta { .. }
            | WsServerMessage::ShellOutput { .. }
            | WsServerMessage::TurnItemAdded { .. } => {
                if self.delta.len() >= DELTA_LANE_CAP {
                    self.delta.pop_front();
                    self.events_lost = true;
                    self.pending_resync = true;
                }
                self.delta.push_back(msg);
            }
            WsServerMessage::Hello { .. }
            | WsServerMessage::PendingRequest { .. }
            | WsServerMessage::PendingResolved { .. }
            | WsServerMessage::RunStarted { .. }
            | WsServerMessage::RunStatusChanged { .. }
            | WsServerMessage::ThreadStatusChanged { .. }
            | WsServerMessage::Resync { .. }
            | WsServerMessage::Error { .. }
            | WsServerMessage::SubagentUpdated { .. }
            | WsServerMessage::SwarmUpdated { .. }
            | WsServerMessage::ShellFinished { .. } => {
                let ready = if self.control.len() == CONTROL_LANE_CAP {
                    self.control.pop_front()
                } else {
                    None
                };
                self.control.push_back(msg);
                return ready;
            }
        }
        None
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.control.is_empty()
            && !self.pending_resync
            && self.latest.is_empty()
            && self.delta.is_empty()
    }

    pub(crate) fn is_control_full(&self) -> bool {
        self.control.len() >= CONTROL_LANE_CAP
    }

    pub(crate) fn pop(&mut self) -> Option<WsServerMessage> {
        if let Some(msg) = self.control.pop_front() {
            return Some(msg);
        }
        if self.pending_resync {
            self.pending_resync = false;
            return Some(WsServerMessage::Resync { thread_id: None });
        }
        if !self.latest.is_empty() {
            let (_, msg) = self.latest.remove(0);
            return Some(msg);
        }
        self.delta.pop_front()
    }

    #[cfg(test)]
    async fn send_batch(
        &mut self,
        socket: &mut (impl Sink<Message> + Unpin),
        messages: impl IntoIterator<Item = WsServerMessage>,
        seq: &mut u64,
    ) -> bool {
        for msg in messages {
            if let Some(ready) = self.push(msg)
                && !send(socket, &ready, seq).await
            {
                return false;
            }
        }
        while let Some(msg) = self.pop() {
            if !send(socket, &msg, seq).await {
                return false;
            }
        }
        true
    }
}

pub(crate) async fn upgrade(
    State(state): State<ServerState>,
    Extension(identity): Extension<AuthIdentity>,
    upgrade: WebSocketUpgrade,
) -> Response {
    upgrade
        .max_message_size(64 * 1024)
        .max_frame_size(64 * 1024)
        .on_upgrade(move |socket| run(socket, state.coordinator, identity))
}

async fn run(socket: WebSocket, coordinator: RunCoordinator, identity: AuthIdentity) {
    let (mut sink, incoming) = socket.split();
    let events = BroadcastStream::new(coordinator.subscribe());
    let mut seq: u64 = 0;
    if !send(
        &mut sink,
        &WsServerMessage::Hello {
            server_version: VERSION.into(),
            telemetry_enabled: TELEMETRY_ENABLED,
            auth_method: identity.method,
        },
        &mut seq,
    )
    .await
    {
        return;
    }
    drive_session(
        sink,
        incoming,
        events,
        HashSet::new(),
        Some(coordinator),
        seq,
    )
    .await;
}

async fn drive_session<S, R, E, Ev>(
    mut sink: S,
    mut incoming: R,
    mut events: Ev,
    mut subscriptions: HashSet<Uuid>,
    coordinator: Option<RunCoordinator>,
    mut seq: u64,
) where
    S: Sink<Message> + Unpin,
    R: Stream<Item = Result<Message, E>> + Unpin,
    Ev: Stream<Item = Result<WsServerMessage, BroadcastStreamRecvError>> + Unpin,
{
    let mut queue = ClientLaneQueue::new();
    let mut pending_pong = false;
    let mut needs_flush = false;
    let mut events_closed = false;

    loop {
        let has_outbound = needs_flush || pending_pong || !queue.is_empty();
        if events_closed && !has_outbound {
            let _ = sink.close().await;
            return;
        }
        let can_recv_events = !events_closed && !queue.is_control_full();
        tokio::select! {
            incoming_msg = incoming.next() => {
                match incoming_msg {
                    Some(Ok(Message::Text(text))) => {
                        match serde_json::from_str(&text) {
                            Ok(WsClientMessage::Subscribe { thread_id })
                                if subscriptions.insert(thread_id) =>
                            {
                                if let Some(coord) = &coordinator {
                                    for request in coord.pending(thread_id).await {
                                        if let Some(ready) =
                                            queue.push(WsServerMessage::PendingRequest { request })
                                        {
                                            if !send(&mut sink, &ready, &mut seq).await {
                                                return;
                                            }
                                            needs_flush = false;
                                        }
                                    }
                                }
                            }
                            Ok(WsClientMessage::Unsubscribe { thread_id }) => {
                                subscriptions.remove(&thread_id);
                            }
                            Ok(WsClientMessage::Ping) => {
                                pending_pong = true;
                            }
                            Ok(_) => {}
                            Err(_) => {
                                let err = WsServerMessage::Error {
                                    message: "invalid WebSocket message".into(),
                                };
                                if let Some(ready) = queue.push(err) {
                                    if !send(&mut sink, &ready, &mut seq).await {
                                        return;
                                    }
                                    needs_flush = false;
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                    _ => {}
                }
            }
            event = events.next(), if can_recv_events => {
                match event {
                    Some(Ok(event)) => {
                        if is_visible(&event, &subscriptions)
                            && let Some(ready) = queue.push(event)
                        {
                            if !send(&mut sink, &ready, &mut seq).await {
                                return;
                            }
                            needs_flush = false;
                        }
                    }
                    Some(Err(BroadcastStreamRecvError::Lagged(skipped))) => {
                        tracing::debug!(skipped, "WebSocket client lagged behind broadcast channel");
                        let resync = WsServerMessage::Resync { thread_id: None };
                        if let Some(ready) = queue.push(resync) {
                            if !send(&mut sink, &ready, &mut seq).await {
                                return;
                            }
                            needs_flush = false;
                        }
                    }
                    None => {
                        events_closed = true;
                    }
                }
            }
            res = std::future::poll_fn(|cx| {
                if needs_flush {
                    Pin::new(&mut sink).poll_flush(cx)
                } else {
                    Pin::new(&mut sink).poll_ready(cx)
                }
            }), if has_outbound => {
                if res.is_err() {
                    return;
                }
                if needs_flush {
                    needs_flush = false;
                } else if pending_pong {
                    pending_pong = false;
                    if Pin::new(&mut sink)
                        .start_send(Message::Text(r#"{"type":"pong"}"#.into()))
                        .is_err()
                    {
                        return;
                    }
                    needs_flush = true;
                } else if let Some(msg) = queue.pop() {
                    seq = seq.saturating_add(1);
                    let Ok(text) = serialize_with_seq(&msg, seq) else {
                        return;
                    };
                    if Pin::new(&mut sink)
                        .start_send(Message::Text(text.into()))
                        .is_err()
                    {
                        return;
                    }
                    needs_flush = true;
                }
            }
        }
    }
}

fn is_visible(event: &WsServerMessage, subscriptions: &HashSet<Uuid>) -> bool {
    match event {
        WsServerMessage::Delta { thread_id, .. }
        | WsServerMessage::TurnItemAdded { thread_id, .. }
        | WsServerMessage::RunUsageUpdated { thread_id, .. } => subscriptions.contains(thread_id),
        WsServerMessage::ShellOutput { thread_id, .. }
        | WsServerMessage::ShellFinished { thread_id, .. } => {
            thread_id.is_none_or(|tid| subscriptions.contains(&tid))
        }
        WsServerMessage::SwarmUpdated { board, .. } => board
            .members
            .iter()
            .any(|member| subscriptions.contains(&member.thread_id)),
        _ => true,
    }
}

async fn send(
    socket: &mut (impl Sink<Message> + Unpin),
    message: &WsServerMessage,
    seq: &mut u64,
) -> bool {
    *seq = seq.saturating_add(1);
    match serialize_with_seq(message, *seq) {
        Ok(text) => socket.send(Message::Text(text.into())).await.is_ok(),
        Err(_) => false,
    }
}

#[cfg(test)]
mod lane_queue_tests {
    use super::*;
    use t3_core::{DeltaChannel, ShellStream};

    #[tokio::test]
    async fn pending_controls_survive_a_burst_larger_than_the_control_lane() {
        let mut queue = ClientLaneQueue::new();
        let mut wire = Vec::<Message>::new();
        let mut seq = 0;
        let thread_id = Uuid::new_v4();
        let controls = (1..=CONTROL_LANE_CAP + 2).map(|n| WsServerMessage::PendingResolved {
            thread_id,
            request_id: Uuid::from_u128(n as u128),
        });
        assert!(queue.send_batch(&mut wire, controls, &mut seq).await);
        assert!(!queue.events_lost());
        assert_eq!(wire.len(), CONTROL_LANE_CAP + 2);
        for (index, frame) in wire.iter().enumerate() {
            let data: serde_json::Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
            let n = index + 1;
            assert_eq!(data["type"], "pending_resolved");
            assert_eq!(data["request_id"], Uuid::from_u128(n as u128).to_string());
            assert_eq!(data["seq"], n);
        }
    }

    #[tokio::test]
    async fn mixed_bursts_resync_once_each_and_sequence_only_the_delivered_frames() {
        use t3_core::{TurnItem, TurnItemKind};
        let mut queue = ClientLaneQueue::new();
        let thread_id = Uuid::new_v4();
        let run_id = Uuid::new_v4();
        let deltas: Vec<_> = (0..DELTA_LANE_CAP + 3)
            .map(|i| match i % 3 {
                0 => WsServerMessage::Delta {
                    thread_id,
                    run_id,
                    channel: DeltaChannel::Assistant,
                    text: i.to_string(),
                },
                1 => WsServerMessage::ShellOutput {
                    exec_id: run_id,
                    thread_id: Some(thread_id),
                    stream: ShellStream::Stdout,
                    chunk: i.to_string(),
                },
                _ => WsServerMessage::TurnItemAdded {
                    thread_id,
                    item: TurnItem {
                        id: Uuid::new_v4(),
                        thread_id,
                        run_id,
                        ordinal: i as i64,
                        kind: TurnItemKind::AssistantMessage,
                        summary: None,
                        payload: serde_json::Value::Null,
                        raw_bytes: 0,
                        compressed_bytes: None,
                        created_at: chrono::Utc::now(),
                    },
                },
            })
            .collect();
        let control = WsServerMessage::PendingResolved {
            thread_id,
            request_id: Uuid::new_v4(),
        };
        let usage = |input_tokens| WsServerMessage::RunUsageUpdated {
            thread_id,
            run_id,
            input_tokens,
            context_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        };
        let mut wire = Vec::<Message>::new();
        let mut seq = 0;
        for _ in 0..2 {
            let batch = [usage(10)]
                .into_iter()
                .chain(deltas.iter().cloned())
                .chain([control.clone(), usage(20)]);
            assert!(queue.send_batch(&mut wire, batch, &mut seq).await);
            assert!(queue.events_lost());
        }

        // The first three events span all droppable variants. The rest retain FIFO order.
        let expected = [
            control,
            WsServerMessage::Resync { thread_id: None },
            usage(20),
        ];
        let one_burst = expected.iter().chain(&deltas[3..]);
        assert_eq!(wire.len(), 2 * (3 + DELTA_LANE_CAP));
        for (index, (frame, msg)) in wire.iter().zip(one_burst.cycle()).enumerate() {
            let mut data: serde_json::Value =
                serde_json::from_str(frame.to_text().unwrap()).unwrap();
            assert_eq!(
                data.as_object_mut().unwrap().remove("seq"),
                Some((index + 1).into())
            );
            assert_eq!(data, serde_json::to_value(msg).unwrap());
        }
    }

    #[test]
    fn filling_the_delta_lane_exactly_preserves_every_event_without_a_resync() {
        let mut queue = ClientLaneQueue::new();
        for i in 0..DELTA_LANE_CAP {
            assert!(
                queue
                    .push(WsServerMessage::Delta {
                        thread_id: Uuid::nil(),
                        run_id: Uuid::nil(),
                        channel: DeltaChannel::Assistant,
                        text: i.to_string(),
                    })
                    .is_none()
            );
        }
        assert!(!queue.events_lost());
        for i in 0..DELTA_LANE_CAP {
            assert!(
                matches!(queue.pop(), Some(WsServerMessage::Delta { text, .. }) if text == i.to_string())
            );
        }
        assert!(queue.pop().is_none());
    }

    #[test]
    fn run_usage_updated_coalesces_to_latest_per_thread() {
        let mut queue = ClientLaneQueue::new();
        let thread_a = Uuid::new_v4();
        let thread_b = Uuid::new_v4();
        let run_id = Uuid::new_v4();

        assert!(
            queue
                .push(WsServerMessage::RunUsageUpdated {
                    thread_id: thread_a,
                    run_id,
                    context_tokens: 100,
                    input_tokens: 100,
                    output_tokens: 10,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                })
                .is_none()
        );
        assert!(
            queue
                .push(WsServerMessage::RunUsageUpdated {
                    thread_id: thread_b,
                    run_id,
                    context_tokens: 200,
                    input_tokens: 200,
                    output_tokens: 20,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                })
                .is_none()
        );
        assert!(
            queue
                .push(WsServerMessage::RunUsageUpdated {
                    thread_id: thread_a,
                    run_id,
                    context_tokens: 999,
                    input_tokens: 999,
                    output_tokens: 88,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                })
                .is_none()
        );

        let msg1 = queue.pop().expect("coalesced thread_a usage");
        assert!(matches!(
            msg1,
            WsServerMessage::RunUsageUpdated {
                thread_id,
                input_tokens: 999,
                output_tokens: 88,
                ..
            } if thread_id == thread_a
        ));
        let msg2 = queue.pop().expect("coalesced thread_b usage");
        assert!(matches!(
            msg2,
            WsServerMessage::RunUsageUpdated {
                thread_id,
                input_tokens: 200,
                ..
            } if thread_id == thread_b
        ));
        assert!(queue.pop().is_none());
    }

    #[test]
    fn serialize_with_seq_injects_seq_field_into_existing_json() {
        let msg = WsServerMessage::Resync { thread_id: None };
        let baseline: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&msg).unwrap()).unwrap();
        let with_seq: serde_json::Value =
            serde_json::from_str(&serialize_with_seq(&msg, 42).unwrap()).unwrap();
        assert_eq!(with_seq["type"], baseline["type"]);
        assert_eq!(with_seq["seq"], serde_json::json!(42));
    }

    #[tokio::test]
    async fn slow_client_prioritizes_control_coalesces_usage_and_drops_deltas() {
        use std::pin::Pin;
        use std::sync::{Arc, Mutex};
        use std::task::{Context, Poll, Waker};
        use tokio::sync::Notify;

        #[derive(Default)]
        struct GateState {
            open: bool,
            waker: Option<Waker>,
        }

        struct SlowSink {
            frames: Arc<Mutex<Vec<Message>>>,
            gate: Arc<Mutex<GateState>>,
            first_started: Arc<Notify>,
            notified_first: bool,
        }

        impl Sink<Message> for SlowSink {
            type Error = ();

            fn poll_ready(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), ()>> {
                Poll::Ready(Ok(()))
            }

            fn start_send(mut self: Pin<&mut Self>, item: Message) -> Result<(), ()> {
                self.frames.lock().unwrap().push(item);
                if !self.notified_first {
                    self.notified_first = true;
                    self.first_started.notify_one();
                }
                Ok(())
            }

            fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), ()>> {
                let mut gate = self.gate.lock().unwrap();
                if gate.open {
                    Poll::Ready(Ok(()))
                } else {
                    gate.waker = Some(cx.waker().clone());
                    Poll::Pending
                }
            }

            fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), ()>> {
                Poll::Ready(Ok(()))
            }
        }

        let frames = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new(Mutex::new(GateState::default()));
        let first_started = Arc::new(Notify::new());
        let sink = SlowSink {
            frames: frames.clone(),
            gate: gate.clone(),
            first_started: first_started.clone(),
            notified_first: false,
        };

        let thread_id = Uuid::new_v4();
        let run_id = Uuid::new_v4();
        let (tx, rx) = tokio::sync::broadcast::channel(512);
        let subscriptions = HashSet::from([thread_id]);

        let session = tokio::spawn(drive_session(
            sink,
            futures_util::stream::pending::<Result<Message, ()>>(),
            BroadcastStream::new(rx),
            subscriptions,
            None,
            0,
        ));

        tx.send(WsServerMessage::Delta {
            thread_id,
            run_id,
            channel: DeltaChannel::Assistant,
            text: "first".into(),
        })
        .unwrap();
        first_started.notified().await;

        for i in 0..(DELTA_LANE_CAP + 5) {
            tx.send(WsServerMessage::Delta {
                thread_id,
                run_id,
                channel: DeltaChannel::Assistant,
                text: format!("d{i}"),
            })
            .unwrap();
        }
        tx.send(WsServerMessage::RunUsageUpdated {
            thread_id,
            run_id,
            context_tokens: 100,
            input_tokens: 100,
            output_tokens: 10,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        })
        .unwrap();
        tx.send(WsServerMessage::RunUsageUpdated {
            thread_id,
            run_id,
            context_tokens: 250,
            input_tokens: 250,
            output_tokens: 25,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        })
        .unwrap();
        let req_id = Uuid::new_v4();
        tx.send(WsServerMessage::PendingResolved {
            thread_id,
            request_id: req_id,
        })
        .unwrap();
        drop(tx);

        // Give the session loop a chance to drain all broadcast events while flush is stalled.
        for _ in 0..200 {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        {
            let mut g = gate.lock().unwrap();
            g.open = true;
            if let Some(waker) = g.waker.take() {
                waker.wake();
            }
        }
        session.await.unwrap();

        let captured = frames.lock().unwrap();
        let decoded: Vec<serde_json::Value> = captured
            .iter()
            .map(|frame| serde_json::from_str(frame.to_text().unwrap()).unwrap())
            .collect();
        assert_eq!(decoded.len(), 1 + 3 + DELTA_LANE_CAP);
        assert_eq!(decoded[0]["type"], "delta");
        assert_eq!(decoded[0]["text"], "first");
        assert_eq!(decoded[1]["type"], "pending_resolved");
        assert_eq!(decoded[1]["request_id"], req_id.to_string());
        assert_eq!(decoded[2]["type"], "resync");
        assert_eq!(decoded[3]["type"], "run_usage_updated");
        assert_eq!(decoded[3]["input_tokens"], 250);
        assert_eq!(decoded[4]["type"], "delta");
        assert_eq!(decoded[4]["text"], "d5");
        for (idx, frame) in decoded.iter().enumerate() {
            assert_eq!(frame["seq"], idx + 1);
        }
    }
}
