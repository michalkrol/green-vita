use super::decoder::{DecodeStatus, HwVideoDecoder};
use super::drain::{self, DrainPolicy};
use super::metrics;
use super::{
    DecodedFrame, DecoderConfig, DirectVideoOutput, DirectVideoTargetGuard, VideoTextureTarget,
};
use anyhow::{Context, Result};
use crossbeam_channel::{
    Receiver, SendTimeoutError, Sender, TrySendError, bounded, select_biased, unbounded,
};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Backlog depth at which an access unit is considered stale and retired into
/// the scratch texture instead of being displayed. Depth 1 is ordinary jitter
/// (the queue oscillates 0<->1 every frame), so retiring there starves the
/// display; only a genuine burst (>= 2 already queued) is worth skipping.
const RETIRE_DEPTH: usize = 2;
use std::time::{Duration, Instant};
use crate::pipeline::decode::{Admission, DecodeScheduler, SchedulerMode};

// Keep only one compressed frame queued at the default 30 FPS to minimize glass-to-glass
// latency. Faster streams may still use a larger burst buffer.
const MAX_PENDING_ACCESS_UNITS: usize = 6;
/// 0.5.28 `burst_queue` 1: channel capacity and the extra admission depth.
const BURST_QUEUE_CAPACITY: usize = 12;
const BURST_QUEUE_EXTRA: usize = 6;
/// 0.5.28 `burst_queue` 1: a backlog this deep is caught up at once.
const BURST_CATCHUP_DEPTH: usize = 3;
/// 0.5.28: the pacing gap halves after this long without a park.
const GAP_DECAY_AFTER: Duration = Duration::from_secs(10);
/// 0.5.28 hidden `burst_queue` (see settings.rs).
pub(crate) static BURST_QUEUE: AtomicU8 = AtomicU8::new(0);

fn burst_queue_on() -> bool {
    BURST_QUEUE.load(Ordering::Relaxed) != 0
}

/// 0.5.27: the decode call time assumed in the pacing budget (measured
/// 2.3 ms average), so the start-to-start pace matches 0.5.26 when calls
/// are fast and stops growing when they are slow.
const PACE_NOMINAL_CALL_MS: u64 = 3;
/// 0.5.27: AUs queued this long without the queue ever emptying = a standing
/// backlog; decode without the pacing gap until it is gone.
const STANDING_QUEUE: Duration = Duration::from_millis(500);

/// How long an IDR may wait for a queue slot while the worker skips the
/// superseded AUs ahead of it (each skip is microseconds; one decode in
/// flight plus its pacing gap is the worst case, ~11 ms).
const IDR_SEND_TIMEOUT: Duration = Duration::from_millis(25);

/// Target decoder pace range: 14-20ms (50-71 fps). Wider than the console's
/// typical 58-62 fps so brief excursions don't clip.
const MIN_DECODE_INTERVAL_US: u64 = 14_000;
const MAX_DECODE_INTERVAL_US: u64 = 20_000;
const DEFAULT_DECODE_INTERVAL_US: u64 = 16_667;

/// B4 (2026-12-13): pause after each decode while the decoder presents itself.
/// The pacing rule (perf plan 7g) needs a gap, not a display wait: 0.4.0's
/// retire path decoded off-display with 2 ms gaps and `hw_buffered` stayed 0.
const PRESENT_GAP_MS: u64 = 2;
/// Watchdog ceiling: each `hw_buffered` event after warm-up doubles the gap.
const PRESENT_GAP_MAX_MS: u64 = 8;
/// Frames decoded before the watchdog arms (the 5-6 startup `hw_buffered`
/// events seen in every session are decoder warm-up, not accumulation).
const PRESENT_WARMUP_FRAMES: u64 = 120;

struct QueuedAccessUnit {
    data: Vec<u8>,
    queued_at: Instant,
    generation: u64,
    /// 0.5.16: the AU holds an IDR (a decoder drain may run right before it).
    is_idr: bool,
}

/// 0.5.16: what one queued AU did inside the decoder, for the drain policy.
#[derive(Debug, Default, Clone, Copy)]
struct DecodeReport {
    /// `None` = not decoded (stale generation, no target, decoder error).
    status: Option<DecodeStatus>,
    /// The decoder was created right before this AU (start or error recovery).
    recreated: bool,
    /// A drain ran right before this AU; the method that took effect.
    drained: Option<u8>,
}

enum DecoderCommand {
    Reset,
    Stop,
}

pub(crate) type DecodeResult = Result<DecodedFrame, String>;

