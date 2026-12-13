// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Automated round-trip latency probe (0.5.12, 2026-12-13).
//!
//! Why: every latency change felt this session (repair window Short, the
//! accumulation without keyframe requests, the 0.5.11 regression) sat on the
//! console side, where the Vita's metrics (all relative to an in-session
//! anchor) cannot see it. The probe measures the full round trip in
//! milliseconds: press the Xbox button (opens/closes the guide), then time
//! until the first access unit that is clearly larger than the recent median
//! completes. That covers Vita input send -> Wi-Fi -> console input -> UI
//! render -> encode -> Wi-Fi -> AU complete. Decode + scanout to mid-screen
//! (~10 ms, measured separately) come on top.
//!
//! Started from the pause menu ("Latency test"). Best run on the Xbox home
//! screen: static content makes the guide's first frame stand out.
//! Keyframes are excluded from both the baseline and the detection (the
//! periodic keyframe requests would otherwise trigger it).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::streaming::video::metrics::METRICS;

/// Set by the pause menu; consumed by the RTC worker's `poll_press`.
pub(crate) static REQUESTED: AtomicBool = AtomicBool::new(false);
/// 0.5.15: true only while a test runs (plus its baseline warm-up). Both
/// hooks return on a single relaxed load otherwise -- no mutex, no per-AU
/// bookkeeping during normal play.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// 0.5.15 (hidden setting `probe_button`, set at stream start): 0 = Xbox
/// button (guide, composited by the console system layer -- blind to the
/// game's own render queue), 1 = Menu button (the game draws its pause menu,
/// so the round trip includes the game's render pipeline). Run the Menu
/// variant in-game, ideally where the pause menu covers most of the screen.
pub(crate) static BUTTON: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

const PRESSES: usize = 6;
const START_DELAY: Duration = Duration::from_millis(1500);
const SPACING: Duration = Duration::from_secs(3);
const TIMEOUT: Duration = Duration::from_millis(1500);
/// Baseline window (non-IDR AUs).
const BASELINE_AUS: usize = 60;
/// A reaction AU must be >= FACTOR x median and >= median + MIN_EXTRA bytes.
const FACTOR: usize = 3;
const MIN_EXTRA: usize = 3000;

struct Probe {
    running: bool,
    presses_sent: usize,
    next_press_at: Option<Instant>,
    armed_at: Option<Instant>,
    sizes: VecDeque<usize>,
    samples: Vec<Option<u64>>,
}

static PROBE: Mutex<Probe> = Mutex::new(Probe {
    running: false,
    presses_sent: 0,
    next_press_at: None,
    armed_at: None,
    sizes: VecDeque::new(),
    samples: Vec::new(),
});

fn median(sizes: &VecDeque<usize>) -> Option<usize> {
    if sizes.len() < 10 {
        return None;
    }
    let mut v: Vec<usize> = sizes.iter().copied().collect();
    v.sort_unstable();
    Some(v[v.len() / 2])
}

/// Called by the RTC worker every pump iteration. Returns true when an Xbox
/// button press must be sent now; the press instant is recorded here.
pub(crate) fn poll_press(now: Instant) -> bool {
    if !ACTIVE.load(Ordering::Relaxed) && !REQUESTED.load(Ordering::Relaxed) {
        return false;
    }
    let Ok(mut p) = PROBE.lock() else { return false };
    if REQUESTED.swap(false, Ordering::Relaxed) && !p.running {
        ACTIVE.store(true, Ordering::Relaxed);
        p.sizes.clear();
        p.running = true;
        p.presses_sent = 0;
        p.samples.clear();
        p.armed_at = None;
        p.next_press_at = Some(now + START_DELAY);
        eprintln!("latency probe: started (button {})", BUTTON.load(Ordering::Relaxed));
    }
    if !p.running {
        return false;
    }
    // A press that saw no reaction within TIMEOUT is a miss.
    if let Some(at) = p.armed_at
        && now.duration_since(at) >= TIMEOUT
    {
        p.armed_at = None;
        p.samples.push(None);
        eprintln!("latency probe: press {} no reaction", p.samples.len());
    }
    if p.armed_at.is_some() {
        return false;
    }
    if p.presses_sent >= PRESSES {
        finish(&mut p);
        return false;
    }
    if p.next_press_at.is_some_and(|at| now >= at) {
        p.presses_sent += 1;
        p.armed_at = Some(now);
        p.next_press_at = Some(now + SPACING);
        return true;
    }
    false
}

