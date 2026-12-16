//! PS (Home) button capture while streaming.
//!
//! Mechanism (vita-moonlight commit `6690a4e`, decoded in
//! HOME-BUTTON-BRAINSTORM.md §2): `sceShellUtilLock(PS_BTN | PS_BTN_2)` makes
//! the shell ignore PS presses, and an fself built with the
//! `0x2800000000000001` / `-at 0x0E` attributes exposes the PS bit
//! (`SCE_CTRL_PSBUTTON`, 0x00010000) in ordinary `sceCtrlPeekBufferPositiveExt2`
//! samples. Pure userland — no hooks, no kernel modules.
//!
//! Gestures — three press tiers (user-specified on-device, 2026-11-09;
//! retimed 2026-12-16): tap (release <= 350 ms) ->
//! [`PsButtonTick::GuidePressed`] (host draws the Xbox guide); hold >= 400 ms
//! -> unlock + a 2 s passthrough window ([`PsButtonTick::PassthroughArmed`]).
//! Releasing then lands on the Vita home screen (device finding: the shell
//! acts on the unlocked release edge); a fresh press inside the window
//! reaches the shell too, and the re-lock waits for release. Keeping the
//! button held hands control to the OS, whose own long-press Quick Menu is
//! the third tier (a deliberate one). The shell times that long press from
//! the physical press, so the unlock must come well before it (see
//! `PS_HOLD_TO_VITA_MS`).
//!
//! Resilience (brainstorm §6): the lock fails open. `spawn_watchdog` runs on
//! CPU 1; if the main loop stalls > 5 s while the lock is held it unlocks and
//! latches capture off until the next `set_watchdog_armed(true)` (a stream
//! restart implies a live main thread). `force_unlock` before
//! `sceKernelExitProcess` (Enso quirk: exiting while locked can wedge PS in
//! LiveArea). All state is lock-free atomics; tick/watchdog paths allocate,
//! log and panic nowhere.
//!
//! SDL2 coexistence (brainstorm §2): peeking is read-only and this module
//! NEVER calls `sceCtrlSetSamplingMode[Ext]` — SDL's Vita backend owns the
//! sampling mode (`ANALOG_WIDE` via Ext) and touching it would downgrade
//! SDL's analog range. Ports 0 *and* 1 are polled because on PSTV /
//! ds34vita a DualShock's PS press lands on port 1.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use vitasdk_sys::{
    SceCtrlData, SCE_CTRL_PSBUTTON, SCE_SHELL_UTIL_LOCK_TYPE_PS_BTN,
    SCE_SHELL_UTIL_LOCK_TYPE_PS_BTN_2, sceCtrlPeekBufferPositiveExt2, sceShellUtilInitEvents,
    sceShellUtilLock, sceShellUtilUnlock,
};

/// Shell acts on press rising edges, so gestures are release-edge detected
/// and re-lock defers past any held button (brainstorm §4/§5). Three press
/// tiers (user-specified on-device, 2026-11-09): tap -> host Guide; hold
/// >= PS_HOLD_TO_VITA_MS -> unlock + passthrough window (release for the
/// Vita home screen); keep holding -> the OS's own Quick Menu, which takes
/// over once the button is unlocked and held.
const PS_TAP_MAX_MS: i64 = 350;
/// Must stay well below the shell's own long-press time, which it counts
/// from the PHYSICAL press even while the button is locked: 1200 ms was
/// tried (2026-12-16, 2d57688) and releasing then opened the Quick Menu
/// instead of the home screen; 600 ms worked but left a very short window
/// to release before the Quick Menu. 0.5.47: 400 ms (user choice,
/// 2026-12-16) -- the window to release for the Vita home screen starts
/// 200 ms sooner; the price is a 350-400 ms dead zone instead of 350-600.
const PS_HOLD_TO_VITA_MS: i64 = 400;
const PS_PASS_WINDOW_MS: i64 = 2000;
const WATCHDOG_TIMEOUT: Duration = Duration::from_secs(5);
const WATCHDOG_POLL: Duration = Duration::from_millis(500);

