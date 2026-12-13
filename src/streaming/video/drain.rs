/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! 0.5.16: decoder drain (PIPELINE-REDESIGN-2026-12-13 §8).
//!
//! sceAvcdec hands out at most one picture per decode call (`numOfElm` 1), so
//! a picture it keeps back once (`hw_buffered`, a "park") is never released:
//! the screen runs one frame (~17 ms) further behind per park for the rest of
//! the session. Every AU now carries a sequence number in its pts and the
//! picture that comes out carries its own AU's number, so the difference is
//! the number of parked pictures (`dec_lag`).
//!
//! Hidden setting `decoder_drain` (applies at the next stream start):
//! 0 = off (readout only), 1 = empty the decoder with `sceAvcdecDecodeStop`
//! right before an IDR, 2 = recreate the decoder right before an IDR,
//! 3 = let each decode call hand out up to [`MULTI_SLOTS`] pictures (written
//! into the same buffer, newest last), so a parked picture leaves at the next
//! call without any keyframe.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, Instant};

pub(crate) const MODE_OFF: u8 = 0;
pub(crate) const MODE_STOP: u8 = 1;
pub(crate) const MODE_RECREATE: u8 = 2;
pub(crate) const MODE_MULTI: u8 = 3;

/// Hidden `decoder_drain` setting, stored at stream start.
pub(crate) static DECODER_DRAIN: AtomicU8 = AtomicU8::new(MODE_OFF);
/// 0.5.17: tag AU pts with sequence numbers (the `dec_lag` readout). Off by
/// default: the first 0.5.16 session (tags on) decoded only ~30 fps with the
/// call itself still ~2.3 ms; this switch A/Bs whether the tags cause it.
/// Without tags `dec_lag` is -1 and the drain policy counts parks instead.
pub(crate) static PTS_TAGS: AtomicBool = AtomicBool::new(false);
/// Set by the decode thread while a drain waits for an IDR; the RTC pump
/// turns it into a keyframe request.
pub(crate) static DRAIN_KEYFRAME_REQUEST: AtomicBool = AtomicBool::new(false);

/// Output slots per decode call in [`MODE_MULTI`].
pub(crate) const MULTI_SLOTS: usize = 4;
/// Decodes after a drain that use the widest present gap, so the restarted
/// decoder is not fed back-to-back while it warms up.
pub(crate) const POST_DRAIN_SLOW_FRAMES: u32 = 30;
/// No park for this long before a drain is asked for (lets a startup burst
/// finish parking first, so one drain clears all of it).
const SETTLE: Duration = Duration::from_secs(1);
/// Minimum time between drains.
const COOLDOWN: Duration = Duration::from_secs(5);
/// Keyframe re-request interval while a drain waits for an IDR.
const REASK: Duration = Duration::from_secs(1);

/// The output slot count for a decode call in `mode`.
pub(crate) fn output_slots(mode: u8) -> usize {
    if mode == MODE_MULTI { MULTI_SLOTS } else { 1 }
}

/// Decides when the decoder is drained. Pure state machine; the decode thread
/// feeds it what each decode call did.
#[derive(Debug)]
pub(crate) struct DrainPolicy {
    mode: u8,
    /// Parked depth measured right after the last drain (0 at start). A
    /// drain is due only when the depth rises above it, so a decoder that
    /// always keeps one picture after a restart does not drain in a loop.
    floor: u32,
    /// The next measured depth becomes the floor.
    floor_pending: bool,
    /// Depth read back from the pts tags; `None` until a picture echoes one.
    lag: Option<u32>,
    /// Parks since the decoder started or was last drained: the depth when
    /// the decoder does not echo pts.
    parks: u32,
    last_park_at: Option<Instant>,
    last_drain_at: Option<Instant>,
    pending_since: Option<Instant>,
    last_ask_at: Option<Instant>,
}

impl DrainPolicy {
    pub(crate) fn new(mode: u8) -> Self {
        Self {
            mode,
            floor: 0,
            floor_pending: false,
            lag: None,
            parks: 0,
            last_park_at: None,
            last_drain_at: None,
            pending_since: None,
            last_ask_at: None,
        }
    }

    pub(crate) fn mode(&self) -> u8 {
        self.mode
    }

    /// Depth read back from the pts tags, if the decoder echoes them.
    pub(crate) fn lag(&self) -> Option<u32> {
        self.lag
    }

    /// Pictures held inside the decoder, best estimate.
    pub(crate) fn depth(&self) -> u32 {
        self.lag.unwrap_or(self.parks)
    }

