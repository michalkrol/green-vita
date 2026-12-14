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
//! - Holdoff learning (0.5.30): the late answer was measured on the home
//!   Xbox One; whether cloud servers share it is unknown, and the holdoff
//!   costs up to 280 ms on every early request. Home sessions start with it
//!   on; cloud sessions start with it off and turn it on the first time a
//!   request sent < 280 ms after an IDR is answered > `LATE_ANSWER_MS` late.

use std::sync::atomic::AtomicBool;

use std::time::{Duration, Instant};

pub(crate) const REQUEST_COOLDOWN: Duration = Duration::from_millis(300);
pub(crate) const AFTER_IDR_HOLDOFF_MS: u128 = 280;
const STORM_WINDOW: Duration = Duration::from_secs(4);
const STORM_THRESHOLD: usize = 3;
const STORM_COOLDOWN: Duration = Duration::from_millis(2000);
/// An answer this late to a request sent right after an IDR is the quirk.
const LATE_ANSWER_MS: u128 = 700;
/// A request not answered within this is not attributed to anything.
const ANSWER_GIVE_UP_MS: u128 = 3_000;

/// Holdoff at session start (connection.rs: home = true, cloud = false).
pub(crate) static HOLDOFF_AT_START: AtomicBool = AtomicBool::new(true);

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

#[derive(Debug)]
pub(crate) struct KeyframeGate {
    last_request: Option<Instant>,
    recent: Vec<Instant>,
    deferred: bool,
    deferred_urgent: bool,
    deferred_at: Option<Instant>,
    holdoff: bool,
    /// The last request sent with the holdoff off and the age of the IDR
    /// it followed: (sent at, IDR age at send).
    probe: Option<(Instant, u128)>,
    /// Set once when the holdoff is learned; see `take_learned`.
    learned: Option<u128>,
}

impl Default for KeyframeGate {
    fn default() -> Self {
        Self::new(true)
    }
}

impl KeyframeGate {
    pub(crate) fn new(holdoff: bool) -> Self {
        Self {
            last_request: None,
            recent: Vec::new(),
            deferred: false,
            deferred_urgent: false,
            deferred_at: None,
            holdoff,
            probe: None,
            learned: None,
        }
    }

    pub(crate) fn holdoff(&self) -> bool {
        self.holdoff
    }

    /// The late answer (ms) that switched the holdoff on, once.
    pub(crate) fn take_learned(&mut self) -> Option<u128> {
        self.learned.take()
    }

    fn learn(&mut self, now: Instant, last_idr_age_ms: Option<u128>) {
        let Some((sent_at, idr_age_at_send)) = self.probe else { return };
        let since_send = now.duration_since(sent_at).as_millis();
        match last_idr_age_ms {
            // An IDR arrived after the request: that is the answer.
            Some(age) if age < since_send => {
                self.probe = None;
                let answer_ms = since_send - age;
                if idr_age_at_send < AFTER_IDR_HOLDOFF_MS && answer_ms > LATE_ANSWER_MS {
                    self.holdoff = true;
                    self.learned = Some(answer_ms);
                }
            }
            _ if since_send > ANSWER_GIVE_UP_MS => self.probe = None,
            _ => {}
        }
    }

    /// One poll per session pump. `last_idr_age_ms` is measured at `now`.
    pub(crate) fn poll(
        &mut self,
        now: Instant,
        requested: bool,
        urgent: bool,
        last_idr_age_ms: Option<u128>,
    ) -> Verdict {
        if !self.holdoff {
            self.learn(now, last_idr_age_ms);
        }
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
        if self.holdoff
            && let Some(idr_age_ms) = last_idr_age_ms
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
        if !self.holdoff
            && let Some(idr_age_ms) = last_idr_age_ms
        {
            self.probe = Some((now, idr_age_ms));
        }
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

    #[test]
    fn without_holdoff_a_request_after_an_idr_goes_out() {
        let t0 = Instant::now();
        let mut gate = KeyframeGate::new(false);
        assert_eq!(gate.poll(t0, true, false, Some(100)), SEND);
        assert!(!gate.holdoff());
    }

    #[test]
    fn a_prompt_answer_keeps_the_holdoff_off() {
        let t0 = Instant::now();
        let mut gate = KeyframeGate::new(false);
        assert_eq!(gate.poll(t0, true, false, Some(100)), SEND);
        // The IDR lands 150 ms after the request (age 0 at t0 + 150).
        assert_eq!(gate.poll(t0 + ms(150), false, false, Some(0)), Verdict::Idle);
        assert_eq!(gate.take_learned(), None);
        assert!(!gate.holdoff());
    }

    #[test]
    fn a_late_answer_to_an_early_request_turns_the_holdoff_on() {
        let t0 = Instant::now();
        let mut gate = KeyframeGate::new(false);
        assert_eq!(gate.poll(t0, true, false, Some(100)), SEND);
        // No answer yet at 500 ms (the old IDR is now 600 ms old).
        assert_eq!(gate.poll(t0 + ms(500), false, false, Some(600)), Verdict::Idle);
        // The IDR arrives 1080 ms after the request.
        assert_eq!(gate.poll(t0 + ms(1_100), false, false, Some(20)), Verdict::Idle);
        assert_eq!(gate.take_learned(), Some(1_080));
        assert_eq!(gate.take_learned(), None, "reported once");
        assert!(gate.holdoff());
        // From now on, early requests are held.
        assert!(matches!(
            gate.poll(t0 + ms(1_500), true, false, Some(100)),
            Verdict::Held { newly: true, .. }
        ));
    }

    #[test]
    fn a_late_answer_to_a_normal_request_is_not_the_quirk() {
        let t0 = Instant::now();
        let mut gate = KeyframeGate::new(false);
        // Sent 2 s after the last IDR: a slow answer is just a slow link.
        assert_eq!(gate.poll(t0, true, false, Some(2_000)), SEND);
        assert_eq!(gate.poll(t0 + ms(1_100), false, false, Some(20)), Verdict::Idle);
        assert_eq!(gate.take_learned(), None);
        assert!(!gate.holdoff());
    }

    #[test]
    fn an_unanswered_request_is_forgotten() {
        let t0 = Instant::now();
        let mut gate = KeyframeGate::new(false);
        assert_eq!(gate.poll(t0, true, false, Some(100)), SEND);
        assert_eq!(gate.poll(t0 + ms(3_100), false, false, Some(3_200)), Verdict::Idle);
        // An IDR much later is not attributed to that request.
        assert_eq!(gate.poll(t0 + ms(4_000), false, false, Some(10)), Verdict::Idle);
        assert!(!gate.holdoff());
    }
}