/// Both PS lock types in one call, as vita-moonlight `6690a4e` does.
const PS_LOCK_TYPES: u32 = SCE_SHELL_UTIL_LOCK_TYPE_PS_BTN | SCE_SHELL_UTIL_LOCK_TYPE_PS_BTN_2;

/// Result of one poll-window tick of the PS-button gesture machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PsButtonTick {
    Idle,
    GuidePressed,
    PassthroughArmed { until: Instant },
}

// Permanent latch: set only by force_unlock (process quitting / forced off).
static DISABLED: AtomicBool = AtomicBool::new(false);
static INIT_DONE: AtomicBool = AtomicBool::new(false);
// Gesture state (main thread only; atomics so the watchdog can share the
// lock bit without a mutex).
static LAST_PRESSED: AtomicBool = AtomicBool::new(false);
static PRESS_START_MS: AtomicI64 = AtomicI64::new(0);
static ARMED_THIS_PRESS: AtomicBool = AtomicBool::new(false);
// Set by `consume_press` when the SELECT + PS menu combo used this press:
// its release fires no Guide, its hold arms no passthrough, and the lock is
// kept until it is released. Cleared on each rising edge.
static CONSUMED_THIS_PRESS: AtomicBool = AtomicBool::new(false);
static PASS_WINDOW_END_MS: AtomicI64 = AtomicI64::new(0);
// Lock bookkeeping: LAST_APPLIED guards against per-tick syscall spam,
// IS_PS_LOCKED reflects the shell only when the syscall succeeded.
static LAST_APPLIED_LOCK: AtomicBool = AtomicBool::new(false);
static IS_PS_LOCKED: AtomicBool = AtomicBool::new(false);
// Watchdog: armed per stream, trips off latched until the next arm.
static WATCHDOG_ARMED: AtomicBool = AtomicBool::new(false);
static WATCHDOG_TRIPPED: AtomicBool = AtomicBool::new(false);
static WATCHDOG_SPAWNED: AtomicBool = AtomicBool::new(false);
static WATCHDOG_PINNED: AtomicBool = AtomicBool::new(false);
static HEARTBEAT_MS: AtomicI64 = AtomicI64::new(0);

static TIME_ANCHOR: OnceLock<Instant> = OnceLock::new();

fn now_millis() -> i64 {
    TIME_ANCHOR.get_or_init(Instant::now).elapsed().as_millis() as i64
}

fn instant_at(ms: i64) -> Instant {
    *TIME_ANCHOR.get_or_init(Instant::now) + Duration::from_millis(ms as u64)
}

/// One-time shell-util setup; idempotent. Called lazily from the first
/// capture-enabled `tick` — NOT at startup — so a build with capture off
/// makes zero shell/ctrl syscalls versus the pre-capture binary (bisect
/// safety after the C1-9654-4 incident; brainstorm §11).
pub fn init() {
    if INIT_DONE.swap(true, Ordering::AcqRel) {
        return;
    }
    let result = unsafe { sceShellUtilInitEvents(0) };
    if result != 0 {
        eprintln!("ps_button: sceShellUtilInitEvents failed: {result:#x}");
    }
}