    pub(crate) fn floor(&self) -> u32 {
        self.floor
    }

    pub(crate) fn pending(&self) -> bool {
        self.pending_since.is_some()
    }

    fn drains(&self) -> bool {
        self.mode == MODE_STOP || self.mode == MODE_RECREATE
    }

    /// A decode call kept the AU without handing out a picture.
    pub(crate) fn on_parked(&mut self, now: Instant) {
        self.parks = self.parks.saturating_add(1);
        self.last_park_at = Some(now);
    }

    /// A decode call handed out a picture; `lag` from its pts tag. Returns
    /// the new floor when this was the first picture after a drain.
    pub(crate) fn on_picture(&mut self, lag: Option<u32>) -> Option<u32> {
        if lag.is_some() {
            self.lag = lag;
        }
        if !self.floor_pending {
            return None;
        }
        self.floor_pending = false;
        self.floor = self.depth();
        Some(self.floor)
    }

    /// The decoder was emptied: drained here, or recreated after an error.
    pub(crate) fn on_restarted(&mut self, now: Instant, drained: bool) {
        self.lag = None;
        self.parks = 0;
        self.floor_pending = true;
        self.pending_since = None;
        self.last_ask_at = None;
        if drained {
            self.last_drain_at = Some(now);
        }
    }

    /// Evaluated after each decode call. Returns `true` when a keyframe
    /// should be requested now (a drain waits for the next IDR).
    pub(crate) fn poll(&mut self, now: Instant) -> bool {
        if !self.drains() || self.floor_pending {
            return false;
        }
        if self.pending_since.is_some() {
            if self.depth() <= self.floor {
                // Nothing left to clear (the decoder caught up by itself).
                self.pending_since = None;
                self.last_ask_at = None;
                return false;
            }
            if self
                .last_ask_at
                .is_none_or(|at| now.duration_since(at) >= REASK)
            {
                self.last_ask_at = Some(now);
                return true;
            }
            return false;
        }
        let settled = self
            .last_park_at
            .is_none_or(|at| now.duration_since(at) >= SETTLE);
        let cooled = self
            .last_drain_at
            .is_none_or(|at| now.duration_since(at) >= COOLDOWN);
        if self.depth() > self.floor && settled && cooled {
            self.pending_since = Some(now);
            self.last_ask_at = Some(now);
            return true;
        }
        false
    }

    /// Drain right before decoding this AU?
    pub(crate) fn drain_before(&self, is_idr: bool) -> bool {
        is_idr && self.drains() && self.pending_since.is_some()
    }
}

/// RAM-buffered drain log, written once at session end to
/// `ux0:data/xcloud-rust/decoder-drain.txt` (no file I/O on the decode
/// thread during the session).
struct DrainLog {
    started_at: Instant,
    lines: Vec<String>,
    dropped: usize,
}

const MAX_LOG_LINES: usize = 4000;
static LOG: Mutex<Option<DrainLog>> = Mutex::new(None);

/// Starts a fresh log (flushing an unflushed previous one). Called with the
/// metrics CSV init at session start.
pub(crate) fn begin_session() {
    flush();
    // A request left over from the previous session must not fire here.
    DRAIN_KEYFRAME_REQUEST.store(false, Ordering::Relaxed);
    if let Ok(mut log) = LOG.lock() {
        *log = Some(DrainLog {
            started_at: Instant::now(),
            lines: Vec::new(),
            dropped: 0,
        });
    }
}

/// Appends one line, prefixed with ms since session start. `line` is only
/// formatted when a session log is open.
pub(crate) fn note(line: impl FnOnce() -> String) {
    let Ok(mut log) = LOG.lock() else { return };
    let Some(log) = log.as_mut() else { return };
    if log.lines.len() >= MAX_LOG_LINES {
        log.dropped += 1;
        return;
    }
    let t_ms = log.started_at.elapsed().as_millis();
    log.lines.push(format!("t_ms={t_ms} {}", line()));
}

