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
//! Device result (0.5.17): a fresh decoder always holds exactly 5 pictures
//! (its reference buffer at level 3.2 / 720p) before the first comes out;
//! the start-of-stream burst parks 7-15 more. Draining before an IDR takes
//! the depth back to 5. `sceAvcdecDecodeStop` fails (0x80620002); a full
//! rebuild costs ~208 ms.
//!
//! Hidden setting `decoder_drain` (applies at the next stream start):
//! 0 = off (readout only), 1 = restart the decoder handle in place right
//! before an IDR (0.5.18), 2 = rebuild the whole decoder right before an IDR,
//! 3 = let each decode call hand out up to [`MULTI_SLOTS`] pictures (written
//! into the same buffer, newest last), so a parked picture leaves at the next
//! call without any keyframe.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU8, Ordering};
use std::time::{Duration, Instant};

pub(crate) const MODE_OFF: u8 = 0;
pub(crate) const MODE_RESTART: u8 = 1;
pub(crate) const MODE_RECREATE: u8 = 2;
pub(crate) const MODE_MULTI: u8 = 3;

/// Hidden `decoder_drain` setting, stored at stream start.
pub(crate) static DECODER_DRAIN: AtomicU8 = AtomicU8::new(MODE_OFF);
/// 0.5.17: tag AU pts with sequence numbers (the `dec_lag` readout). Off by
/// default: the first 0.5.16 session (tags on) decoded only ~30 fps with the
/// call itself still ~2.3 ms; this switch A/Bs whether the tags cause it.
/// Without tags `dec_lag` is -1 and the drain policy counts parks instead.
pub(crate) static PTS_TAGS: AtomicBool = AtomicBool::new(false);
/// 0.5.18 hidden `sps_level`: rewrite `level_idc` of every SPS to this value
/// before decoding (0 = untouched). Tests whether the decoder sizes its
/// 5-picture reference buffer from the level (3.0 would allow 3).
pub(crate) static SPS_LEVEL: AtomicU8 = AtomicU8::new(0);
/// 0.5.19 hidden `low_delay_mode`: value passed to
/// sceAvcdecSetLowDelayModeNongameapp after library init; < 0 = not called.
pub(crate) static LOW_DELAY_MODE: AtomicI32 = AtomicI32::new(-1);
/// Last return code of that call (`i64::MIN` = not called). The session's
/// first decoder is created before the drain log opens, so `begin_session`
/// writes it out.
pub(crate) static LOW_DELAY_RET: AtomicI64 = AtomicI64::new(i64::MIN);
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
const REASK: Duration = Duration::from_millis(300);
/// Pictures above the floor before a drain pays off: one extra picture
/// (17 ms) is not worth a keyframe and a restart (0.5.17 drained for +1
/// twice, each a visible hitch).
const MIN_EXCESS: u32 = 2;
/// The smallest hold seen on device: the 720p level-3.2 DPB (5 frames).
const MIN_FLOOR: u32 = 5;

