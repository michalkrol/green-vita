//! 0.5.47: keeps the decoder-drawn stats HUD (`streaming::video::hud_overlay`)
//! in step with the settings and the stream status, from the UI loop.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::App;
use crate::streaming::video::hud_overlay::{self, GlyphCache, OverlayText};
use crate::streaming::video::{HW_OUTPUT_HEIGHT, HW_OUTPUT_WIDTH};

/// The status line changes about once a second; checking 4x a second keeps
/// the HUD current without laying it out on every vblank.
const REFRESH: Duration = Duration::from_millis(250);

#[derive(Default)]
pub(super) struct HudDriver {
    cache: GlyphCache,
    last_texts: Vec<OverlayText>,
    last_check: Option<Instant>,
    published: bool,
}

impl HudDriver {
    /// `decoder_draws`: the decoder presents this stream's frames itself and
    /// an overlay is on, so the HUD must come from the decoder (the UI path
    /// draws its own egui HUD).
    pub(super) fn update(&mut self, app: &App, decoder_draws: bool, ppp: f32) {
        if !decoder_draws {
            if self.published {
                hud_overlay::publish(None);
                self.published = false;
                self.last_texts.clear();
            }
            return;
        }
        if self.published && self.last_check.is_some_and(|t| t.elapsed() < REFRESH) {
            return;
        }
        self.last_check = Some(Instant::now());
        let texts = crate::app::ui::screens::streaming::hud_overlay_texts(app, ppp);
        if self.published && texts == self.last_texts {
            return;
        }
        let started = Instant::now();
        let image = hud_overlay::rasterize(&texts, &mut self.cache, HW_OUTPUT_WIDTH, HW_OUTPUT_HEIGHT);
        hud_overlay::publish((image.pixel_count() > 0).then(|| Arc::new(image)));
        crate::streaming::video::metrics::METRICS
            .hud_build_max_us
            .fetch_max(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        self.published = true;
        self.last_texts = texts;
    }
}
