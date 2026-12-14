/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */

//! 0.5.22 measurement: how long after our NACK does the repair arrive?
//!
//! Every NACKed sequence number is stamped when it is handed to the NACK
//! sender. The first packet that later carries that sequence number -- an
//! RTX retransmission, or the original arriving late (reordering) -- closes
//! the stamp and lands in a 1 ms histogram. Stamps older than `GIVE_UP_US`
//! count as unanswered. Observe-only: nothing here changes what is held,
//! NACKed or decoded. This is the data an adaptive repair hold needs.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use super::metrics::METRICS;
use crate::pipeline::media::repair_estimator::{DEFAULT_BUDGET_US, RepairEstimator};

/// A NACK not answered within this is counted as unanswered.
const GIVE_UP_US: u64 = 300_000;
/// Outstanding stamps kept (NACK budget is 64 seqs, so this never binds).
const MAX_OUTSTANDING: usize = 256;
/// Histogram: 1 ms buckets 0..BUCKETS-1, the last one is "BUCKETS-1 ms or more".
const BUCKETS: usize = 101;

/// Who answered a NACK.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    Rtx,
    Original,
}

struct Histograms {
    rtx: [u32; BUCKETS],
    original: [u32; BUCKETS],
    nacked: u64,
    unanswered: u64,
    max_rtx_us: u64,
}

impl Histograms {
    const fn new() -> Self {
        Self {
            rtx: [0; BUCKETS],
            original: [0; BUCKETS],
            nacked: 0,
            unanswered: 0,
            max_rtx_us: 0,
        }
    }
}

static SESSION: Mutex<Histograms> = Mutex::new(Histograms::new());
/// 0.5.30: the adaptive repair window's estimator (same samples).
static ESTIMATOR: Mutex<Option<RepairEstimator>> = Mutex::new(None);
/// Budget last written to the drain log (to log only real changes).
static NOTED_BUDGET_US: AtomicU64 = AtomicU64::new(u64::MAX);
/// Repair budget the CSV `rtx_lat_late` compares against (set per session).
static BUDGET_US: AtomicU64 = AtomicU64::new(17_000);

/// Outstanding NACK stamps, owned by the video RTP stream.
#[derive(Default)]
pub(crate) struct NackClock {
    outstanding: Vec<(u16, u64)>,
}

impl NackClock {
    /// Stamp every seq of the ranges about to be sent as NACKs.
    pub(crate) fn on_nacked(&mut self, ranges: &[(u16, u16)], now_us: u64) {
        self.expire(now_us);
        let mut added = 0u64;
        for &(start, end) in ranges {
            let len = u32::from(end.wrapping_sub(start)) + 1;
            for i in 0..len.min(64) {
                let seq = start.wrapping_add(i as u16);
                if let Some(entry) = self.outstanding.iter_mut().find(|(s, _)| *s == seq) {
                    entry.1 = now_us;
                    continue;
                }
                if self.outstanding.len() >= MAX_OUTSTANDING {
                    self.outstanding.remove(0);
                    if let Ok(mut h) = SESSION.lock() {
                        h.unanswered += 1;
                    }
                    estimate(|e| e.on_unanswered());
                }
                self.outstanding.push((seq, now_us));
                added += 1;
            }
        }
        if added > 0 && let Ok(mut h) = SESSION.lock() {
            h.nacked += added;
        }
    }

    /// A packet carrying `seq` arrived. Returns the NACK-to-arrival delay
    /// when it answered an outstanding NACK.
    pub(crate) fn on_packet(&mut self, seq: u16, now_us: u64, answer: Answer) -> Option<u64> {
        if self.outstanding.is_empty() {
            return None;
        }
        let index = self.outstanding.iter().position(|(s, _)| *s == seq)?;
        let (_, sent_us) = self.outstanding.swap_remove(index);
        let delay_us = now_us.saturating_sub(sent_us);
        record(delay_us, answer);
        Some(delay_us)
    }

    fn expire(&mut self, now_us: u64) {
        let before = self.outstanding.len();
        self.outstanding
            .retain(|(_, sent_us)| now_us.saturating_sub(*sent_us) < GIVE_UP_US);
        let expired = (before - self.outstanding.len()) as u64;
        if expired > 0 && let Ok(mut h) = SESSION.lock() {
            h.unanswered += expired;
        }
        if expired > 0 {
            estimate(|e| {
                for _ in 0..expired {
                    e.on_unanswered();
                }
            });
        }
    }
}

/// Feeds the estimator and publishes the resulting park budget.
fn estimate(update: impl FnOnce(&mut RepairEstimator)) {
    let Ok(mut slot) = ESTIMATOR.lock() else { return };
    let estimator = slot.get_or_insert_with(RepairEstimator::default);
    update(estimator);
    let budget_us = estimator.budget_us();
    drop(slot);
    crate::pipeline::media::assembler::ADAPTIVE_BUDGET_US.store(budget_us, Ordering::Relaxed);
    BUDGET_US.store(budget_us, Ordering::Relaxed);
    METRICS.repair_budget_us.store(budget_us, Ordering::Relaxed);
    let noted = NOTED_BUDGET_US.load(Ordering::Relaxed);
    if noted == u64::MAX || noted.abs_diff(budget_us) >= 3_000 || (noted == 0) != (budget_us == 0) {
        NOTED_BUDGET_US.store(budget_us, Ordering::Relaxed);
        super::drain::note(|| format!("repair budget -> {} ms", budget_us / 1000));
    }
}