/// PS-button gesture machine, called from the main input poll window.
pub fn tick(capture_enabled: bool, streaming_unpaused: bool) -> PsButtonTick {
    if DISABLED.load(Ordering::Relaxed) {
        return PsButtonTick::Idle;
    }
    if capture_enabled {
        init();
    } else {
        // Capture off: forget any in-flight gesture so a stale hold can't
        // fire across a pause or a setting flip, release the lock if we held
        // one, and touch no syscalls at all (peek below is gated on this).
        LAST_PRESSED.store(false, Ordering::Relaxed);
        PRESS_START_MS.store(0, Ordering::Relaxed);
        ARMED_THIS_PRESS.store(false, Ordering::Relaxed);
        CONSUMED_THIS_PRESS.store(false, Ordering::Relaxed);
        PASS_WINDOW_END_MS.store(0, Ordering::Relaxed);
        if LAST_APPLIED_LOCK.swap(false, Ordering::Relaxed) {
            apply_lock(false);
        }
        return PsButtonTick::Idle;
    }

    let now = now_millis();
    let pressed = peek_pressed();

    // Passthrough window expiry: the window outlives its deadline while the
    // button is still held (re-lock must wait for release, brainstorm §5
    // edge-safety) and clears once it expires into a released button.
    let window_end = PASS_WINDOW_END_MS.load(Ordering::Relaxed);
    if window_end != 0 && now >= window_end && !pressed {
        PASS_WINDOW_END_MS.store(0, Ordering::Relaxed);
    }
    let pass_active = PASS_WINDOW_END_MS.load(Ordering::Relaxed) != 0;

    let desired_lock = capture_enabled
        && streaming_unpaused
        && !pass_active
        && !WATCHDOG_TRIPPED.load(Ordering::Relaxed);
    let applied = LAST_APPLIED_LOCK.load(Ordering::Relaxed);
    // A press consumed by the SELECT + PS menu combo keeps the lock while it
    // is held: the menu it opens pauses the stream (desired_lock false), and
    // unlocking under the held button would hand its release edge to the
    // shell -- the Vita would jump to the home screen.
    let consumed_held =
        pressed && LAST_PRESSED.load(Ordering::Relaxed) && CONSUMED_THIS_PRESS.load(Ordering::Relaxed);
    // Apply only on desired CHANGE, and never lock under a held PS button —
    // the edge-triggered shell would see the release edge of a hold that
    // predates the lock (defer to a later tick instead).
    if desired_lock != applied
        && (!desired_lock || !pressed)
        && (desired_lock || !consumed_held)
    {
        apply_lock(desired_lock);
    }

    if pressed {
        if !LAST_PRESSED.load(Ordering::Relaxed) {
            // Rising edge: press begins.
            PRESS_START_MS.store(now, Ordering::Relaxed);
            ARMED_THIS_PRESS.store(false, Ordering::Relaxed);
            CONSUMED_THIS_PRESS.store(false, Ordering::Relaxed);
        } else {
            let start = PRESS_START_MS.load(Ordering::Relaxed);
            let held_ms = now.saturating_sub(start);
            if start != 0
                && held_ms >= PS_HOLD_TO_VITA_MS
                && !ARMED_THIS_PRESS.load(Ordering::Relaxed)
                && !CONSUMED_THIS_PRESS.load(Ordering::Relaxed)
                && IS_PS_LOCKED.load(Ordering::Relaxed)
            {
                // Mid-hold tier: unlock and open the passthrough window —
                // the user releases for the Vita home screen (the shell acts
                // on the unlocked release edge; a fresh press inside the
                // window works too). Keep holding instead and the OS's own
                // long-press Quick Menu takes over (that shell behavior is the third,
                // intentional tier), while the window expires on release and
                // the lock is restored on a later tick.
                ARMED_THIS_PRESS.store(true, Ordering::Relaxed);
                let until_ms = now + PS_PASS_WINDOW_MS;
                PASS_WINDOW_END_MS.store(until_ms, Ordering::Relaxed);
                apply_lock(false);
                return PsButtonTick::PassthroughArmed {
                    until: instant_at(until_ms),
                };
            }
        }
    } else if LAST_PRESSED.load(Ordering::Relaxed) {
        // Release edge: a short tap with nothing armed fires the host Guide.
        let start = PRESS_START_MS.load(Ordering::Relaxed);
        let held_ms = now.saturating_sub(start);
        let armed = ARMED_THIS_PRESS.load(Ordering::Relaxed);
        let consumed = CONSUMED_THIS_PRESS.swap(false, Ordering::Relaxed);
        PRESS_START_MS.store(0, Ordering::Relaxed);
        ARMED_THIS_PRESS.store(false, Ordering::Relaxed);
        if start != 0
            && held_ms <= PS_TAP_MAX_MS
            && streaming_unpaused
            && !pass_active
            && !armed
            && !consumed
            // Fail-open guard: if the shell lock was never acquired (e.g. a
            // non-attributed fself makes sceShellUtilLock fail), the button
            // is native — the OS already saw this tap, so we must not also
            // fire the host Guide.
            && is_ps_locked()
        {
            LAST_PRESSED.store(false, Ordering::Relaxed);
            return PsButtonTick::GuidePressed;
        }
    }
    LAST_PRESSED.store(pressed, Ordering::Relaxed);
    PsButtonTick::Idle
}