pub struct VideoDecodeWorker {
    access_units: Sender<QueuedAccessUnit>,
    commands: Sender<DecoderCommand>,
    generation: Arc<AtomicU64>,
    pub(crate) latest_result: Arc<Mutex<Option<DecodeResult>>>,
    pub(crate) result_ready: Arc<tokio::sync::Notify>,
    /// Updated from RTP timestamps to pace the decoder to the console's encoder rate.
    pub(crate) last_source_duration_us: Arc<AtomicU64>,
    scheduler: Arc<DecodeScheduler>,
    /// Micro-jb (Step 5): burst-event boost slots + last-event wall ms.
    jb_boost: Arc<AtomicU64>,
    jb_last_event_ms: Arc<AtomicU64>,
}

/// Micro-jb event feeder: grace parks / damage bursts increment this; the
/// submit path swaps it to grow the bank's admission boost (Step 5).
pub(crate) static MICRO_JB_EVENTS: AtomicU64 = AtomicU64::new(0);


impl VideoDecodeWorker {
    pub fn spawn(config: DecoderConfig, direct_output: Arc<DirectVideoOutput>) -> Result<Self> {
        // Session teardown is asynchronous: the previous session's RTC thread must observe
        // channel disconnect, drop its VideoDecodeWorker, and let the decode thread run
        // sceVideodecTermLibrary before a fresh sceVideodecInitLibrary can succeed. A
        // frozen/wedged previous session widens that window, so retry instead of failing
        // the whole session with 0x80620808-class errors.
        const DECODER_INIT_ATTEMPTS: usize = 20;
        const DECODER_INIT_RETRY_DELAY: Duration = Duration::from_millis(250);
        let mut decoder = None;
        for attempt in 1..=DECODER_INIT_ATTEMPTS {
            match HwVideoDecoder::new(config) {
                Ok(created) => {
                    decoder = Some(created);
                    break;
                }
                Err(error) if attempt < DECODER_INIT_ATTEMPTS => {
                    eprintln!(
                        "H264 decoder init failed (attempt {attempt}/{DECODER_INIT_ATTEMPTS}): {error:#}; retrying"
                    );
                    std::thread::sleep(DECODER_INIT_RETRY_DELAY);
                }
                Err(error) => {
                    return Err(error).context("failed to create hardware H264 decoder");
                }
            }
        }
        let decoder = decoder.expect("decoder created after retry loop");
        direct_output.decoder_ready.store(true, Ordering::Release);
        let (access_units, worker_access_units) = bounded(BURST_QUEUE_CAPACITY);
        let (commands, worker_commands) = unbounded();
        let generation = Arc::new(AtomicU64::new(0));
        let worker_generation = Arc::clone(&generation);
        let latest_result = Arc::new(Mutex::new(None));
        let worker_latest_result = Arc::clone(&latest_result);
        let result_ready = Arc::new(tokio::sync::Notify::new());
        let worker_result_ready = Arc::clone(&result_ready);
        let worker_direct_output = Arc::clone(&direct_output);
        // S0 arm 1: Paced mode (depth-scaled pace) for the S0 scheduler matrix.
        let scheduler = Arc::new(DecodeScheduler::new(SchedulerMode::Paced));
        let worker_scheduler = Arc::clone(&scheduler);

        std::thread::Builder::new()
            .name("green-vita-video-decode".to_owned())
            .spawn(move || {
                #[cfg(target_os = "vita")]
                pin_decoder_thread();
                run_decode_loop(
                    worker_access_units,
                    worker_commands,
                    worker_generation,
                    worker_latest_result,
                    worker_result_ready,
                    decoder,
                    config,
                    worker_direct_output,
                    worker_scheduler,
                )
            })
            .context("failed to spawn video decode worker")?;

        Ok(Self {
            access_units,
            commands,
            generation,
            latest_result,
            result_ready,
            // source_duration removed; last_source_duration_us initialized with default interval
            last_source_duration_us: Arc::new(AtomicU64::new(DEFAULT_DECODE_INTERVAL_US)),
            scheduler,
            jb_boost: Arc::new(AtomicU64::new(0)),
            jb_last_event_ms: Arc::new(AtomicU64::new(0)),
        })
    }