/// Writes and closes the session log. No-op without one.
pub(crate) fn flush() {
    let Some(log) = LOG.lock().ok().and_then(|mut log| log.take()) else {
        return;
    };
    let mut content = String::new();
    content.push_str(&format!(
        "# decoder drain log, mode {}, {} lines, {} dropped\n",
        DECODER_DRAIN.load(Ordering::Relaxed),
        log.lines.len(),
        log.dropped
    ));
    for line in &log.lines {
        content.push_str(line);
        content.push('\n');
    }
    let _ = std::fs::create_dir_all("ux0:data/xcloud-rust");
    if let Err(error) = std::fs::write("ux0:data/xcloud-rust/decoder-drain.txt", content) {
        eprintln!("decoder drain log: write failed: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    #[test]
    fn off_and_multi_never_ask() {
        let base = Instant::now();
        for mode in [MODE_OFF, MODE_MULTI] {
            let mut policy = DrainPolicy::new(mode);
            for _ in 0..10 {
                policy.on_parked(base);
            }
            assert!(!policy.poll(at(base, 10_000)));
            assert!(!policy.drain_before(true));
        }
    }

    #[test]
    fn waits_for_the_burst_to_settle_then_asks_once_per_second() {
        let base = Instant::now();
        let mut policy = DrainPolicy::new(MODE_STOP);
        policy.on_parked(base);
        policy.on_parked(at(base, 300));
        assert_eq!(policy.on_picture(Some(2)), None);
        // Still inside the settle window after the last park.
        assert!(!policy.poll(at(base, 1_000)));
        assert!(policy.poll(at(base, 1_300)));
        assert!(policy.pending());
        // Not an IDR: keep waiting; re-ask only after a second.
        assert!(!policy.drain_before(false));
        assert!(!policy.poll(at(base, 1_800)));
        assert!(policy.poll(at(base, 2_300)));
        assert!(policy.drain_before(true));
    }

    #[test]
    fn floor_is_measured_after_a_drain_and_blocks_a_loop() {
        let base = Instant::now();
        let mut policy = DrainPolicy::new(MODE_RECREATE);
        for i in 0..6 {
            policy.on_parked(at(base, i * 50));
        }
        policy.on_picture(Some(6));
        assert!(policy.poll(at(base, 2_000)));
        policy.on_restarted(at(base, 2_100), true);
        assert!(!policy.pending());
        // The restarted decoder keeps its first IDR back once.
        policy.on_parked(at(base, 2_100));
        assert!(!policy.poll(at(base, 2_110)), "no floor yet: never ask");
        assert_eq!(policy.on_picture(Some(1)), Some(1));
        assert_eq!(policy.floor(), 1);
        // Depth 1 == floor: nothing to do, ever.
        assert!(!policy.poll(at(base, 60_000)));
        // A later park above the floor drains again, after the cooldown.
        policy.on_parked(at(base, 3_000));
        policy.on_picture(Some(2));
        assert!(!policy.poll(at(base, 4_500)), "cooldown since the drain at 2.1 s");
        assert!(policy.poll(at(base, 7_200)));
    }

    #[test]
    fn falls_back_to_park_count_without_pts_echo() {
        let base = Instant::now();
        let mut policy = DrainPolicy::new(MODE_STOP);
        for i in 0..3 {
            policy.on_parked(at(base, i * 10));
        }
        policy.on_picture(None);
        assert_eq!(policy.depth(), 3);
        assert!(policy.poll(at(base, 1_100)));
        policy.on_restarted(at(base, 1_200), true);
        assert_eq!(policy.on_picture(None), Some(0));
        assert!(!policy.poll(at(base, 30_000)));
    }

    #[test]
    fn pending_drain_is_cancelled_when_the_depth_returns_to_the_floor() {
        let base = Instant::now();
        let mut policy = DrainPolicy::new(MODE_STOP);
        policy.on_parked(base);
        policy.on_picture(Some(1));
        assert!(policy.poll(at(base, 1_500)));
        policy.on_picture(Some(0));
        assert!(!policy.poll(at(base, 2_600)));
        assert!(!policy.pending());
        assert!(!policy.drain_before(true));
    }

    #[test]
    fn error_recreate_resets_depth_without_starting_a_cooldown() {
        let base = Instant::now();
        let mut policy = DrainPolicy::new(MODE_STOP);
        policy.on_parked(base);
        policy.on_picture(Some(1));
        policy.on_restarted(at(base, 100), false);
        assert_eq!(policy.on_picture(Some(0)), Some(0));
        policy.on_parked(at(base, 200));
        policy.on_picture(Some(1));
        assert!(policy.poll(at(base, 1_300)), "no drain yet, so no cooldown");
    }

    #[test]
    fn output_slots_only_widen_in_multi_mode() {
        assert_eq!(output_slots(MODE_OFF), 1);
        assert_eq!(output_slots(MODE_STOP), 1);
        assert_eq!(output_slots(MODE_RECREATE), 1);
        assert_eq!(output_slots(MODE_MULTI), MULTI_SLOTS);
    }
}