/// Main loop calls this every iteration; silence for > 5 s while the lock is
/// held makes the watchdog release it.
pub fn bump_heartbeat() {
    HEARTBEAT_MS.store(now_millis(), Ordering::Relaxed);
}

/// Arm the watchdog (stream live). Re-arming also clears a previous
/// watchdog-trip latch — a stream restart implies a live main thread — and
/// refreshes the heartbeat so a stale one can't trip instantly.
pub fn set_watchdog_armed(armed: bool) {
    WATCHDOG_ARMED.store(armed, Ordering::Relaxed);
    if armed {
        WATCHDOG_TRIPPED.store(false, Ordering::Relaxed);
        HEARTBEAT_MS.store(now_millis(), Ordering::Relaxed);
    }
}

/// Unlock both PS lock types and permanently disable this module (tick
/// becomes a no-op `Idle`). Must run before `sceKernelExitProcess` — Enso
/// 3.60/3.65 can leave PS unresponsive in LiveArea when exiting while locked.
pub fn force_unlock() {
    let _ = unsafe { sceShellUtilUnlock(PS_LOCK_TYPES) };
    IS_PS_LOCKED.store(false, Ordering::Relaxed);
    LAST_APPLIED_LOCK.store(false, Ordering::Relaxed);
    DISABLED.store(true, Ordering::Relaxed);
}

pub fn is_ps_locked() -> bool {
    IS_PS_LOCKED.load(Ordering::Relaxed)
}

/// Whether the PS button is currently held. Reflects the LAST_PRESSED sample
/// from the last `tick` (the main loop polls every 4 ms), not a live interrupt.
pub fn is_pressed() -> bool {
    LAST_PRESSED.load(Ordering::Relaxed)
}

/// The SELECT + PS menu combo used the PS press in flight: its release fires
/// no Xbox Guide, holding it arms no passthrough, and the lock stays on until
/// it is released (see `tick`).
pub fn consume_press() {
    CONSUMED_THIS_PRESS.store(true, Ordering::Relaxed);
}

/// Whether the press in flight was already used by the menu combo.
pub fn press_consumed() -> bool {
    CONSUMED_THIS_PRESS.load(Ordering::Relaxed)
}

/// Total hold (from the physical press) after which the Vita shell opens its
/// own Quick Menu: the shell's timer, counted from the press even while the
/// button is locked. Not measured -- an estimate used only to time the end
/// of the HUD bar. The 2d57688 test bounds it below ~1.5 s (unlock at
/// 1200 ms + reaction landed in the Quick Menu); needs device calibration.
pub const PS_QUICK_MENU_MS: i64 = 2000;

/// What letting go of the PS button would do right now (HUD only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PsHoldPhase {
    /// Release fires the Xbox guide (tap window).
    XboxGuide,
    /// Dead zone between the tap window and the unlock: release does
    /// nothing, keep holding for the Vita home screen.
    KeepHolding,
    /// Unlocked: release lands on the Vita home screen.
    VitaHome,
    /// Held past the shell's long-press: its Quick Menu is opening.
    VitaQuickMenu,
}

/// The PS press in flight, as the hold HUD shows it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PsHold {
    pub held_ms: i64,
    pub phase: PsHoldPhase,
}

impl PsHold {
    /// Progress bar fill, 0..=1. See `hold_bar_fraction`.
    pub fn bar_fraction(&self) -> f32 {
        hold_bar_fraction(self.held_ms)
    }
}

/// Fraction of the bar where the hold switches from Xbox to Vita.
pub const HOLD_BAR_CHECKPOINT: f32 = 0.5;

