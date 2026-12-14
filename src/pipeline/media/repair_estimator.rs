//! Adaptive repair window (0.5.30): how long a damaged access unit is parked
//! waiting for its RTX retransmission, learned from this session's measured
//! NACK -> repair delays instead of a fixed 17 ms.
//!
//! Why: the fixed window was tuned on a LAN (repair p90 ~30-38 ms after the
//! NACK). Over the internet (xCloud, out-of-home) a repair needs a full round
//! trip; a window that is too short just adds a freeze to every loss and
//! still ends in artefacts, a window that is too long freezes for nothing.
//!
//! Model: a park's deadline is ~`MARKER_FILL_US` (the assembler's rule-2 fill
//! window) + the park budget after the NACK. Over the last `WINDOW` NACKed
//! sequence numbers (answered or given up) the budget covers the 90th
//! percentile delay, clamped to `[MIN_BUDGET_US, MAX_BUDGET_US]`. When too
//! few NACKs would be repaired even within the maximum budget, parking is
//! pointless and the budget is 0 (no hold). That cut-off has hysteresis: the
//! hold turns off below `HOLD_OFF_SHARE` and back on only above
//! `HOLD_ON_SHARE` (0.5.30 cloud sessions sat near one threshold and flipped
//! between 0 and 45 ms every few NACKs).

/// Samples kept (most recent NACKed sequence numbers).
const WINDOW: usize = 64;
/// Samples needed before the estimate replaces the default.
const MIN_SAMPLES: usize = 16;
/// Budget until enough samples exist: the validated LAN value.
pub(crate) const DEFAULT_BUDGET_US: u64 = 17_000;
/// The assembler's rule-2 fill window that precedes the park.
const MARKER_FILL_US: u64 = 12_000;
/// Slack added on top of the percentile.
const MARGIN_US: u64 = 2_000;
const MIN_BUDGET_US: u64 = 3_000;
/// Longest park (~57 ms after the NACK, ~3.5 frames held) -- user: a
/// ~100 ms freeze is acceptable, a 1 s one is not.
const MAX_BUDGET_US: u64 = 45_000;
/// Share of NACKs repaired within the max deadline below which the hold
/// turns off, and above which it turns back on.
const HOLD_OFF_SHARE: f32 = 0.4;
const HOLD_ON_SHARE: f32 = 0.6;
/// A NACK never answered.
const UNANSWERED: u32 = u32::MAX;

#[derive(Debug)]
pub(crate) struct RepairEstimator {
    delays_us: [u32; WINDOW],
    len: usize,
    next: usize,
    /// Last decision of the hysteresis: false = repairs judged hopeless.
    holding: bool,
}

impl Default for RepairEstimator {
    fn default() -> Self {
        Self {
            delays_us: [0; WINDOW],
            len: 0,
            next: 0,
            holding: true,
        }
    }
}

impl RepairEstimator {
    /// A NACKed sequence number arrived `delay_us` after the NACK.
    pub(crate) fn on_repaired(&mut self, delay_us: u64) {
        self.push(delay_us.min(u64::from(UNANSWERED - 1)) as u32);
    }

    /// A NACKed sequence number never arrived.
    pub(crate) fn on_unanswered(&mut self) {
        self.push(UNANSWERED);
    }

    fn push(&mut self, value: u32) {
        self.delays_us[self.next] = value;
        self.next = (self.next + 1) % WINDOW;
        self.len = (self.len + 1).min(WINDOW);
    }