fn record(delay_us: u64, answer: Answer) {
    estimate(|e| e.on_repaired(delay_us));
    let bucket = ((delay_us / 1000) as usize).min(BUCKETS - 1);
    if let Ok(mut h) = SESSION.lock() {
        match answer {
            Answer::Rtx => {
                h.rtx[bucket] += 1;
                h.max_rtx_us = h.max_rtx_us.max(delay_us);
            }
            Answer::Original => h.original[bucket] += 1,
        }
    }
    if answer == Answer::Rtx {
        METRICS.rtx_lat_n.fetch_add(1, Ordering::Relaxed);
        METRICS.rtx_lat_max_us.fetch_max(delay_us, Ordering::Relaxed);
        if delay_us > BUDGET_US.load(Ordering::Relaxed) {
            METRICS.rtx_lat_late.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Session start: clear the histograms; `budget_us` = the repair hold in force.
pub(crate) fn begin_session(budget_us: u64) {
    BUDGET_US.store(budget_us, Ordering::Relaxed);
    if let Ok(mut h) = SESSION.lock() {
        *h = Histograms::new();
    }
    // Each session learns its own link (Wi-Fi, console, cloud region).
    if let Ok(mut e) = ESTIMATOR.lock() {
        *e = None;
    }
    NOTED_BUDGET_US.store(u64::MAX, Ordering::Relaxed);
    crate::pipeline::media::assembler::ADAPTIVE_BUDGET_US
        .store(DEFAULT_BUDGET_US, Ordering::Relaxed);
}

/// Session summary for the drain log: totals, percentiles, and the non-empty
/// 1 ms buckets of both histograms.
pub(crate) fn summary() -> String {
    let Ok(h) = SESSION.lock() else {
        return String::new();
    };
    let rtx_n: u32 = h.rtx.iter().sum();
    let orig_n: u32 = h.original.iter().sum();
    let mut out = format!(
        "# rtx timing: nacked={} answered_rtx={} answered_original={} unanswered={} max_rtx_us={} budget_us={}\n",
        h.nacked,
        rtx_n,
        orig_n,
        h.unanswered,
        h.max_rtx_us,
        BUDGET_US.load(Ordering::Relaxed)
    );
    out.push_str(&format!(
        "# rtx ms percentiles: p50={} p75={} p90={} p95={} p99={}\n",
        percentile(&h.rtx, 50),
        percentile(&h.rtx, 75),
        percentile(&h.rtx, 90),
        percentile(&h.rtx, 95),
        percentile(&h.rtx, 99)
    ));
    for (name, hist) in [("rtx", &h.rtx), ("original", &h.original)] {
        let cells: Vec<String> = hist
            .iter()
            .enumerate()
            .filter(|(_, n)| **n > 0)
            .map(|(ms, n)| {
                if ms == BUCKETS - 1 {
                    format!("{ms}+:{n}")
                } else {
                    format!("{ms}:{n}")
                }
            })
            .collect();
        out.push_str(&format!("# {name} ms histogram: {}\n", cells.join(" ")));
    }
    out
}

/// Smallest bucket (ms) at or below which `pct`% of the samples fall; -1 if empty.
fn percentile(hist: &[u32; BUCKETS], pct: u32) -> i64 {
    let total: u64 = hist.iter().map(|n| u64::from(*n)).sum();
    if total == 0 {
        return -1;
    }
    let target = (total * u64::from(pct)).div_ceil(100);
    let mut seen = 0u64;
    for (ms, n) in hist.iter().enumerate() {
        seen += u64::from(*n);
        if seen >= target {
            return ms as i64;
        }
    }
    (BUCKETS - 1) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_answer_and_expire() {
        let mut clock = NackClock::default();
        clock.on_nacked(&[(10, 12), (65_535, 0)], 1_000);
        assert_eq!(clock.outstanding.len(), 5, "wrapping range counted");
        assert_eq!(clock.on_packet(11, 9_000, Answer::Rtx), Some(8_000));
        assert_eq!(clock.on_packet(11, 9_500, Answer::Rtx), None, "answered once");
        assert_eq!(clock.on_packet(0, 4_000, Answer::Original), Some(3_000));
        assert_eq!(clock.on_packet(99, 4_000, Answer::Rtx), None, "never NACKed");
        clock.on_nacked(&[], 1_000 + GIVE_UP_US);
        assert!(clock.outstanding.is_empty(), "stale stamps expire");
    }

    #[test]
    fn percentiles_from_buckets() {
        let mut hist = [0u32; BUCKETS];
        hist[3] = 50;
        hist[9] = 40;
        hist[30] = 10;
        assert_eq!(percentile(&hist, 50), 3);
        assert_eq!(percentile(&hist, 90), 9);
        assert_eq!(percentile(&hist, 95), 30);
        assert_eq!(percentile(&[0; BUCKETS], 50), -1);
    }
}