/// Piecewise bar timing: the first half covers the hold up to the unlock,
/// the second half the rest of the way to the Quick Menu, so the Xbox→Vita
/// checkpoint always sits in the middle of the bar.
pub fn hold_bar_fraction(held_ms: i64) -> f32 {
    let held = held_ms.max(0) as f32;
    let unlock = PS_HOLD_TO_VITA_MS as f32;
    if held < unlock {
        return HOLD_BAR_CHECKPOINT * held / unlock;
    }
    let rest = (PS_QUICK_MENU_MS - PS_HOLD_TO_VITA_MS) as f32;
    let past = ((held - unlock) / rest).min(1.0);
    HOLD_BAR_CHECKPOINT + (1.0 - HOLD_BAR_CHECKPOINT) * past
}

fn hold_phase(held_ms: i64, armed: bool) -> PsHoldPhase {
    if armed {
        if held_ms >= PS_QUICK_MENU_MS {
            PsHoldPhase::VitaQuickMenu
        } else {
            PsHoldPhase::VitaHome
        }
    } else if held_ms <= PS_TAP_MAX_MS {
        PsHoldPhase::XboxGuide
    } else {
        PsHoldPhase::KeepHolding
    }
}

/// The PS press in flight, for the hold HUD. `None` when the button is up,
/// when the SELECT + PS combo used the press, or when the press is not ours
/// (lock not held and not armed: the shell already has the button, so
/// nothing would go to the Xbox). The phase follows the real arm state, not
/// the clock, so the HUD never says "Vita home" before the unlock happened.
pub fn current_hold() -> Option<PsHold> {
    if !LAST_PRESSED.load(Ordering::Relaxed) || CONSUMED_THIS_PRESS.load(Ordering::Relaxed) {
        return None;
    }
    let start = PRESS_START_MS.load(Ordering::Relaxed);
    if start == 0 {
        return None;
    }
    let armed = ARMED_THIS_PRESS.load(Ordering::Relaxed);
    if !armed && !IS_PS_LOCKED.load(Ordering::Relaxed) {
        return None;
    }
    let held_ms = now_millis().saturating_sub(start);
    Some(PsHold {
        held_ms,
        phase: hold_phase(held_ms, armed),
    })
}

/// Spawn the fail-open watchdog once (idempotent). Pinned to CPU 1 — the RTC
/// core — because the main thread lives on CPU 0 and a same-core watchdog
/// would starve if the main thread spin-hangs (brainstorm §6). The pin is
/// applied lazily on the first armed iteration so an unarmed watchdog makes
/// no syscalls at all.
pub fn spawn_watchdog() {
    if WATCHDOG_SPAWNED.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("ps-watchdog".into())
        .spawn(|| {
            loop {
                std::thread::sleep(WATCHDOG_POLL);
                if !WATCHDOG_ARMED.load(Ordering::Relaxed) {
                    continue;
                }
                if !WATCHDOG_PINNED.swap(true, Ordering::AcqRel) {
                    pin_watchdog_thread();
                }
                if !IS_PS_LOCKED.load(Ordering::Relaxed) {
                    continue;
                }
                let now = now_millis();
                let heartbeat = HEARTBEAT_MS.load(Ordering::Relaxed);
                if now.saturating_sub(heartbeat) <= WATCHDOG_TIMEOUT.as_millis() as i64 {
                    continue;
                }
                // Main loop stalled while capture is on: release the lock and
                // latch capture off until the next arm. Latching (not
                // re-arming) means a possibly-frozen main loop can never
                // re-lock — the re-lock race is eliminated by construction.
                let _ = unsafe { sceShellUtilUnlock(PS_LOCK_TYPES) };
                IS_PS_LOCKED.store(false, Ordering::Relaxed);
                LAST_APPLIED_LOCK.store(false, Ordering::Relaxed);
                WATCHDOG_TRIPPED.store(true, Ordering::Relaxed);
            }
        });
    if let Err(error) = spawned {
        eprintln!("ps_button: watchdog spawn failed: {error}");
        WATCHDOG_SPAWNED.store(false, Ordering::Relaxed);
    }
}

