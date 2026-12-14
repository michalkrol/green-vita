/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! 0.5.16: decoder drain (PIPELINE-REDESIGN-2026-12-13 §8).
//!
//! sceAvcdec hands out at most one picture per decode call (`numOfElm` 1), so
//! a picture it keeps back once (`hw_buffered`, a "park") is never released:
//! the screen runs one frame (~17 ms) further behind per park for the rest of
//! the session. The policy counts parks since the decoder (re)started.
//!
//! Device results (2026-12-13): a fresh decoder always holds exactly 5
//! pictures (its reference buffer at level 3.2 / 720p) before the first comes
//! out; the start-of-stream burst parks 7-24 more. Restarting the decoder
//! handle in place right before an IDR (~55 ms) takes the depth back to 5.
//! Ruled out on device: `sceAvcdecDecodeStop` (0x80620002), a full rebuild
//! (~208 ms, kept only as the restart's fallback), several output slots per
//! call, pts-tag depth readout (no gain over counting parks), rewriting the
//! SPS level (decode errors), `sceAvcdecSetLowDelayModeNongameapp` (no
//! effect in either call order).
//!
//! Hidden setting `decoder_drain` (next stream start): 1 = drain (default),
//! 0 = off (parks still counted and logged).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, Instant};

pub(crate) const MODE_OFF: u8 = 0;
pub(crate) const MODE_RESTART: u8 = 1;
/// Not a mode: marks a drain that fell back to rebuilding the decoder.
pub(crate) const METHOD_REBUILD: u8 = 2;

/// Hidden `low_delay_mode` setting (< 0 = not called), stored at stream start.
pub(crate) static LOW_DELAY_MODE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// Hidden `videodec_config` setting (< 0 = not called), stored at stream start.
pub(crate) static VIDEODEC_CONFIG: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// Hidden `decoder_drain` setting, stored at stream start.
pub(crate) static DECODER_DRAIN: AtomicU8 = AtomicU8::new(MODE_RESTART);
/// Set by the decode thread while a drain waits for an IDR; the RTC pump
/// turns it into a keyframe request.
pub(crate) static DRAIN_KEYFRAME_REQUEST: AtomicBool = AtomicBool::new(false);

/// Decodes after a drain that use the widest present gap, so the restarted
/// decoder is not fed back-to-back while it warms up.
pub(crate) const POST_DRAIN_SLOW_FRAMES: u32 = 30;
/// No park for this long before a drain is asked for (lets a startup burst
/// finish parking first, so one drain clears all of it).
const SETTLE: Duration = Duration::from_secs(1);
/// Minimum time between drains.
const COOLDOWN: Duration = Duration::from_secs(5);
/// Keyframe re-request interval while a drain waits for an IDR.
const REASK: Duration = Duration::from_millis(300);
/// Pictures above the floor before a drain pays off: one extra picture
/// (17 ms) is not worth a keyframe and a restart (0.5.17 drained for +1
/// twice, each a visible hitch).
const MIN_EXCESS: u32 = 2;
/// The smallest hold seen on device: the 720p level-3.2 DPB (5 frames).
const MIN_FLOOR: u32 = 5;

/// 0.5.45: set when the decoder accepted a low-delay mode. Its hold is then
/// 1-2 pictures, so the floor may be measured that low instead of 5.
pub(crate) static LOW_DELAY_ACTIVE: AtomicBool = AtomicBool::new(false);

fn min_floor() -> u32 {
    if LOW_DELAY_ACTIVE.load(Ordering::Relaxed) { 1 } else { MIN_FLOOR }
}

/// Decides when the decoder is drained. Pure state machine; the decode thread
/// feeds it what each decode call did.
#[derive(Debug)]
pub(crate) struct DrainPolicy {
    mode: u8,
    /// Depth when the first picture came out after the decoder started or
    /// was drained (its reference buffer, 5 on device). A drain is due only
    /// when the depth rises `MIN_EXCESS` above it, so no drain loop.
    floor: u32,
    /// The next measured depth becomes the floor.
    floor_pending: bool,
    /// Highest floor measured this session (0.5.26: the floor never drops).
    floor_max: u32,
    /// Parks since the decoder started or was last drained = pictures held.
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
            floor_pending: true,
            floor_max: 0,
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

    /// Pictures held inside the decoder.
    pub(crate) fn depth(&self) -> u32 {
        self.parks
    }

    pub(crate) fn floor(&self) -> u32 {
        self.floor
    }

    pub(crate) fn pending(&self) -> bool {
        self.pending_since.is_some()
    }

