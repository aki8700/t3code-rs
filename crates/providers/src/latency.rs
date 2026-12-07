use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};
use t3_core::ProviderId;

pub const MAX_SAMPLES: usize = 64;
const SAMPLE_TTL: Duration = Duration::from_secs(3600);

pub type LatencyKey = (ProviderId, String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LatencyStats {
    pub count: usize,
    pub p50_ms: u64,
    pub p90_ms: u64,
    pub last_ms: u64,
}

pub struct LatencyTracker {
    samples: HashMap<LatencyKey, VecDeque<(Instant, u64)>>,
    now: Box<dyn Fn() -> Instant + Send + Sync>,
}

impl Default for LatencyTracker {
    fn default() -> Self {
        Self::with_clock(Instant::now)
    }
}

impl LatencyTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_clock(now: impl Fn() -> Instant + Send + Sync + 'static) -> Self {
        Self {
            samples: HashMap::new(),
            now: Box::new(now),
        }
    }

    pub fn record_ttft(&mut self, provider: ProviderId, model: impl Into<String>, ttft_ms: u64) {
        let now = (self.now)();
        self.samples.retain(|_, samples| {
            while samples
                .front()
                .is_some_and(|(at, _)| now.duration_since(*at) >= SAMPLE_TTL)
            {
                samples.pop_front();
            }
            !samples.is_empty()
        });
        let samples = self.samples.entry((provider, model.into())).or_default();
        if samples.len() == MAX_SAMPLES {
            samples.pop_front();
        }
        samples.push_back((now, ttft_ms));
    }

    /// Returns the nearest-rank percentile for a fraction in the range 0..=1.
    pub fn percentile_ms(&self, key: &LatencyKey, p: f64) -> Option<u64> {
        let mut fresh = self.fresh_samples(key)?;
        fresh.sort_unstable();
        percentile(&fresh, p)
    }

    pub fn snapshot(&self, key: &LatencyKey) -> Option<LatencyStats> {
        let mut fresh = self.fresh_samples(key)?;
        let last_ms = *fresh.last()?;
        fresh.sort_unstable();
        Some(LatencyStats {
            count: fresh.len(),
            p50_ms: percentile(&fresh, 0.5)?,
            p90_ms: percentile(&fresh, 0.9)?,
            last_ms,
        })
    }

    fn fresh_samples(&self, key: &LatencyKey) -> Option<Vec<u64>> {
        let now = (self.now)();
        Some(
            self.samples
                .get(key)?
                .iter()
                .filter(|(at, _)| now.duration_since(*at) < SAMPLE_TTL)
                .map(|(_, ms)| *ms)
                .collect(),
        )
    }
}

fn percentile(samples: &[u64], p: f64) -> Option<u64> {
    if samples.is_empty() {
        return None;
    }
    let rank = (samples.len() as f64 * p).ceil() as usize;
    samples.get(rank.clamp(1, samples.len()) - 1).copied()
}

/// Keeps the first (incumbent) candidate unless the lowest p50 beats it by more than the buffer.
/// With no measurements, returns the first candidate in the supplied order.
pub fn pick_lowest_ttft<'a>(
    candidates: &'a [LatencyKey],
    stats: &HashMap<LatencyKey, LatencyStats>,
    buffer_ms: u64,
) -> Option<&'a LatencyKey> {
    let incumbent = candidates.first()?;
    let fastest = candidates
        .iter()
        .filter_map(|key| stats.get(key).map(|sample| (key, sample.p50_ms)))
        .min_by_key(|(_, p50_ms)| *p50_ms);
    let Some((fastest, fastest_ms)) = fastest else {
        return Some(incumbent);
    };
    if stats
        .get(incumbent)
        .is_some_and(|sample| sample.p50_ms.saturating_sub(fastest_ms) <= buffer_ms)
    {
        Some(incumbent)
    } else {
        Some(fastest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };

    #[test]
    fn reports_nearest_rank_and_preserves_last_sample() {
        let mut tracker = LatencyTracker::new();
        let key = (ProviderId::Mock, "model".to_owned());
        for ms in [60, 90, 30, 10, 50, 80, 100, 70, 40, 20] {
            tracker.record_ttft(key.0.clone(), &key.1, ms);
        }
        assert_eq!(
            tracker.snapshot(&key),
            Some(LatencyStats {
                count: 10,
                p50_ms: 50,
                p90_ms: 90,
                last_ms: 20,
            })
        );
        assert_eq!(tracker.percentile_ms(&key, -1.0), Some(10));
        assert_eq!(tracker.percentile_ms(&key, 2.0), Some(100));
        assert_eq!(
            tracker.snapshot(&(ProviderId::Mock, "other".to_owned())),
            None
        );
    }

    #[test]
    fn samples_expire_individually_at_one_hour() {
        let elapsed = Arc::new(AtomicU64::new(0));
        let start = Instant::now();
        let mut tracker = LatencyTracker::with_clock({
            let elapsed = Arc::clone(&elapsed);
            move || start + Duration::from_secs(elapsed.load(Ordering::Relaxed))
        });
        let key = (ProviderId::Mock, "model".to_owned());
        tracker.record_ttft(key.0.clone(), &key.1, 10);
        elapsed.store(1, Ordering::Relaxed);
        tracker.record_ttft(key.0.clone(), &key.1, 99);
        elapsed.store(3600, Ordering::Relaxed);
        assert_eq!(tracker.percentile_ms(&key, 0.0), Some(99));
        assert_eq!(tracker.snapshot(&key).unwrap().count, 1);
        elapsed.store(3601, Ordering::Relaxed);
        assert_eq!(tracker.snapshot(&key), None);
    }

    #[test]
    fn ring_evicts_the_oldest_sample() {
        let mut tracker = LatencyTracker::new();
        let key = (ProviderId::Mock, "model".to_owned());
        for ms in 0..=64 {
            tracker.record_ttft(key.0.clone(), &key.1, ms);
        }
        assert_eq!(tracker.snapshot(&key).unwrap().count, 64);
        assert_eq!(tracker.percentile_ms(&key, 0.0), Some(1));
    }

    #[test]
    fn keeps_the_incumbent_inside_the_buffer() {
        let mut tracker = LatencyTracker::new();
        let incumbent = (ProviderId::Mock, "incumbent".to_owned());
        let challenger = (ProviderId::Claude, "challenger".to_owned());
        tracker.record_ttft(incumbent.0.clone(), &incumbent.1, 110);
        tracker.record_ttft(challenger.0.clone(), &challenger.1, 100);
        let stats = HashMap::from([
            (incumbent.clone(), tracker.snapshot(&incumbent).unwrap()),
            (challenger.clone(), tracker.snapshot(&challenger).unwrap()),
        ]);
        let candidates = [incumbent.clone(), challenger.clone()];
        assert_eq!(pick_lowest_ttft(&candidates, &stats, 10), Some(&incumbent));
        assert_eq!(pick_lowest_ttft(&candidates, &stats, 9), Some(&challenger));
        let switched = [challenger.clone(), incumbent.clone()];
        assert_eq!(pick_lowest_ttft(&switched, &stats, 10), Some(&challenger));
        assert_eq!(
            pick_lowest_ttft(&candidates, &HashMap::new(), 10),
            Some(&incumbent)
        );
        assert_eq!(pick_lowest_ttft(&[], &stats, 10), None);
    }
}