fn pin_watchdog_thread() {
    let thread_id = unsafe { vitasdk_sys::sceKernelGetThreadId() };
    let result = unsafe {
        vitasdk_sys::sceKernelChangeThreadCpuAffinityMask(
            thread_id,
            vitasdk_sys::SCE_KERNEL_CPU_MASK_USER_1 as i32,
        )
    };
    if result < 0 {
        eprintln!("ps_button: failed to pin watchdog to CPU 1: {result:#x}");
    }
}

/// PS bit from ctrl port 0 (handheld) or port 1 (PSTV / ds34vita pads).
/// Ext2 peek only — plain Peek filters system buttons on several firmwares,
/// and sampling mode is never touched (SDL owns it).
fn peek_pressed() -> bool {
    unsafe {
        let mut port0: SceCtrlData = std::mem::zeroed();
        let mut port1: SceCtrlData = std::mem::zeroed();
        let ok0 = sceCtrlPeekBufferPositiveExt2(0, &mut port0, 1) >= 0;
        let ok1 = sceCtrlPeekBufferPositiveExt2(1, &mut port1, 1) >= 0;
        (ok0 && port0.buttons & SCE_CTRL_PSBUTTON != 0)
            || (ok1 && port1.buttons & SCE_CTRL_PSBUTTON != 0)
    }
}

/// Apply the desired lock state. The desired state is marked applied even if
/// the syscall fails (a non-attributed fself makes sceShellUtilLock fail with
/// 0x801011xx): retrying per tick would spam the shell, and a failed lock
/// fails open — PS stays native and IS_PS_LOCKED stays false, so neither the
/// hold-to-arm path nor the watchdog ever act on a lock we don't hold.
fn apply_lock(locked: bool) {
    let result = unsafe {
        if locked {
            sceShellUtilLock(PS_LOCK_TYPES)
        } else {
            sceShellUtilUnlock(PS_LOCK_TYPES)
        }
    };
    LAST_APPLIED_LOCK.store(locked, Ordering::Relaxed);
    IS_PS_LOCKED.store(locked && result == 0, Ordering::Relaxed);
}

#[cfg(test)]
mod hold_hud_tests {
    use super::*;

    #[test]
    fn bar_checkpoint_is_the_unlock() {
        assert_eq!(hold_bar_fraction(0), 0.0);
        assert_eq!(hold_bar_fraction(PS_HOLD_TO_VITA_MS), HOLD_BAR_CHECKPOINT);
        assert!(hold_bar_fraction(PS_HOLD_TO_VITA_MS - 1) < HOLD_BAR_CHECKPOINT);
    }

    #[test]
    fn bar_ends_at_the_quick_menu_and_stays_full() {
        assert_eq!(hold_bar_fraction(PS_QUICK_MENU_MS), 1.0);
        assert_eq!(hold_bar_fraction(PS_QUICK_MENU_MS + 5000), 1.0);
        let mid = (PS_HOLD_TO_VITA_MS + PS_QUICK_MENU_MS) / 2;
        assert!((hold_bar_fraction(mid) - 0.75).abs() < 0.01);
    }

    #[test]
    fn phase_follows_arm_state_not_the_clock() {
        assert_eq!(hold_phase(100, false), PsHoldPhase::XboxGuide);
        assert_eq!(hold_phase(PS_TAP_MAX_MS, false), PsHoldPhase::XboxGuide);
        assert_eq!(hold_phase(PS_TAP_MAX_MS + 1, false), PsHoldPhase::KeepHolding);
        // Past the unlock time but the arm has not run yet: still waiting.
        assert_eq!(hold_phase(PS_HOLD_TO_VITA_MS + 50, false), PsHoldPhase::KeepHolding);
        assert_eq!(hold_phase(PS_HOLD_TO_VITA_MS, true), PsHoldPhase::VitaHome);
        assert_eq!(hold_phase(PS_QUICK_MENU_MS, true), PsHoldPhase::VitaQuickMenu);
    }
}