    pub fn submit_access_unit(
        &self,
        data: Vec<u8>,
        source_frame_duration_us: Option<u64>,
        is_idr: bool,
    ) -> bool {
        if let Some(duration) = source_frame_duration_us
            .filter(|d| (MIN_DECODE_INTERVAL_US..=MAX_DECODE_INTERVAL_US).contains(d))
        {
            self.last_source_duration_us.store(duration, Ordering::Relaxed);
        }
        // Shallow bank: a burst event raises the admission limit by at most
        // 2 slots (+33 ms worst case), decaying after JB_DECAY_MS. (The deep
        // Smooth bank, boost 6, was removed 2026-12-14.)
        let boost_max = 2;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let burst_events = MICRO_JB_EVENTS.swap(0, Ordering::Relaxed);
        let mut boost = self.jb_boost.load(Ordering::Relaxed) as usize;
        if burst_events > 0 {
            boost = (boost + 1).min(boost_max);
            self.jb_last_event_ms.store(now_ms, Ordering::Relaxed);
            self.jb_boost.store(boost as u64, Ordering::Relaxed);
        } else if boost > 0
            && now_ms.saturating_sub(self.jb_last_event_ms.load(Ordering::Relaxed))
                >= crate::pipeline::decode::scheduler::JB_DECAY_MS
        {
            boost = 0;
            self.jb_boost.store(0, Ordering::Relaxed);
        }
        metrics::METRICS
            .jb_boost
            .store(boost as u64, Ordering::Relaxed);
        metrics::METRICS
            .jb_depth
            .store(self.access_units.len() as u64, Ordering::Relaxed);
        // 0.5.23: an IDR decodes from nothing, so everything still queued
        // ahead of it is only delay -- skip it (generation bump; the worker
        // drops stale AUs without decoding or pacing) and never turn the IDR
        // away at the admission limit.
        if is_idr {
            let stale = self.access_units.len() as u64;
            if stale > 0 {
                self.generation.fetch_add(1, Ordering::AcqRel);
                metrics::METRICS.au_superseded.fetch_add(stale, Ordering::Relaxed);
            }
            let access_unit = QueuedAccessUnit {
                data,
                queued_at: Instant::now(),
                generation: self.generation.load(Ordering::Acquire),
                is_idr,
            };
            return match self.access_units.send_timeout(access_unit, IDR_SEND_TIMEOUT) {
                Ok(()) => true,
                Err(SendTimeoutError::Timeout(_)) => {
                    metrics::METRICS.queue_full.fetch_add(1, Ordering::Relaxed);
                    false
                }
                Err(SendTimeoutError::Disconnected(_)) => false,
            };
        }
        // burst_queue 0: keep the 0.5.27 hard cap (the channel was 6 deep).
        if !burst_queue_on() && self.access_units.len() >= MAX_PENDING_ACCESS_UNITS {
            metrics::METRICS.queue_full.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        if let Admission::RejectQueueFull = self
            .scheduler
            .admit(
                self.access_units.len(),
                source_frame_duration_us,
                boost + if burst_queue_on() { BURST_QUEUE_EXTRA } else { 0 },
            )
        {
            metrics::METRICS.queue_full.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        if boost > 0 {
            metrics::METRICS.jb_absorbed.fetch_add(1, Ordering::Relaxed);
        }

        let access_unit = QueuedAccessUnit {
            data,
            queued_at: Instant::now(),
            generation: self.generation.load(Ordering::Acquire),
            is_idr,
        };
        match self.access_units.try_send(access_unit) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                metrics::METRICS.queue_full.fetch_add(1, Ordering::Relaxed);
                false
            }
            Err(TrySendError::Disconnected(_)) => false,
        }
    }

    pub fn reset_decoder(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        metrics::METRICS.resets.fetch_add(1, Ordering::Relaxed);
        let _ = self.commands.send(DecoderCommand::Reset);
    }

    pub fn begin_resync(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        metrics::METRICS.resyncs.fetch_add(1, Ordering::Relaxed);
    }
}

impl Drop for VideoDecodeWorker {
    fn drop(&mut self) {
        let _ = self.commands.send(DecoderCommand::Stop);
    }
}

#[cfg(target_os = "vita")]
fn pin_decoder_thread() {
    let thread_id = unsafe { vitasdk_sys::sceKernelGetThreadId() };
    let result = unsafe {
        vitasdk_sys::sceKernelChangeThreadCpuAffinityMask(
            thread_id,
            vitasdk_sys::SCE_KERNEL_CPU_MASK_USER_2 as i32,
        )
    };
    crate::shell::power::note_thread_pin(
        "decoder",
        vitasdk_sys::SCE_KERNEL_CPU_MASK_USER_2,
        result,
        false,
    );
    if result < 0 {
        eprintln!("Failed to pin video decoder thread to user CPU 2: {result:#x}");
    }
}