/// Called for every access unit handed to the decoder.
pub(crate) fn note_au(bytes: usize, is_idr: bool, now: Instant) {
    if is_idr || !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let Ok(mut p) = PROBE.lock() else { return };
    if let Some(at) = p.armed_at
        && let Some(med) = median(&p.sizes)
        && bytes >= med.saturating_mul(FACTOR)
        && bytes >= med + MIN_EXTRA
    {
        let ms = now.duration_since(at).as_millis() as u64;
        p.armed_at = None;
        p.samples.push(Some(ms));
        METRICS.probe_ms.store(ms, Ordering::Relaxed);
        eprintln!("latency probe: press {} -> {ms} ms ({bytes} B, median {med} B)", p.samples.len());
        return;
    }
    // Baseline only from frames outside a reaction window.
    if p.armed_at.is_none() {
        p.sizes.push_back(bytes);
        if p.sizes.len() > BASELINE_AUS {
            p.sizes.pop_front();
        }
    }
}

fn finish(p: &mut Probe) {
    p.running = false;
    ACTIVE.store(false, Ordering::Relaxed);
    p.next_press_at = None;
    let mut hits: Vec<u64> = p.samples.iter().flatten().copied().collect();
    hits.sort_unstable();
    let summary = if hits.is_empty() {
        "no reactions detected".to_owned()
    } else {
        format!(
            "median {} ms, min {} ms, max {} ms, hits {}/{}",
            hits[hits.len() / 2],
            hits[0],
            hits[hits.len() - 1],
            hits.len(),
            p.samples.len()
        )
    };
    let samples: Vec<String> = p
        .samples
        .iter()
        .map(|s| s.map_or("miss".to_owned(), |ms| ms.to_string()))
        .collect();
    let button = if BUTTON.load(Ordering::Relaxed) == 1 { "menu" } else { "guide" };
    let line = format!(
        "{} v{} {button} press->AU-complete: {} [{}]\n",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        env!("CARGO_PKG_VERSION"),
        summary,
        samples.join(", ")
    );
    eprint!("latency probe: {line}");
    #[cfg(target_os = "vita")]
    {
        use std::io::Write;
        let _ = std::fs::create_dir_all("ux0:data/xcloud-rust");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open("ux0:data/xcloud-rust/latency-probe.txt")
        {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_reaction_and_ignores_idr() {
        let t0 = Instant::now();
        ACTIVE.store(true, Ordering::Relaxed);
        {
            let mut p = PROBE.lock().unwrap();
            p.sizes = (0..30).map(|_| 400).collect();
            p.running = true;
            p.presses_sent = 1;
            p.samples.clear();
            p.armed_at = Some(t0);
        }
        // A large IDR right after the press must not count.
        note_au(40_000, true, t0 + Duration::from_millis(20));
        assert!(PROBE.lock().unwrap().armed_at.is_some());
        // Small P-frame: no reaction yet.
        note_au(500, false, t0 + Duration::from_millis(30));
        assert!(PROBE.lock().unwrap().armed_at.is_some());
        // Guide frame: 9 KB against a 400 B median.
        note_au(9_000, false, t0 + Duration::from_millis(85));
        let p = PROBE.lock().unwrap();
        assert!(p.armed_at.is_none());
        assert_eq!(p.samples.last().copied().flatten(), Some(85));
    }
}