/// The output slot count for a decode call in `mode`.
pub(crate) fn output_slots(mode: u8) -> usize {
    if mode == MODE_MULTI { MULTI_SLOTS } else { 1 }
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
            floor_pending: true,
            floor_max: 0,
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
        self.mode == MODE_RESTART || self.mode == MODE_RECREATE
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
        // 0.5.26: a frame dropped while the decoder refills (overflow,
        // resync) makes it output one picture early -- "floor=4" -- and the
        // next AU parks it back to 5 (all four cases on device, 16-700 ms
        // later). The hold never really shrinks, so the floor never drops
        // below MIN_FLOOR or below the highest measured this session; a
        // false 4 used to trigger pointless +1 drains.
        let measured = self.depth();
        self.floor = measured.max(MIN_FLOOR).max(self.floor_max);
        self.floor_max = self.floor;
        if measured < self.floor {
            let floor = self.floor;
            note(|| format!("floor measured {measured}, kept {floor}"));
        }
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

/// Rewrites `level_idc` in every SPS NAL of an Annex-B access unit.
/// Returns the original level of the last SPS found, `None` without one.
/// `level_idc` is the 4th SPS byte (after the NAL header, profile_idc and
/// the constraint flags); emulation prevention cannot occur before it as
/// profile_idc is never 0, and is skipped defensively if it does.
pub(crate) fn patch_sps_level(data: &mut [u8], level: u8) -> Option<u8> {
    let mut original = None;
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            let nal = i + 3;
            if nal + 3 < data.len()
                && data[nal] & 0x1f == 7
                && data[nal + 1] != 0
                && !(data[nal + 2] == 0 && data[nal + 1] == 0)
            {
                original = Some(data[nal + 3]);
                data[nal + 3] = level;
            }
            i = nal;
        } else {
            i += 1;
        }
    }
    original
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
        *log = Some(DrainLog {
            started_at: Instant::now(),
            lines: Vec::new(),
            dropped: 0,
        });
    }
    let ret = LOW_DELAY_RET.load(Ordering::Relaxed);
    if ret != i64::MIN {
        let mode = LOW_DELAY_MODE.load(Ordering::Relaxed);
        note(|| format!("low delay mode {mode} (before init): ret {:#x} (first decoder)", ret as i32));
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
        assert_eq!(policy.on_picture(None), Some(5));
        policy
    }

    #[test]
    fn clean_start_never_drains() {
        let base = Instant::now();
        let mut policy = started(MODE_RESTART, base);
        assert!(!policy.poll(at(base, 60_000)));
    }

    #[test]
    fn off_and_multi_never_ask() {
        let base = Instant::now();
        for mode in [MODE_OFF, MODE_MULTI] {
            let mut policy = started(mode, base);
            for _ in 0..10 {
                policy.on_parked(at(base, 100));
            }
            assert!(!policy.poll(at(base, 10_000)));
            assert!(!policy.drain_before(true, at(base, 10_000)));
        }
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
        let mut policy = started(MODE_RECREATE, base);
        for i in 0..10 {
            policy.on_parked(at(base, 100 + i * 10));
        }
        assert!(policy.poll(at(base, 2_000)));
        policy.on_restarted(at(base, 2_100), true);
        for i in 0..5 {
            policy.on_parked(at(base, 2_100 + i * 10));
        }
        assert!(!policy.poll(at(base, 2_160)), "floor not measured yet");
        assert_eq!(policy.on_picture(None), Some(5));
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
        assert_eq!(policy.on_picture(None), Some(MIN_FLOOR), "a false 4 is kept at 5");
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
        policy.on_picture(None);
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
        policy.on_picture(None);
        policy.on_parked(at(base, 1_200));
        policy.on_parked(at(base, 1_210));
        assert!(!policy.poll(at(base, 3_000)), "cooldown since the drain at 1 s");
        assert!(policy.poll(at(base, 6_100)));
    }

    #[test]
    fn pts_readout_overrides_the_park_count() {
        let base = Instant::now();
        let mut policy = started(MODE_RESTART, base);
        policy.on_parked(at(base, 100));
        policy.on_parked(at(base, 110));
        policy.on_picture(Some(7));
        assert!(policy.poll(at(base, 1_200)));
        policy.on_picture(Some(5));
        assert!(!policy.poll(at(base, 2_300)), "caught up: pending cancelled");
        assert!(!policy.pending());
    }

    #[test]
    fn error_rebuild_remeasures_the_floor_without_cooldown() {
        let base = Instant::now();
        let mut policy = started(MODE_RESTART, base);
        policy.on_restarted(at(base, 100), false);
        for i in 0..5 {
            policy.on_parked(at(base, 100 + i * 10));
        }
        assert_eq!(policy.on_picture(None), Some(5));
        policy.on_parked(at(base, 200));
        policy.on_parked(at(base, 210));
        assert!(policy.poll(at(base, 1_300)), "no drain yet, so no cooldown");
    }

    #[test]
    fn output_slots_only_widen_in_multi_mode() {
        assert_eq!(output_slots(MODE_OFF), 1);
        assert_eq!(output_slots(MODE_RESTART), 1);
        assert_eq!(output_slots(MODE_RECREATE), 1);
        assert_eq!(output_slots(MODE_MULTI), MULTI_SLOTS);
    }

    #[test]
    fn sps_level_is_rewritten_in_place() {
        // AUD, SPS (Main, level 3.2), PPS, IDR slice header bytes.
        let mut au = vec![
            0, 0, 0, 1, 0x09, 0x10, //
            0, 0, 0, 1, 0x67, 0x4d, 0x40, 0x20, 0x95, 0xa0, //
            0, 0, 0, 1, 0x68, 0xee, 0x3c, 0x80, //
            0, 0, 1, 0x65, 0x88, 0x84,
        ];
        let before = au.clone();
        assert_eq!(patch_sps_level(&mut au, 30), Some(32));
        assert_eq!(au[13], 30);
        let changed: Vec<usize> = (0..au.len()).filter(|&i| au[i] != before[i]).collect();
        assert_eq!(changed, vec![13]);
        let mut no_sps = vec![0, 0, 1, 0x41, 0x9a, 0x02];
        assert_eq!(patch_sps_level(&mut no_sps, 30), None);
        assert_eq!(no_sps, vec![0, 0, 1, 0x41, 0x9a, 0x02]);
    }
}
