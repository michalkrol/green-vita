//! 0.5.47: keeps the decoder-drawn stats HUD (`streaming::video::hud_overlay`)
//! in step with the settings and the stream status.
//!
//! Rule (user, 2026-12-16): the stats may be late, the stream may not. So the
//! UI loop -- which also samples the controller every 1 ms -- only copies the
//! status line (a few microseconds, at most every 250 ms) and hands it to a
//! worker thread. The worker lays the HUD out and rasterizes it (1.4-2.2 ms
//! measured on device) pinned to the UI core at a lower priority than the UI
//! thread, so a controller poll always preempts it; it never touches the
//! decoder's or the network threads' cores.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use crate::App;
use crate::settings::StreamDebugMode;
use crate::streaming::video::hud_overlay::{self, GlyphCache, OverlayText};
use crate::streaming::video::{HW_OUTPUT_HEIGHT, HW_OUTPUT_WIDTH};

/// The status line changes about once a second; checking 4x a second keeps
/// the HUD current without touching it on every vblank.
const REFRESH: Duration = Duration::from_millis(250);

enum HudRequest {
    Show { status: String, mode: StreamDebugMode, ppp: f32 },
    Clear,
}

#[derive(Default)]
pub(super) struct HudDriver {
    worker: Option<Sender<HudRequest>>,
    last_status: String,
    last_mode: Option<StreamDebugMode>,
    last_check: Option<Instant>,
    showing: bool,
}

impl HudDriver {
    /// `decoder_draws`: the decoder presents this stream's frames itself and
    /// an overlay is on, so the HUD must come from the decoder (the UI path
    /// draws its own egui HUD).
    pub(super) fn update(&mut self, app: &App, decoder_draws: bool, ppp: f32) {
        if !decoder_draws {
            if self.showing {
                self.send(HudRequest::Clear);
                self.showing = false;
                self.last_status.clear();
                self.last_mode = None;
            }
            return;
        }
        if self.showing && self.last_check.is_some_and(|t| t.elapsed() < REFRESH) {
            return;
        }
        self.last_check = Some(Instant::now());
        let status = app.state.streaming().map(|s| s.status.as_str()).unwrap_or("");
        let mode = app.settings.stream_debug_mode;
        if self.showing && self.last_mode == Some(mode) && self.last_status == status {
            return;
        }
        self.last_status.clear();
        self.last_status.push_str(status);
        self.last_mode = Some(mode);
        self.showing = true;
        self.send(HudRequest::Show { status: status.to_owned(), mode, ppp });
    }

    fn send(&mut self, request: HudRequest) {
        if self.worker.is_none() {
            self.worker = spawn_worker();
        }
        let failed = self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.send(request).is_err());
        if failed {
            // Worker gone: no decoder HUD rather than a stale one.
            self.worker = None;
            hud_overlay::publish(None);
        }
    }
}

fn spawn_worker() -> Option<Sender<HudRequest>> {
    let (tx, rx) = std::sync::mpsc::channel();
    #[cfg(target_os = "vita")]
    let ui_priority = unsafe { vitasdk_sys::sceKernelGetThreadCurrentPriority() };
    #[cfg(not(target_os = "vita"))]
    let ui_priority = 0;
    let spawned = std::thread::Builder::new()
        .name("hud-raster".into())
        .spawn(move || {
            demote_worker_thread(ui_priority);
            run_worker(rx);
        });
    match spawned {
        Ok(_) => Some(tx),
        Err(error) => {
            eprintln!("hud: worker spawn failed: {error}");
            None
        }
    }
}

/// Pin to the UI core (CPU 0) below the UI thread's priority: the HUD may
/// wait, the controller poll and the decoder/network cores may not.
#[cfg(target_os = "vita")]
fn demote_worker_thread(ui_priority: i32) {
    // Vita user threads: 64 (highest) .. 191 (lowest); larger = lower.
    const LOWEST_USER_PRIORITY: i32 = 191;
    let mask = vitasdk_sys::SCE_KERNEL_CPU_MASK_USER_0;
    let pinned = unsafe {
        vitasdk_sys::sceKernelChangeThreadCpuAffinityMask(
            vitasdk_sys::SCE_KERNEL_THREAD_ID_SELF as _,
            mask as _,
        )
    };
    crate::shell::power::note_thread_pin("hud-raster", mask, pinned, false);
    let priority = if (64..LOWEST_USER_PRIORITY).contains(&ui_priority) {
        (ui_priority + 16).min(LOWEST_USER_PRIORITY)
    } else {
        LOWEST_USER_PRIORITY
    };
    let result = unsafe {
        vitasdk_sys::sceKernelChangeThreadPriority(
            vitasdk_sys::SCE_KERNEL_THREAD_ID_SELF as _,
            priority,
        )
    };
    if result < 0 {
        eprintln!("hud: priority {priority} (ui {ui_priority}) failed: {result:#x}");
    }
}

#[cfg(not(target_os = "vita"))]
fn demote_worker_thread(_ui_priority: i32) {}

fn run_worker(rx: Receiver<HudRequest>) {
    let mut cache = GlyphCache::default();
    let mut last_texts: Option<Vec<OverlayText>> = None;
    while let Ok(mut request) = rx.recv() {
        // Coalesce: only the newest request matters (and a Clear queued
        // behind a Show must win).
        while let Ok(newer) = rx.try_recv() {
            request = newer;
        }
        match request {
            HudRequest::Clear => {
                hud_overlay::publish(None);
                last_texts = None;
            }
            HudRequest::Show { status, mode, ppp } => {
                let started = Instant::now();
                let texts = crate::app::ui::screens::streaming::hud_overlay_texts(&status, mode, ppp);
                if last_texts.as_ref() == Some(&texts) {
                    continue;
                }
                let image =
                    hud_overlay::rasterize(&texts, &mut cache, HW_OUTPUT_WIDTH, HW_OUTPUT_HEIGHT);
                hud_overlay::publish((image.pixel_count() > 0).then(|| Arc::new(image)));
                crate::streaming::video::metrics::METRICS
                    .hud_build_max_us
                    .fetch_max(started.elapsed().as_micros() as u64, Ordering::Relaxed);
                last_texts = Some(texts);
            }
        }
    }
}
