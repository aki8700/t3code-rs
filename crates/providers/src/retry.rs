pub(crate) use crate::failure_classifier::TOOL_FAILURE_LOOP_ERROR_CODE;
use crate::failure_classifier::{FailureClass, FailureClassifier};

use std::{sync::Arc, time::Duration};
use t3_core::{
    protocol::StreamEvent,
    traits::{CoreResult, ProviderDriver, TurnRequest},
};
use tokio::sync::mpsc;
use uuid::Uuid;

/// Longest rate-limit wait worth sleeping through; anything longer is treated as a hard stop.
pub const MAX_RETRY_AFTER_SECS: u64 = 120;
pub const MAX_CAPACITY_RETRIES: u32 = 2;

const CAPACITY_RETRY_BASE_SECS: [u64; MAX_CAPACITY_RETRIES as usize] = [5, 20];

fn jittered_capacity_delay(retry_index: u32) -> Duration {
    let base = CAPACITY_RETRY_BASE_SECS[retry_index as usize];
    let jitter_range = (base / 5).max(1);
    let width = jitter_range * 2 + 1;
    let random = Uuid::new_v4();
    let value = u64::from(random.as_bytes()[0]) % width;
    Duration::from_secs(base - jitter_range + value)
}

/// Stream each attempt and resume the latest provider session after rate limiting.
pub async fn run_turn_with_retry(
    driver: Arc<dyn ProviderDriver>,
    mut req: TurnRequest,
    tx: mpsc::UnboundedSender<StreamEvent>,
    auto_resume: bool,
    max_retries: u32,
) -> CoreResult<()> {
    let mut retries = 0;
    loop {
        let (attempt_tx, mut attempt_rx) = mpsc::unbounded_channel();
        let turn = driver.run_turn(req.clone(), attempt_tx);
        tokio::pin!(turn);

        let mut retry_after: Option<u64> = None;
        let mut failure_class = None;
        let mut answered = false;
        let mut handle_event = |event| {
            match &event {
                StreamEvent::SessionStarted {
                    provider_session_id,
                } => {
                    req.resume_session_id = Some(provider_session_id.clone());
                }
                // A retry would ask the first question again.
                StreamEvent::AnswerCompleted { .. } => answered = true,
                StreamEvent::RateLimited {
                    retry_after_secs,
                    message,
                    error_code,
                    ..
                } => {
                    let class = FailureClassifier::classify_rate_limit(
                        driver.provider_id(),
                        message,
                        error_code.as_deref(),
                    );
                    failure_class = Some(class);
                    retry_after = Some(
                        retry_after.map_or(*retry_after_secs, |secs| secs.max(*retry_after_secs)),
                    );
                }
                _ => {}
            }
            let _ = tx.send(event);
        };

        let result = loop {
            tokio::select! {
                _ = tx.closed() => return Ok(()),
                result = &mut turn => break result,
                Some(event) = attempt_rx.recv() => handle_event(event),
            }
        };
        // Preserve events buffered in the same poll in which the driver returned.
        attempt_rx.close();
        while let Ok(event) = attempt_rx.try_recv() {
            handle_event(event);
        }
        result?;
        let Some(retry_after) = retry_after.filter(|retry_after| {
            auto_resume
                && !answered
                && retries < max_retries.min(MAX_CAPACITY_RETRIES)
                && failure_class == Some(FailureClass::Capacity)
                && *retry_after <= MAX_RETRY_AFTER_SECS
        }) else {
            return Ok(());
        };

        let delay = jittered_capacity_delay(retries);
        let provider_wait = Duration::from_secs(retry_after.min(MAX_RETRY_AFTER_SECS));
        let wait = delay.max(provider_wait);
        tokio::select! {
            _ = tx.closed() => return Ok(()),
            _ = tokio::time::sleep(wait) => {}
        }
        retries += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_request;
    use async_trait::async_trait;
    use std::sync::Mutex;
    use t3_core::types::{ProviderHealth, ProviderId};
    use uuid::Uuid;

    #[derive(Default)]
    struct ResumeProbe {
        attempts: Mutex<Vec<Option<String>>>,
        always_limited: bool,
        answer_first: bool,
    }

    #[async_trait]
    impl ProviderDriver for ResumeProbe {
        fn provider_id(&self) -> ProviderId {
            ProviderId::Mock
        }
        async fn health_check(&self) -> ProviderHealth {
            unreachable!()
        }
        async fn interrupt(&self, _: Uuid) -> CoreResult<()> {
            Ok(())
        }
        async fn run_turn(
            &self,
            req: TurnRequest,
            tx: mpsc::UnboundedSender<StreamEvent>,
        ) -> CoreResult<()> {
            let mut attempts = self.attempts.lock().unwrap();
            attempts.push(req.resume_session_id);
            if self.always_limited || attempts.len() == 1 {
                tx.send(StreamEvent::SessionStarted {
                    provider_session_id: "provider-generated-id".into(),
                })
                .unwrap();
                if self.answer_first {
                    tx.send(StreamEvent::AnswerCompleted { final_text: None })
                        .unwrap();
                }
                tx.send(StreamEvent::RateLimited {
                    retry_after_secs: 0,
                    message: "429 at capacity".into(),
                    reset_at: None,
                    error_code: None,
                })
                .unwrap();
            } else {
                tx.send(StreamEvent::Completed { final_text: None })
                    .unwrap();
            }
            Ok(())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn retry_carries_new_session_id_to_second_attempt() {
        let probe = Arc::new(ResumeProbe::default());
        let (tx, mut rx) = mpsc::unbounded_channel();
        run_turn_with_retry(probe.clone(), test_request(ProviderId::Mock), tx, true, 1)
            .await
            .unwrap();
        assert_eq!(
            *probe.attempts.lock().unwrap(),
            vec![None, Some("provider-generated-id".into())]
        );
        assert!(matches!(
            rx.recv().await,
            Some(StreamEvent::SessionStarted { .. })
        ));
        assert!(matches!(
            rx.recv().await,
            Some(StreamEvent::RateLimited { .. })
        ));
        assert!(matches!(
            rx.recv().await,
            Some(StreamEvent::Completed { .. })
        ));
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn limit_after_an_answer_does_not_ask_the_first_question_again() {
        let probe = Arc::new(ResumeProbe {
            answer_first: true,
            ..ResumeProbe::default()
        });
        let (tx, _rx) = mpsc::unbounded_channel();
        run_turn_with_retry(probe.clone(), test_request(ProviderId::Mock), tx, true, 2)
            .await
            .unwrap();
        assert_eq!(probe.attempts.lock().unwrap().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn retry_respects_opt_out_and_retry_limit() {
        for (auto_resume, max_retries, expected_attempts) in
            [(false, 3, 1), (true, 0, 1), (true, 2, 3)]
        {
            let probe = Arc::new(ResumeProbe {
                always_limited: true,
                ..ResumeProbe::default()
            });
            let (tx, _rx) = mpsc::unbounded_channel();
            run_turn_with_retry(
                probe.clone(),
                test_request(ProviderId::Mock),
                tx,
                auto_resume,
                max_retries,
            )
            .await
            .unwrap();
            assert_eq!(probe.attempts.lock().unwrap().len(), expected_attempts);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn capacity_retry_count_is_capped_at_two() {
        let probe = Arc::new(ResumeProbe {
            always_limited: true,
            ..ResumeProbe::default()
        });
        let (tx, _rx) = mpsc::unbounded_channel();

        run_turn_with_retry(probe.clone(), test_request(ProviderId::Claude), tx, true, 9)
            .await
            .unwrap();

        assert_eq!(probe.attempts.lock().unwrap().len(), 3);
    }

    #[test]
    fn capacity_retry_backoff_has_jitter_around_five_and_twenty_seconds() {
        for _ in 0..256 {
            assert!((4..=6).contains(&jittered_capacity_delay(0).as_secs()));
            assert!((16..=24).contains(&jittered_capacity_delay(1).as_secs()));
        }
    }

    /// Sends one rate-limit event per attempt and counts how many attempts were started.
    struct LimitProbe {
        retry_after_secs: u64,
        message: &'static str,
        attempts: Mutex<usize>,
    }

    #[async_trait]
    impl ProviderDriver for LimitProbe {
        fn provider_id(&self) -> ProviderId {
            ProviderId::Mock
        }
        async fn health_check(&self) -> ProviderHealth {
            unreachable!()
        }
        async fn interrupt(&self, _: Uuid) -> CoreResult<()> {
            Ok(())
        }
        async fn run_turn(
            &self,
            _: TurnRequest,
            tx: mpsc::UnboundedSender<StreamEvent>,
        ) -> CoreResult<()> {
            *self.attempts.lock().unwrap() += 1;
            tx.send(StreamEvent::RateLimited {
                retry_after_secs: self.retry_after_secs,
                message: self.message.into(),
                reset_at: None,
                error_code: None,
            })
            .unwrap();
            Ok(())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn retry_bails_out_on_long_wait_or_quota_exhaustion() {
        for (retry_after_secs, message) in [
            (MAX_RETRY_AFTER_SECS + 1, "slow down"),
            (0, "You've hit your limit · resets 9am"),
            (0, "Weekly usage limit reached"),
            (30, "quota exceeded for account"),
        ] {
            let probe = Arc::new(LimitProbe {
                retry_after_secs,
                message,
                attempts: Mutex::new(0),
            });
            let (tx, mut rx) = mpsc::unbounded_channel();
            // Bounded so a regression that sleeps the long wait fails fast instead of hanging.
            tokio::time::timeout(
                Duration::from_secs(5),
                run_turn_with_retry(probe.clone(), test_request(ProviderId::Mock), tx, true, 3),
            )
            .await
            .expect("must not sleep before bailing")
            .unwrap();
            assert_eq!(*probe.attempts.lock().unwrap(), 1, "{message}");
            assert!(matches!(
                rx.recv().await,
                Some(StreamEvent::RateLimited { .. })
            ));
        }
    }
}