    /// The park budget (µs) for the next damaged access unit; 0 = no hold.
    pub(crate) fn budget_us(&mut self) -> u64 {
        if self.len < MIN_SAMPLES {
            return DEFAULT_BUDGET_US;
        }
        let mut sorted = self.delays_us;
        let sorted = &mut sorted[..self.len];
        sorted.sort_unstable();
        let max_deadline_us = MARKER_FILL_US + MAX_BUDGET_US;
        let within = sorted
            .iter()
            .filter(|&&d| u64::from(d) <= max_deadline_us)
            .count();
        let share = within as f32 / self.len as f32;
        if self.holding && share < HOLD_OFF_SHARE {
            self.holding = false;
        } else if !self.holding && share > HOLD_ON_SHARE {
            self.holding = true;
        }
        if !self.holding {
            return 0;
        }
        // 90th percentile (nearest rank).
        let rank = (self.len * 9).div_ceil(10).max(1) - 1;
        let p90 = u64::from(sorted[rank]);
        p90.saturating_sub(MARKER_FILL_US)
            .saturating_add(MARGIN_US)
            .clamp(MIN_BUDGET_US, MAX_BUDGET_US)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(estimator: &mut RepairEstimator, delays_ms: &[u64]) {
        for &ms in delays_ms {
            estimator.on_repaired(ms * 1000);
        }
    }

    #[test]
    fn default_until_enough_samples() {
        let mut e = RepairEstimator::default();
        feed(&mut e, &[80; 15]);
        assert_eq!(e.budget_us(), DEFAULT_BUDGET_US);
    }

    #[test]
    fn lan_profile_keeps_a_short_hold() {
        // Measured LAN: p50 11-17 ms, p90 29-38 ms after the NACK.
        let mut e = RepairEstimator::default();
        let mut delays = vec![12u64; 40];
        delays.extend([16; 10]);
        delays.extend([25; 6]);
        delays.extend([33; 8]);
        feed(&mut e, &delays);
        // p90 = 33 ms -> 33 - 12 + 2 = 23 ms park.
        assert_eq!(e.budget_us(), 23_000);
    }

    #[test]
    fn fast_repairs_floor_at_the_minimum() {
        let mut e = RepairEstimator::default();
        feed(&mut e, &[4; 64]);
        assert_eq!(e.budget_us(), MIN_BUDGET_US);
    }

    #[test]
    fn internet_round_trip_is_capped() {
        // ~70 ms repairs: the cap still catches the faster half.
        let mut e = RepairEstimator::default();
        let mut delays = vec![50u64; 40];
        delays.extend([75; 24]);
        feed(&mut e, &delays);
        assert_eq!(e.budget_us(), MAX_BUDGET_US);
    }

    #[test]
    fn hopeless_repairs_turn_the_hold_off() {
        let mut e = RepairEstimator::default();
        feed(&mut e, &[90; 40]);
        for _ in 0..24 {
            e.on_unanswered();
        }
        assert_eq!(e.budget_us(), 0);
    }

    #[test]
    fn many_unanswered_nacks_mean_no_hold() {
        // The server does not retransmit (no RTX): every NACK times out.
        let mut e = RepairEstimator::default();
        for _ in 0..64 {
            e.on_unanswered();
        }
        assert_eq!(e.budget_us(), 0);
    }

    #[test]
    fn hold_does_not_flip_around_one_threshold() {
        // 32 of 64 repaired in time (50 %): inside the 40-60 % band the
        // previous decision stands, in either direction.
        let mut holding = RepairEstimator::default();
        feed(&mut holding, &[20; 32]);
        for _ in 0..32 {
            holding.on_unanswered();
        }
        assert!(holding.budget_us() > 0);

        let mut off = RepairEstimator::default();
        for _ in 0..64 {
            off.on_unanswered();
        }
        assert_eq!(off.budget_us(), 0);
        feed(&mut off, &[20; 32]);
        assert_eq!(off.budget_us(), 0, "50 % is not enough to turn back on");
        feed(&mut off, &[20; 8]); // 40 of 64 = 62 %
        assert!(off.budget_us() > 0);
    }

    #[test]
    fn recovers_when_the_link_improves() {
        let mut e = RepairEstimator::default();
        for _ in 0..64 {
            e.on_unanswered();
        }
        assert_eq!(e.budget_us(), 0);
        feed(&mut e, &[10; 64]);
        assert_eq!(e.budget_us(), MIN_BUDGET_US);
    }
}