    fn drains(&self) -> bool {
        self.mode == MODE_RESTART
    }

    /// A decode call kept the AU without handing out a picture.
    pub(crate) fn on_parked(&mut self, now: Instant) {
        self.parks = self.parks.saturating_add(1);
        self.last_park_at = Some(now);
    }

    /// A decode call handed out a picture. Returns the new floor when this
    /// was the first picture after a start or drain.
    pub(crate) fn on_picture(&mut self) -> Option<u32> {
        if !self.floor_pending {
            return None;
        }
        self.floor_pending = false;
        // 0.5.26: a frame dropped while the decoder refills (overflow,
        // resync) makes it output one picture early -- "floor=4" -- and the
        // next AU parks it back to 5 (all four cases on device, 16-700 ms
        // later). The hold never really shrinks, so the floor never drops
        // below MIN_FLOOR or below the highest measured this session; a
        // false 4 used to trigger pointless +1 drains.
        let measured = self.depth();
        self.floor = measured.max(min_floor()).max(self.floor_max);
        self.floor_max = self.floor;
        if measured < self.floor {
            let floor = self.floor;
            note(|| format!("floor measured {measured}, kept {floor}"));
        }
        Some(self.floor)
    }

    /// The decoder was emptied: drained here, or recreated after an error.
    pub(crate) fn on_restarted(&mut self, now: Instant, drained: bool) {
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
            if self.depth() < self.floor + MIN_EXCESS {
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
        if self.depth() >= self.floor + MIN_EXCESS && settled && cooled {
            self.pending_since = Some(now);
            self.last_ask_at = Some(now);
            return true;
        }
        false
    }

    /// Drain right before decoding this AU? Yes for any IDR while a
    /// requested drain is pending; and (0.5.20) for an IDR the console sent
    /// anyway whenever the depth is above the floor at all, even +1, since
    /// it costs no keyframe -- only the ~100 ms restart blip.
    pub(crate) fn drain_before(&self, is_idr: bool, now: Instant) -> bool {
        if !is_idr || !self.drains() {
            return false;
        }
        self.pending_since.is_some() || self.natural_drain_due(now)
    }

    /// An unrequested IDR is worth draining on: floor known, depth above it,
    /// no park for `SETTLE` (the burst is over), `COOLDOWN` since the last.
    pub(crate) fn natural_drain_due(&self, now: Instant) -> bool {
        !self.floor_pending
            && self.depth() > self.floor
            && self
                .last_park_at
                .is_none_or(|at| now.duration_since(at) >= SETTLE)
            && self
                .last_drain_at
                .is_none_or(|at| now.duration_since(at) >= COOLDOWN)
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
    super::rtx_timing::begin_session(crate::pipeline::media::assembler::repair_policy().base_us);
    if let Ok(mut log) = LOG.lock() {
        let lines = PENDING_NOTES
            .lock()
            .map(|mut pending| std::mem::take(&mut *pending))
            .unwrap_or_default()
            .into_iter()
            .map(|line| format!("t_ms=0 {line}"))
            .collect();
        *log = Some(DrainLog {
            started_at: Instant::now(),
            lines,
            dropped: 0,
        });
    }
}

/// Session facts known before the log may be open (e.g. the negotiated
/// codec from the SDP answer).
static PENDING_NOTES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Logs `line` now if a session log is open, else at the next
/// `begin_session`.
pub(crate) fn note_session_fact(line: String) {
    if let Ok(mut log) = LOG.lock()
        && let Some(log) = log.as_mut()
    {
        let t_ms = log.started_at.elapsed().as_millis();
        log.lines.push(format!("t_ms={t_ms} {line}"));
        return;
    }
    if let Ok(mut pending) = PENDING_NOTES.lock() {
        pending.push(line);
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
    content.push_str(&super::rtx_timing::summary());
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

    /// Fresh decoder: 5 parks fill the reference buffer, then pictures.
    fn started(mode: u8, base: Instant) -> DrainPolicy {
        let mut policy = DrainPolicy::new(mode);
        for i in 0..5 {
            policy.on_parked(at(base, i * 10));
        }
        assert_eq!(policy.on_picture(), Some(5));
        policy
    }

    #[test]
    fn clean_start_never_drains() {
        let base = Instant::now();
        let mut policy = started(MODE_RESTART, base);
        assert!(!policy.poll(at(base, 60_000)));
    }

    #[test]
    fn off_never_asks() {
        let base = Instant::now();
        let mut policy = started(MODE_OFF, base);
        for _ in 0..10 {
            policy.on_parked(at(base, 100));
        }
        assert!(!policy.poll(at(base, 10_000)));
        assert!(!policy.drain_before(true, at(base, 10_000)));
    }

    #[test]
    fn burst_parks_drain_after_settling_and_reask_every_300_ms() {
        let base = Instant::now();
        let mut policy = started(MODE_RESTART, base);
        for i in 0..10 {
            policy.on_parked(at(base, 300 + i * 20));
        }
        assert_eq!(policy.depth(), 15);
        assert!(!policy.poll(at(base, 1_000)), "inside the settle window");
        assert!(policy.poll(at(base, 1_500)));
        assert!(!policy.drain_before(false, at(base, 1_500)));
        assert!(!policy.poll(at(base, 1_700)));
        assert!(policy.poll(at(base, 1_800)));
        assert!(policy.drain_before(true, at(base, 1_800)));
    }

    #[test]
    fn one_extra_picture_is_tolerated_two_drain_after_cooldown() {
        let base = Instant::now();
        let mut policy = started(MODE_RESTART, base);
        for i in 0..10 {
            policy.on_parked(at(base, 100 + i * 10));
        }
        assert!(policy.poll(at(base, 2_000)));
        policy.on_restarted(at(base, 2_100), true);
        for i in 0..5 {
            policy.on_parked(at(base, 2_100 + i * 10));
        }
        assert!(!policy.poll(at(base, 2_160)), "floor not measured yet");
        assert_eq!(policy.on_picture(), Some(5));
        policy.on_parked(at(base, 3_000));
        assert!(!policy.poll(at(base, 60_000)), "+1 is not worth a drain");
        policy.on_parked(at(base, 61_000));
        assert!(policy.poll(at(base, 62_100)));
    }

    #[test]
    fn early_picture_does_not_lower_the_floor() {
        let base = Instant::now();
        let mut policy = DrainPolicy::new(MODE_RESTART);
        for i in 0..4 {
            policy.on_parked(at(base, i * 10));
        }
        assert_eq!(policy.on_picture(), Some(MIN_FLOOR), "a false 4 is kept at 5");
        policy.on_parked(at(base, 100));
        assert!(!policy.drain_before(true, at(base, 10_000)), "5 is the floor, not +1");
    }

    #[test]
    fn natural_idr_drains_plus_one_without_asking() {
        let base = Instant::now();
        let mut policy = started(MODE_RESTART, base);
        policy.on_parked(at(base, 3_000));
        assert!(!policy.poll(at(base, 10_000)), "+1 never requests a keyframe");
        assert!(!policy.drain_before(false, at(base, 10_000)));
        assert!(!policy.drain_before(true, at(base, 3_500)), "burst not settled");
        assert!(policy.drain_before(true, at(base, 10_000)));
        policy.on_restarted(at(base, 10_000), true);
        for i in 0..5 {
            policy.on_parked(at(base, 10_000 + i * 10));
        }
        policy.on_picture();
        assert!(!policy.drain_before(true, at(base, 20_000)), "back at the floor");
        policy.on_parked(at(base, 11_000));
        assert!(!policy.drain_before(true, at(base, 14_000)), "cooldown");
        assert!(policy.drain_before(true, at(base, 15_100)));
        assert!(!DrainPolicy::new(MODE_OFF).drain_before(true, at(base, 60_000)));
    }

    #[test]
    fn cooldown_blocks_a_quick_second_drain() {
        let base = Instant::now();
        let mut policy = started(MODE_RESTART, base);
        policy.on_restarted(at(base, 1_000), true);
        for i in 0..5 {
            policy.on_parked(at(base, 1_000 + i * 10));
        }
        policy.on_picture();
        policy.on_parked(at(base, 1_200));
        policy.on_parked(at(base, 1_210));
        assert!(!policy.poll(at(base, 3_000)), "cooldown since the drain at 1 s");
        assert!(policy.poll(at(base, 6_100)));
    }

    #[test]
    fn error_rebuild_remeasures_the_floor_without_cooldown() {
        let base = Instant::now();
        let mut policy = started(MODE_RESTART, base);
        policy.on_restarted(at(base, 100), false);
        for i in 0..5 {
            policy.on_parked(at(base, 100 + i * 10));
        }
        assert_eq!(policy.on_picture(), Some(5));
        policy.on_parked(at(base, 200));
        policy.on_parked(at(base, 210));
        assert!(policy.poll(at(base, 1_300)), "no drain yet, so no cooldown");
    }
}
