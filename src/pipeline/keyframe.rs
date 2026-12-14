//! Keyframe-request gate: decides when a requested keyframe (RTCP PLI) is
//! actually sent. Pure state machine -- the caller passes the clock, the
//! request/urgent flags and the age of the last IDR, and sends the PLI on
//! `Verdict::Send`. Rules (each from a device session):
//! - 300 ms cooldown between requests.
//! - Storm throttle: 3+ requests in 4 s mean recovery is failing; further
//!   requests wait 2 s (spamming PLIs deepened the console backlog) --
//!   unless urgent (0.5.23: the picture is frozen waiting for the IDR; the
//!   2 s wait made freezes last 1-2.5 s).
//! - IDR holdoff (0.5.25): a request sent within ~190 ms of an IDR's arrival
//!   is answered ~1.08 s late, so requests younger than
//!   `AFTER_IDR_HOLDOFF_MS` after an IDR are held, sent once the holdoff
//!   passes, and voided if a newer IDR arrives meanwhile.

use std::time::{Duration, Instant};

pub(crate) const REQUEST_COOLDOWN: Duration = Duration::from_millis(300);
pub(crate) const AFTER_IDR_HOLDOFF_MS: u128 = 280;
const STORM_WINDOW: Duration = Duration::from_secs(4);
const STORM_THRESHOLD: usize = 3;
const STORM_COOLDOWN: Duration = Duration::from_millis(2000);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Nothing requested or held.
    Idle,
    /// Held by the IDR holdoff; `newly` on the first poll that holds it.
    Held { newly: bool, idr_age_ms: u128 },
    /// Requested, but the cooldown has not passed yet.
    Cooldown,
    /// Send a PLI now. `urgent_in_storm`: the urgent flag skipped the storm
    /// cooldown (counted as `kf_urgent`).
    Send { urgent_in_storm: bool },
}

#[derive(Debug, Default)]
pub(crate) struct KeyframeGate {
    last_request: Option<Instant>,
    recent: Vec<Instant>,
    deferred: bool,
    deferred_urgent: bool,
    deferred_at: Option<Instant>,
}

impl KeyframeGate {
    /// One poll per session pump. `last_idr_age_ms` is measured at `now`.
    pub(crate) fn poll(
        &mut self,
        now: Instant,
        requested: bool,
        urgent: bool,
        last_idr_age_ms: Option<u128>,
    ) -> Verdict {
        // A held request is void once a newer IDR has arrived since it was held.
        if let Some(held_at) = self.deferred_at
            && last_idr_age_ms.is_some_and(|age| age < now.duration_since(held_at).as_millis())
        {
            self.clear_deferral();
        }
        let urgent = urgent || self.deferred_urgent;
        if !(requested || self.deferred) {
            return Verdict::Idle;
        }
        if let Some(idr_age_ms) = last_idr_age_ms
            && idr_age_ms < AFTER_IDR_HOLDOFF_MS
        {
            let newly = !self.deferred;
            self.deferred = true;
            self.deferred_urgent = urgent;
            self.deferred_at.get_or_insert(now);
            return Verdict::Held { newly, idr_age_ms };
        }
        self.clear_deferral();
        self.recent.retain(|at| now.duration_since(*at) < STORM_WINDOW);
        let storm = self.recent.len() >= STORM_THRESHOLD;
        let cooldown = if storm && !urgent {
            STORM_COOLDOWN
        } else {
            REQUEST_COOLDOWN
        };
        if self
            .last_request
            .is_some_and(|at| now.duration_since(at) < cooldown)
        {
            return Verdict::Cooldown;
        }
        self.recent.push(now);
        self.last_request = Some(now);
        Verdict::Send {
            urgent_in_storm: storm && urgent,
        }
    }

    fn clear_deferral(&mut self) {
        self.deferred = false;
        self.deferred_urgent = false;
        self.deferred_at = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    const SEND: Verdict = Verdict::Send {
        urgent_in_storm: false,
    };

    #[test]
    fn idle_without_a_request() {
        let mut gate = KeyframeGate::default();
        assert_eq!(gate.poll(Instant::now(), false, true, None), Verdict::Idle);
    }

    #[test]
    fn first_request_goes_out_then_300_ms_cooldown() {
        let t0 = Instant::now();
        let mut gate = KeyframeGate::default();
        assert_eq!(gate.poll(t0, true, false, None), SEND);
        assert_eq!(gate.poll(t0 + ms(299), true, false, None), Verdict::Cooldown);
        assert_eq!(gate.poll(t0 + ms(300), true, false, None), SEND);
    }

    #[test]
    fn storm_waits_two_seconds_unless_urgent() {
        let t0 = Instant::now();
        let mut gate = KeyframeGate::default();
        for i in 0..3 {
            assert_eq!(gate.poll(t0 + ms(300 * i), true, false, None), SEND);
        }
        // 3 requests in 4 s: storm. 300 ms is no longer enough...
        let t = t0 + ms(900);
        assert_eq!(gate.poll(t, true, false, None), Verdict::Cooldown);
        // ...unless the picture is frozen (urgent).
        assert_eq!(
            gate.poll(t, true, true, None),
            Verdict::Send {
                urgent_in_storm: true
            }
        );
        // Not urgent: needs the full 2 s.
        assert_eq!(gate.poll(t + ms(1_999), true, false, None), Verdict::Cooldown);
        assert_eq!(gate.poll(t + ms(2_000), true, false, None), SEND);
    }

    #[test]
    fn request_right_after_an_idr_is_held_then_sent() {
        let t0 = Instant::now();
        let mut gate = KeyframeGate::default();
        // IDR arrived 100 ms ago: hold.
        assert_eq!(
            gate.poll(t0, true, true, Some(100)),
            Verdict::Held {
                newly: true,
                idr_age_ms: 100
            }
        );
        // Still inside the holdoff, no new request: still held, not "newly".
        assert_eq!(
            gate.poll(t0 + ms(100), false, false, Some(200)),
            Verdict::Held {
                newly: false,
                idr_age_ms: 200
            }
        );
        // Holdoff passed: the held request goes out without a new one.
        assert_eq!(gate.poll(t0 + ms(180), false, false, Some(280)), SEND);
        assert_eq!(gate.poll(t0 + ms(500), false, false, Some(600)), Verdict::Idle);
    }

    #[test]
    fn held_request_is_void_when_a_newer_idr_arrives() {
        let t0 = Instant::now();
        let mut gate = KeyframeGate::default();
        assert!(matches!(gate.poll(t0, true, false, Some(50)), Verdict::Held { .. }));
        // 250 ms later the last IDR is only 20 ms old: a newer IDR arrived
        // after the hold, so the request is void.
        assert_eq!(gate.poll(t0 + ms(250), false, false, Some(20)), Verdict::Idle);
        assert_eq!(gate.poll(t0 + ms(600), false, false, Some(370)), Verdict::Idle);
    }

    #[test]
    fn held_urgency_survives_until_the_send() {
        let t0 = Instant::now();
        let mut gate = KeyframeGate::default();
        for i in 0..3 {
            assert_eq!(gate.poll(t0 + ms(300 * i), true, false, None), SEND);
        }
        // Storm; an urgent request lands inside an IDR holdoff.
        let t = t0 + ms(700);
        assert!(matches!(gate.poll(t, true, true, Some(10)), Verdict::Held { .. }));
        // Holdoff over: still urgent, so the storm cooldown is skipped.
        assert_eq!(
            gate.poll(t + ms(270), false, false, Some(280)),
            Verdict::Send {
                urgent_in_storm: true
            }
        );
    }
}