fn run_decode_loop(
    access_units: Receiver<QueuedAccessUnit>,
    commands: Receiver<DecoderCommand>,
    generation: Arc<AtomicU64>,
    latest_result: Arc<Mutex<Option<DecodeResult>>>,
    result_ready: Arc<tokio::sync::Notify>,
    initial_decoder: HwVideoDecoder,
    config: DecoderConfig,
    direct_output: Arc<DirectVideoOutput>,
    scheduler: Arc<DecodeScheduler>,
) {
    use std::thread::sleep;
    // 13 ms DisplayClocked pace is the f1bf114 known-good default,
    // now selected by the scheduler (pipeline::decode). The yield
    // duration is chosen per-mode: DisplayClocked → 13 ms, Paced →
    // depth-scaled, PassThrough → 1 ms or 0 if idle.
    let mut decoder = Some(initial_decoder);
    let mut present_gap_ms = PRESENT_GAP_MS;
    let mut frames_decoded: u64 = 0;
    // 0.5.16 decoder drain (see `drain`): the mode is re-read per AU because
    // the hidden setting is stored at stream start, possibly after spawn.
    let mut policy = DrainPolicy::new(drain::DECODER_DRAIN.load(Ordering::Relaxed));
    let mut logged_depth: Option<u32> = None;
    let mut slow_frames: u32 = 0;
    // 0.5.27 standing-backlog detection + pacing diagnostics (decaying sums).
    let mut backlog_since: Option<Instant> = None;
    let mut catching_up = false;
    // Exponential averages (µs) of work and sleep per AU, for the log.
    let (mut pace_work_us, mut pace_sleep_us) = (0f32, 0f32);
    // 0.5.28 gap decay: last park after warm-up / last gap change.
    let mut last_gap_park: Option<Instant> = None;
    let mut last_gap_change = Instant::now();

    loop {
        select_biased! {
            recv(commands) -> command => match command {
                Ok(DecoderCommand::Reset) => {
                    decoder = None;
                    continue;
                }
                Ok(DecoderCommand::Stop) | Err(_) => break,
            },
            recv(access_units) -> access_unit => {
                let Ok(access_unit) = access_unit else { break };
                // Superseded (IDR, resync, reset): drop without decoding and
                // without the pacing gap, so the backlog clears at once.
                if access_unit.generation != generation.load(Ordering::Acquire) {
                    continue;
                }
                let loop_started_at = Instant::now();
                let mode = drain::DECODER_DRAIN.load(Ordering::Relaxed);
                if mode != policy.mode() {
                    policy = DrainPolicy::new(mode);
                    drain::note(|| format!("mode={mode}"));
                }
                // 0.5.25: an opportunistic (+1, unrequested) drain never runs
                // into a backlog -- its ~55 ms restart overflowed the queue
                // at 265.8 s of the 0.5.24 session.
                let drain_method = if policy.drain_before(access_unit.is_idr, Instant::now())
                    && (policy.pending() || access_units.len() <= 1)
                {
                    if !policy.pending() {
                        let depth = policy.depth();
                        let floor = policy.floor();
                        drain::note(|| format!("drain on a natural IDR: depth={depth} floor={floor}"));
                    }
                    mode
                } else {
                    drain::MODE_OFF
                };
                // B4: decoder-owned display. Every AU is decoded into a free
                // display buffer and put on screen at once (IMMEDIATE, tearing
                // accepted); nothing waits for the UI or the vblank, so no
                // backlog builds and nothing needs retiring.
                if crate::shell::direct_present::DECODER_PRESENTS.load(Ordering::Relaxed) {
                    let hw_before = metrics::METRICS.hw_buffered.load(Ordering::Relaxed);
                    let report = decode_queued_access_unit(
                        &mut decoder,
                        config,
                        &generation,
                        &latest_result,
                        &result_ready,
                        access_unit,
                        &direct_output,
                        false,
                        None,
                        true,
                        drain_method,
                    );
                    let drained = observe_decode(&mut policy, &report, &mut logged_depth);
                    if drained {
                        slow_frames = drain::POST_DRAIN_SLOW_FRAMES;
                    }
                    frames_decoded += 1;
                    // A restarted decoder may keep its first IDR back once;
                    // that is the drain's floor, not a pacing problem.
                    if frames_decoded > PRESENT_WARMUP_FRAMES
                        && !drained
                        && !report.recreated
                        && metrics::METRICS.hw_buffered.load(Ordering::Relaxed) != hw_before
                        && present_gap_ms < PRESENT_GAP_MAX_MS
                    {
                        present_gap_ms *= 2;
                        last_gap_change = Instant::now();
                        eprintln!("hw_buffered after warm-up: decode gap -> {present_gap_ms} ms");
                        let gap = present_gap_ms;
                        drain::note(|| format!("pacing gap -> {gap} ms (park)"));
                    }
                    if frames_decoded > PRESENT_WARMUP_FRAMES
                        && metrics::METRICS.hw_buffered.load(Ordering::Relaxed) != hw_before
                    {
                        last_gap_park = Some(Instant::now());
                    }
                    // 0.5.28: the gap used to only ratchet up (2 -> 4 -> 8 ms
                    // after one burst, for the whole session). Halve it after
                    // GAP_DECAY_AFTER without a park.
                    if present_gap_ms > PRESENT_GAP_MS
                        && last_gap_change.elapsed() >= GAP_DECAY_AFTER
                        && last_gap_park.is_none_or(|at| at.elapsed() >= GAP_DECAY_AFTER)
                    {
                        present_gap_ms /= 2;
                        last_gap_change = Instant::now();
                        let gap = present_gap_ms;
                        drain::note(|| format!("pacing gap -> {gap} ms (quiet)"));
                    }
                    // 0.5.16: the restarted decoder gets the widest gap for a
                    // while so a burst behind the IDR does not park again.
                    let gap_ms = if slow_frames > 0 {
                        slow_frames -= 1;
                        PRESENT_GAP_MAX_MS
                    } else {
                        present_gap_ms
                    };
                    // 0.5.27: pace decode STARTS (gap + nominal call time)
                    // instead of sleeping the full gap after every call. In
                    // the 0.5.26 session the loop crept from ~11 to ~16-17 ms
                    // per AU at 225 s -- the 60 fps arrival rate -- so a
                    // 3-4 AU backlog never drained (+50-65 ms for the rest
                    // of the session).
                    let work = loop_started_at.elapsed();
                    let budget = Duration::from_millis(gap_ms + PACE_NOMINAL_CALL_MS);
                    // Standing backlog: AUs still queued for STANDING_QUEUE
                    // straight -> decode them without a gap until empty. The
                    // parks this may cause are drained at the next IDR; a
                    // standing queue would cost its depth x 16.7 ms forever.
                    let queued = access_units.len();
                    let now = Instant::now();
                    if queued == 0 {
                        if let Some(since) = backlog_since.take()
                            && catching_up
                        {
                            let ms = now.duration_since(since).as_millis();
                            drain::note(|| format!("catch-up done after {ms} ms"));
                        }
                        catching_up = false;
                    } else {
                        let since = *backlog_since.get_or_insert(now);
                        let burst = burst_queue_on() && queued >= BURST_CATCHUP_DEPTH;
                        if !catching_up && (burst || now.duration_since(since) >= STANDING_QUEUE) {
                            catching_up = true;
                            let (w, sl) = (pace_work_us as u64, pace_sleep_us as u64);
                            let why = if burst { "burst" } else { "standing queue" };
                            drain::note(|| {
                                format!("{why}: depth={queued} avg work={w}us avg sleep={sl}us -> catch-up")
                            });
                        }
                    }
                    let slept_from = Instant::now();
                    if !catching_up {
                        sleep(budget.saturating_sub(work));
                    }
                    pace_work_us += (work.as_micros() as f32 - pace_work_us) / 60.0;
                    pace_sleep_us += (slept_from.elapsed().as_micros() as f32 - pace_sleep_us) / 60.0;
                    metrics::METRICS
                        .dec_loop_max_us
                        .fetch_max(loop_started_at.elapsed().as_micros() as u64, Ordering::Relaxed);
                    continue;
                }
                // Perf-plan stage 3c (2026-11-26): when a newer access unit is
                // already queued, this one is stale. Decode it anyway — the
                // H.264 reference chain must stay intact — into the
                // decoder-private scratch texture, and never publish it, never
                // pace-sleep after it. The scratch texture is outside the
                // display ring and needs no ring state lock, so a stale decode
                // no longer waits for the UI to consume `pending`: the backlog
                // drains at decode speed instead of the 58 fps presentation
                // rate. (Before: stale AUs blocked on the ring lock, so a
                // 60 fps arrival rate outran the loop and `pipeline_age`
                // drifted upward ~2.5 ms/min.)
                //
                // Revision 3 (2026-11-26): the retire decision needs a DEPTH
                // threshold, not "any". With `!is_empty()` the queue's normal
                // 0<->1 jitter retired 27 % of all access units (4350 of 16205
                // in the bd8904d session), and a retired AU is one the display
                // never gets -- 45 decoded/s instead of 60, seen as 10 fps
                // freezes and jumps. Depth >= 2 only triggers on a real burst.
                let retire = access_units.len() >= RETIRE_DEPTH;
                let scratch = if retire {
                    direct_output.lock_scratch_target()
                } else {
                    None
                };
                if retire && scratch.is_none() {
                    // Renderer has not registered its textures yet.
                    metrics::METRICS.skipped.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                let report = decode_queued_access_unit(
                    &mut decoder,
                    config,
                    &generation,
                    &latest_result,
                    &result_ready,
                    access_unit,
                    &direct_output,
                    retire,
                    scratch,
                    false,
                    drain_method,
                );
                observe_decode(&mut policy, &report, &mut logged_depth);
                // 0.5.47: a call that already used up the B4 pace budget is
                // paced by the hardware itself (low-delay mode: ~13 ms per
                // synchronous call). The 2 ms yield on top capped the
                // UI-presented path (HUD sessions) under the 60 fps arrival
                // rate. Fast calls (low delay off, ~2.3 ms) still yield, as
                // the paragraph below requires.
                let paced_by_call = loop_started_at.elapsed()
                    >= Duration::from_millis(PRESENT_GAP_MS + PACE_NOMINAL_CALL_MS);
                // Stage 3c, revision 2 (2026-11-26): the retire path is kept but
                // the pace sleep is NO LONGER skipped for retired AUs. The first
                // revision slept only for fresh frames, so a backlog drained at
                // full decode speed; the device A/B showed that unpaced feeding
                // makes sceAvcdec buffer pictures internally (`hw_buffered`
                // 0.86/s vs 0.008/s), which is the 1 s accumulation. Pacing every
                // decode keeps the decoder gated by the display while still
                // retiring stale pictures without publishing them.
                if !paced_by_call {
                    sleep(scheduler.yield_after_decode(access_units.len()));
                }
                metrics::METRICS
                    .dec_loop_max_us
                    .fetch_max(loop_started_at.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
        }
    }
}

fn decode_queued_access_unit(
    decoder: &mut Option<HwVideoDecoder>,
    config: DecoderConfig,
    generation: &AtomicU64,
    latest_result: &Mutex<Option<DecodeResult>>,
    result_ready: &tokio::sync::Notify,
    access_unit: QueuedAccessUnit,
    direct_output: &DirectVideoOutput,
    retire: bool,
    scratch: Option<DirectVideoTargetGuard<'_>>,
    present: bool,
    drain_method: u8,
) -> DecodeReport {
    let mut report = DecodeReport::default();
    if access_unit.generation != generation.load(Ordering::Acquire) {
        return report;
    }

    if decoder.is_none() {
        match HwVideoDecoder::new(config) {
            Ok(new_decoder) => {
                *decoder = Some(new_decoder);
                report.recreated = true;
            }
            Err(error) => {
                publish_result(
                    latest_result,
                    result_ready,
                    Err(format!("failed to recreate H264 decoder: {error:#}")),
                );
                return report;
            }
        }
    }

    // Stage 3: a stale frame arrives with its scratch texture pre-locked by
    // the caller; the normal path locks the display ring as before.
    let lock_started_at = Instant::now();
    let direct_target = match scratch {
        Some(target) => target,
        None if present => {
            let Some(target) = direct_output.lock_present_target() else {
                metrics::METRICS.skipped.fetch_add(1, Ordering::Relaxed);
                return report;
            };
            target
        }
        None => {
            let Some(target) = direct_output.lock_decode_target() else {
                // Do not decode until the renderer has registered its two GXM textures. There is no
                // legacy output buffer to copy from anymore.
                metrics::METRICS.skipped.fetch_add(1, Ordering::Relaxed);
                return report;
            };
            target
        }
    };
    metrics::METRICS
        .dec_lock_max_us
        .fetch_max(lock_started_at.elapsed().as_micros() as u64, Ordering::Relaxed);

    // 0.5.16 drain: empty the decoder right before this IDR (its held
    // pictures are discarded unseen). A decoder created just now is empty.
    if drain_method != drain::MODE_OFF && !report.recreated {
        report.drained = drain_decoder(decoder, config);
        if decoder.is_none() {
            publish_result(
                latest_result,
                result_ready,
                Err("failed to recreate H264 decoder for a drain".to_owned()),
            );
            return report;
        }
    }

    // Measure the hardware call and contain an unexpected decoder panic inside its worker.
    if let Some(d) = decoder.as_mut() {
        d.set_next_origin(access_unit.queued_at);
    }
    let decode_started_at = Instant::now();
    let mut decode_result = decode_caught(decoder, &access_unit.data, direct_target.target);
    if report.drained == Some(drain::MODE_RESTART) && !matches!(decode_result, Ok(Ok(_))) {
        // The restarted decoder refused the IDR: rebuild it and decode the IDR
        // again rather than lose it (a lost IDR freezes until the next one).
        drain::note(|| "drain: IDR refused after restart; rebuilding and decoding it again".to_owned());
        *decoder = None;
        match HwVideoDecoder::new(config) {
            Ok(new_decoder) => {
                *decoder = Some(new_decoder);
                report.drained = Some(drain::METHOD_REBUILD);
                decode_result = decode_caught(decoder, &access_unit.data, direct_target.target);
            }
            Err(error) => {
                publish_result(
                    latest_result,
                    result_ready,
                    Err(format!("failed to recreate H264 decoder: {error:#}")),
                );
                return report;
            }
        }
    }
    let decode_call_us = decode_started_at.elapsed().as_micros() as u64;
    metrics::METRICS.decode_us.store(decode_call_us, Ordering::Relaxed);
    metrics::METRICS
        .dec_call_max_us
        .fetch_max(decode_call_us, Ordering::Relaxed);
    if access_unit.generation != generation.load(Ordering::Acquire) {
        return report;
    }

    match decode_result {
        Ok(Ok(status @ DecodeStatus::Picture)) => {
            report.status = Some(status);
            if retire {
                // Stage 3: the picture is stale (a newer access unit was
                // queued behind it). It is retired before display — the
                // texture guard drops without publish, so the slot stays
                // free — while the decoder's reference state stays correct.
                metrics::METRICS.au_scratch.fetch_add(1, Ordering::Relaxed);
            } else if present {
                // B4: on screen now, from this thread. The state lock is still
                // held, so the surface cannot free the buffer underneath.
                let t = direct_target.target;
                crate::shell::direct_present::present_target(
                    t.ptr,
                    t.pitch,
                    4,
                    0,
                    direct_output.width,
                    direct_output.height,
                );
                let presented_at = Instant::now();
                // 0.5.47: the stats HUD goes into the frame itself (see
                // `hud_overlay`), so a HUD no longer forces the UI path. It is
                // drawn AFTER the flip so the picture never waits for it (the
                // stats may be late, the stream may not). No visible tear:
                // the runs go top to bottom ~20x faster than scanout (~1.5
                // vs ~30 us per row), so at worst the row being scanned at
                // the flip misses the HUD for one refresh.
                if let Some(hud) = super::hud_overlay::current() {
                    // SAFETY: `t` is this frame's display buffer; the state
                    // lock (held until `mark_presented`) keeps the surface
                    // from freeing it, and the decoder never targets the
                    // displayed buffer.
                    unsafe {
                        hud.blit(t.ptr, t.pitch, direct_output.width, direct_output.height);
                    }
                    metrics::METRICS
                        .hud_blit_max_us
                        .fetch_max(presented_at.elapsed().as_micros() as u64, Ordering::Relaxed);
                }
                let (texture_index, generation) = direct_target.mark_presented();
                metrics::METRICS.decoded.fetch_add(1, Ordering::Relaxed);
                metrics::METRICS.presented.fetch_add(1, Ordering::Relaxed);
                metrics::METRICS.display_pickup_us.store(0, Ordering::Relaxed);
                let pipeline_age_us = presented_at
                    .saturating_duration_since(access_unit.queued_at)
                    .as_micros() as u64;
                metrics::METRICS
                    .pipeline_age_us
                    .store(pipeline_age_us, Ordering::Relaxed);
                metrics::METRICS
                    .pipeline_age_max_us
                    .fetch_max(pipeline_age_us, Ordering::Relaxed);
                // 0.5.45: received -> on screen for the picture actually
                // shown (its own AU's origin, decoder-held time included).
                if let Some(origin) = decoder.as_ref().and_then(|d| d.last_output_origin()) {
                    let shown_age_us =
                        presented_at.saturating_duration_since(origin).as_micros() as u64;
                    metrics::METRICS.shown_age_us.store(shown_age_us, Ordering::Relaxed);
                    metrics::METRICS.shown_age_max_us.fetch_max(shown_age_us, Ordering::Relaxed);
                }
                publish_result(
                    latest_result,
                    result_ready,
                    Ok(DecodedFrame {
                        texture_index,
                        generation,
                        published_at: Instant::now(),
                    }),
                );
            } else {
                metrics::METRICS.decoded.fetch_add(1, Ordering::Relaxed);
                let (texture_index, generation) = direct_target.publish();
                let pipeline_age_us = access_unit.queued_at.elapsed().as_micros() as u64;
                metrics::METRICS
                    .pipeline_age_us
                    .store(pipeline_age_us, Ordering::Relaxed);
                metrics::METRICS
                    .pipeline_age_max_us
                    .fetch_max(pipeline_age_us, Ordering::Relaxed);
                publish_result(
                    latest_result,
                    result_ready,
                    Ok(DecodedFrame {
                        texture_index,
                        generation,
                        published_at: Instant::now(),
                    }),
                );
            }
        }
        Ok(Ok(DecodeStatus::Parked)) => {
            report.status = Some(DecodeStatus::Parked);
            metrics::METRICS.hw_buffered.fetch_add(1, Ordering::Relaxed);
        }
        Ok(Err(error)) => {
            *decoder = None;
            publish_result(latest_result, result_ready, Err(error.to_string()));
        }
        Err(_) => {
            eprintln!("H264 decoder panicked; recreating decoder on next frame");
            *decoder = None;
            publish_result(
                latest_result,
                result_ready,
                Err("H264 decoder panicked and was restarted".to_owned()),
            );
        }
    }
    report
}

/// One decode call with an unexpected decoder panic contained.
fn decode_caught(
    decoder: &mut Option<HwVideoDecoder>,
    data: &[u8],
    target: VideoTextureTarget,
) -> std::thread::Result<Result<DecodeStatus>> {
    catch_unwind(AssertUnwindSafe(|| {
        decoder.as_mut().expect("decoder present").decode(data, target)
    }))
}

/// Empties the decoder before an IDR: delete and recreate the handle in
/// place (0.5.18, ~55 ms), falling back to a full rebuild (library + memory,
/// ~208 ms) when that fails. Returns the method that took effect; leaves
/// `decoder` None only when the rebuild failed.
fn drain_decoder(decoder: &mut Option<HwVideoDecoder>, config: DecoderConfig) -> Option<u8> {
    let started_at = Instant::now();
    {
        let result = catch_unwind(AssertUnwindSafe(|| {
            decoder
                .as_mut()
                .expect("decoder present")
                .restart_in_place()
        }));
        match result {
            Ok(Ok(())) => {
                let took_us = started_at.elapsed().as_micros();
                drain::note(|| format!("drain: restarted in place, {took_us} us"));
                metrics::METRICS.dec_drains.fetch_add(1, Ordering::Relaxed);
                return Some(drain::MODE_RESTART);
            }
            Ok(Err(error)) => drain::note(|| format!("drain: restart failed ({error:#}); rebuilding")),
            Err(_) => drain::note(|| "drain: restart panicked; rebuilding".to_owned()),
        }
    }
    *decoder = None;
    match HwVideoDecoder::new(config) {
        Ok(new_decoder) => {
            *decoder = Some(new_decoder);
            let took_us = started_at.elapsed().as_micros();
            drain::note(|| format!("drain: rebuilt, {took_us} us"));
            metrics::METRICS.dec_drains.fetch_add(1, Ordering::Relaxed);
            Some(drain::METHOD_REBUILD)
        }
        Err(error) => {
            drain::note(|| format!("drain: rebuild failed: {error:#}"));
            None
        }
    }
}

/// 0.5.16: feeds one decode into the drain policy, keeps `dec_lag` (held
/// pictures) current and logs depth changes. Returns `true` when a drain ran before this AU.
fn observe_decode(
    policy: &mut DrainPolicy,
    report: &DecodeReport,
    logged_depth: &mut Option<u32>,
) -> bool {
    let now = Instant::now();
    if report.recreated {
        policy.on_restarted(now, false);
        drain::note(|| "decoder created".to_owned());
    }
    if let Some(method) = report.drained {
        let before = policy.depth();
        policy.on_restarted(now, true);
        drain::DRAIN_KEYFRAME_REQUEST.store(false, Ordering::Relaxed);
        drain::note(|| format!("drained: method={method} depth_before={before}"));
    }
    match report.status {
        Some(DecodeStatus::Parked) => policy.on_parked(now),
        Some(DecodeStatus::Picture) => {
            if let Some(floor) = policy.on_picture() {
                drain::note(|| format!("floor={floor}"));
            }
        }
        None => {}
    }
    let depth = policy.depth();
    metrics::METRICS.dec_lag.store(i64::from(depth), Ordering::Relaxed);
    if *logged_depth != Some(depth) {
        *logged_depth = Some(depth);
        drain::note(|| format!("depth={depth}"));
    }
    if policy.poll(now) {
        drain::DRAIN_KEYFRAME_REQUEST.store(true, Ordering::Relaxed);
        let floor = policy.floor();
        drain::note(|| format!("ask keyframe: depth={depth} floor={floor}"));
    }
    report.drained.is_some()
}

fn publish_result(
    slot: &Mutex<Option<DecodeResult>>,
    result_ready: &tokio::sync::Notify,
    result: DecodeResult,
) {
    if let Ok(mut latest) = slot.lock()
        && latest.replace(result).is_some()
    {
        metrics::METRICS.replaced.fetch_add(1, Ordering::Relaxed);
    }
    result_ready.notify_one();
}