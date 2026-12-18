//! What Syrinx did in the last two hours, for /syrinx/health.
//!
//! Twenty-four buckets of five minutes each, held in memory and overwritten
//! in turn. Reading them asks nobody and touches no disk. The field names
//! are the stack's shared `last2h` block, so one panel reads every daemon.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Mutex;

const BUCKETS: usize = 24;
const SECONDS: u64 = 300;
/// Timings kept per bucket for the 95th percentile. Past this many, new
/// timings overwrite old ones in turn.
const SAMPLES: usize = 512;

#[derive(Clone, Default)]
struct Bucket {
    /// Which five minutes this holds: seconds since 1970, divided by 300.
    slot: u64,
    /// Requests that succeeded. Failed ones count only in `failed`, so the
    /// two never overlap, as in the rest of the stack's `last2h` blocks.
    processed: u64,
    failed: u64,
    total_ms: f64,
    max_ms: f64,
    samples: Vec<f64>,
    kinds: BTreeMap<&'static str, u64>,
}

#[derive(Default)]
pub struct Recent(Mutex<Vec<Bucket>>);

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn round(ms: f64) -> f64 {
    (ms * 100.0).round() / 100.0
}

impl Recent {
    /// One request answered: what kind it was, whether it failed, how long it took.
    pub fn note(&self, kind: &'static str, failed: bool, ms: f64) {
        self.note_at(now(), kind, failed, ms)
    }

    fn note_at(&self, now: u64, kind: &'static str, failed: bool, ms: f64) {
        let slot = now / SECONDS;
        let mut buckets = self.0.lock().unwrap();
        buckets.resize(BUCKETS, Bucket::default());
        let b = &mut buckets[(slot % BUCKETS as u64) as usize];
        if b.slot != slot {
            *b = Bucket { slot, ..Bucket::default() };
        }
        if b.samples.len() < SAMPLES {
            b.samples.push(ms);
        } else {
            b.samples[((b.processed + b.failed) as usize) % SAMPLES] = ms;
        }
        if failed {
            b.failed += 1;
        } else {
            b.processed += 1;
        }
        b.total_ms += ms;
        b.max_ms = b.max_ms.max(ms);
        *b.kinds.entry(kind).or_default() += 1;
    }

    pub fn status(&self) -> Value {
        self.status_at(now())
    }

    /// The buckets run oldest first; `bucketStartEpoch` is when the oldest began.
    fn status_at(&self, now: u64) -> Value {
        let newest = now / SECONDS;
        let oldest = newest.saturating_sub(BUCKETS as u64 - 1);
        let buckets = self.0.lock().unwrap();
        let (mut processed, mut failed) = (Vec::new(), Vec::new());
        let (mut total_ms, mut max_ms, mut samples) = (0.0, 0.0f64, Vec::new());
        let mut kinds: BTreeMap<&'static str, u64> = BTreeMap::new();
        for slot in oldest..=newest {
            match buckets.get((slot % BUCKETS as u64) as usize).filter(|b| b.slot == slot) {
                Some(b) => {
                    processed.push(b.processed);
                    failed.push(b.failed);
                    total_ms += b.total_ms;
                    max_ms = max_ms.max(b.max_ms);
                    samples.extend_from_slice(&b.samples);
                    for (k, n) in &b.kinds {
                        *kinds.entry(k).or_default() += n;
                    }
                }
                None => {
                    processed.push(0);
                    failed.push(0);
                }
            }
        }
        let ok: u64 = processed.iter().sum();
        let bad: u64 = failed.iter().sum();
        // Every request was timed, failed or not, so the mean is over both.
        let all = ok + bad;
        samples.sort_by(|a, b| a.total_cmp(b));
        let p95 = samples.get((samples.len() * 95 / 100).min(samples.len().saturating_sub(1))).copied().unwrap_or(0.0);
        json!({
            "bucketSeconds": SECONDS,
            "bucketStartEpoch": oldest * SECONDS,
            "processed": ok,
            "failed": bad,
            "meanMs": if all == 0 { 0.0 } else { round(total_ms / all as f64) },
            "p95Ms": round(p95),
            "maxMs": round(max_ms),
            "byKind": kinds,
            "processedBuckets": processed,
            "failedBuckets": failed,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_hours_are_kept_and_older_buckets_fall_away() {
        let r = Recent::default();
        let start = 1_000_000 * SECONDS;
        r.note_at(start, "sparql", false, 10.0);
        r.note_at(start + 1, "pan", true, 30.0);
        let s = r.status_at(start + 23 * SECONDS);
        assert_eq!(s["processed"], 1);
        assert_eq!(s["failed"], 1);
        assert_eq!(s["meanMs"], 20.0);
        assert_eq!(s["maxMs"], 30.0);
        assert_eq!(s["byKind"]["pan"], 1);
        assert_eq!(s["bucketStartEpoch"], start);
        assert_eq!(s["processedBuckets"].as_array().unwrap().len(), 24);
        assert_eq!(s["processedBuckets"][0], 1);
        assert_eq!(s["failedBuckets"][0], 1);
        // Five minutes later the first bucket is past two hours old.
        let later = r.status_at(start + 24 * SECONDS);
        assert_eq!(later["processed"], 0);
        // And its place is reused without carrying the old counts.
        r.note_at(start + 24 * SECONDS, "sparql", false, 5.0);
        assert_eq!(r.status_at(start + 24 * SECONDS)["processedBuckets"][23], 1);
    }
}
