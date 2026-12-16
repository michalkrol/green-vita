//! 0.5.47: the stats HUD drawn by the decoder into the frame it presents.
//!
//! Before 0.5.47 any HUD switched the stream to the UI-presented (SDL) path,
//! because only the UI could draw text over the video. That path samples the
//! newest frame once per vblank, so when the console's frame clock lined up
//! with the Vita's vblank two frames often landed in one refresh and one was
//! never shown: the HUD reported 43-52 fps while 60 were decoded, and it
//! measured a different path than normal play.
//!
//! Now a low-priority worker thread (`shell::hud`) lays the HUD text out and
//! rasterizes it ONCE per change (about once per second) into a list of pixel
//! runs; the decoder copies those runs into each frame right AFTER it puts the
//! frame on screen, so the picture never waits for the HUD
//! (`hud_blit_max_us` in the CSV is the copy).
//!
//! The framebuffer is write-only from here (reading CDRAM back from the CPU is
//! slow), so there is no translucent panel: text is drawn with a 1 px black
//! outline instead, which keeps it readable over any picture and keeps the
//! per-frame cost proportional to the glyph pixels only.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use ab_glyph::{Font, FontArc, PxScale, ScaleFont};

/// Opaque black in the framebuffer's RGBA8888 (memory bytes R,G,B,A).
const BLACK: u32 = 0xFF00_0000;
/// Coverage (0-255) from which a pixel counts as text.
const TEXT_MIN_COVERAGE: u8 = 13;
/// Coverage from which a pixel's neighbours get the black outline.
const OUTLINE_SOURCE_COVERAGE: u8 = 77;

/// One piece of HUD text, in framebuffer pixels.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OverlayText {
    /// Left edge, or the right edge when `align_right`.
    pub x: f32,
    /// Top of the text row (egui `*_TOP` alignment).
    pub y: f32,
    /// Font height in pixels (egui: points x pixels-per-point).
    pub size_px: f32,
    pub align_right: bool,
    /// RGBA8888 as a little-endian u32 (0xAABBGGRR).
    pub color: u32,
    pub text: String,
}

/// Pack an sRGB colour for the framebuffer (opaque).
pub(crate) fn rgb(r: u8, g: u8, b: u8) -> u32 {
    BLACK | (b as u32) << 16 | (g as u32) << 8 | r as u32
}

#[derive(Clone, Copy, Debug)]
struct Run {
    x: u16,
    y: u16,
    /// Index of the run's first pixel in `OverlayImage::pixels`.
    start: u32,
    len: u16,
}

/// A rasterized HUD: horizontal runs of opaque pixels to copy into a frame.
#[derive(Debug, Default)]
pub(crate) struct OverlayImage {
    runs: Vec<Run>,
    pixels: Vec<u32>,
}

impl OverlayImage {
    pub(crate) fn pixel_count(&self) -> usize {
        self.pixels.len()
    }

    /// Copy the HUD into a framebuffer.
    ///
    /// # Safety
    /// `base` must point to a writable RGBA8888 buffer of at least
    /// `pitch_bytes * height` bytes that nothing else writes concurrently.
    pub(crate) unsafe fn blit(&self, base: usize, pitch_bytes: u32, width: u32, height: u32) {
        let stride = (pitch_bytes / 4) as usize;
        let base = base as *mut u32;
        for run in &self.runs {
            let (x, y, len) = (run.x as usize, run.y as usize, run.len as usize);
            if y >= height as usize || x + len > width as usize || x + len > stride {
                continue;
            }
            // SAFETY: bounds checked above against the caller's buffer
            // geometry; `start + len` is within `pixels` by construction.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    self.pixels.as_ptr().add(run.start as usize),
                    base.add(y * stride + x),
                    len,
                );
            }
        }
    }
}

/// The HUD the decoder should draw, or `None` for no HUD. Swapped by the UI
/// thread; the decoder takes a clone of the `Arc` per frame.
static CURRENT: Mutex<Option<Arc<OverlayImage>>> = Mutex::new(None);

pub(crate) fn publish(image: Option<Arc<OverlayImage>>) {
    if let Ok(mut current) = CURRENT.lock() {
        *current = image;
    }
}

pub(crate) fn current() -> Option<Arc<OverlayImage>> {
    CURRENT.lock().ok()?.clone()
}

/// egui's built-in monospace font (Hack), the same one the egui HUD uses.
static FONT: LazyLock<Option<FontArc>> = LazyLock::new(|| {
    let definitions = egui::FontDefinitions::default();
    let data = definitions.font_data.get("Hack")?;
    FontArc::try_from_vec(data.font.to_vec()).ok()
});

/// Width of one monospace character at `size_px` (0 if the font is missing).
pub(crate) fn mono_advance(size_px: f32) -> f32 {
    FONT.as_ref()
        .map(|font| {
            let scaled = font.as_scaled(PxScale::from(size_px.round()));
            scaled.h_advance(font.glyph_id('0'))
        })
        .unwrap_or(0.0)
}

struct GlyphBitmap {
    /// Offset of the bitmap's top-left from the pen position on the baseline.
    left: i32,
    top: i32,
    width: usize,
    height: usize,
    coverage: Vec<u8>,
}

/// Rasterized glyphs, kept by the UI thread across rebuilds so a rebuild
/// only composes cached bitmaps (rasterizing ~400 glyphs every second would
/// stall the input loop).
#[derive(Default)]
pub(crate) struct GlyphCache {
    glyphs: HashMap<(char, u32), Option<GlyphBitmap>>,
}

impl GlyphCache {
    fn glyph(&mut self, font: &FontArc, ch: char, size_px: u32) -> Option<&GlyphBitmap> {
        self.glyphs
            .entry((ch, size_px))
            .or_insert_with(|| {
                let glyph = font
                    .glyph_id(ch)
                    .with_scale_and_position(PxScale::from(size_px as f32), ab_glyph::point(0.0, 0.0));
                let outlined = font.outline_glyph(glyph)?;
                let bounds = outlined.px_bounds();
                let width = bounds.width().max(0.0) as usize;
                let height = bounds.height().max(0.0) as usize;
                let mut coverage = vec![0u8; width * height];
                outlined.draw(|x, y, c| {
                    let (x, y) = (x as usize, y as usize);
                    if x < width && y < height {
                        coverage[y * width + x] = (c.clamp(0.0, 1.0) * 255.0) as u8;
                    }
                });
                Some(GlyphBitmap {
                    left: bounds.min.x as i32,
                    top: bounds.min.y as i32,
                    width,
                    height,
                    coverage,
                })
            })
            .as_ref()
    }
}

/// Lay the texts out and turn them into pixel runs, clipped to
/// `screen_w` x `screen_h`.
pub(crate) fn rasterize(
    texts: &[OverlayText],
    cache: &mut GlyphCache,
    screen_w: u32,
    screen_h: u32,
) -> OverlayImage {
    let Some(font) = FONT.as_ref() else {
        return OverlayImage::default();
    };
    let (screen_w, screen_h) = (screen_w as i32, screen_h as i32);

    // Pass 1: place every glyph (pen x, baseline y) and find the bounds.
    struct Placed {
        ch: char,
        size: u32,
        pen_x: i32,
        baseline: i32,
        color: u32,
    }
    let mut placed = Vec::new();
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    for text in texts {
        let size = text.size_px.round().max(1.0) as u32;
        let scaled = font.as_scaled(PxScale::from(size as f32));
        let advance = scaled.h_advance(font.glyph_id('0'));
        let width = advance * text.text.chars().count() as f32;
        let left = if text.align_right { text.x - width } else { text.x };
        let baseline = (text.y + scaled.ascent()).round() as i32;
        for (i, ch) in text.text.chars().enumerate() {
            if ch == ' ' {
                continue;
            }
            let pen_x = (left + advance * i as f32).round() as i32;
            let Some(glyph) = cache.glyph(font, ch, size) else {
                continue;
            };
            min_x = min_x.min(pen_x + glyph.left - 1);
            min_y = min_y.min(baseline + glyph.top - 1);
            max_x = max_x.max(pen_x + glyph.left + glyph.width as i32 + 1);
            max_y = max_y.max(baseline + glyph.top + glyph.height as i32 + 1);
            placed.push(Placed { ch, size, pen_x, baseline, color: text.color });
        }
    }
    let (min_x, min_y) = (min_x.max(0), min_y.max(0));
    let (max_x, max_y) = (max_x.min(screen_w), max_y.min(screen_h));
    if placed.is_empty() || min_x >= max_x || min_y >= max_y {
        return OverlayImage::default();
    }

    // Pass 2: coverage canvas over the bounds (strongest glyph wins a pixel).
    let (cw, ch_) = ((max_x - min_x) as usize, (max_y - min_y) as usize);
    let mut coverage = vec![0u8; cw * ch_];
    let mut colors = vec![0u32; cw * ch_];
    for p in &placed {
        let Some(glyph) = cache.glyph(font, p.ch, p.size) else {
            continue;
        };
        let gx = p.pen_x + glyph.left - min_x;
        let gy = p.baseline + glyph.top - min_y;
        for row in 0..glyph.height {
            let y = gy + row as i32;
            if y < 0 || y >= ch_ as i32 {
                continue;
            }
            for col in 0..glyph.width {
                let x = gx + col as i32;
                if x < 0 || x >= cw as i32 {
                    continue;
                }
                let c = glyph.coverage[row * glyph.width + col];
                let i = y as usize * cw + x as usize;
                if c > coverage[i] {
                    coverage[i] = c;
                    colors[i] = p.color;
                }
            }
        }
    }

    // Pass 3: final pixels -- text shaded towards black by coverage (the
    // outline is black, so this reads as antialiasing), a 1 px black outline
    // around solid text, untouched elsewhere; collected as runs.
    let outline_at = |x: usize, y: usize| -> bool {
        let (x0, x1) = (x.saturating_sub(1), (x + 1).min(cw - 1));
        let (y0, y1) = (y.saturating_sub(1), (y + 1).min(ch_ - 1));
        (y0..=y1).any(|ny| (x0..=x1).any(|nx| coverage[ny * cw + nx] >= OUTLINE_SOURCE_COVERAGE))
    };
    let mut image = OverlayImage::default();
    for y in 0..ch_ {
        let mut run: Option<Run> = None;
        for x in 0..cw {
            let i = y * cw + x;
            let pixel = if coverage[i] >= TEXT_MIN_COVERAGE {
                Some(shade(colors[i], coverage[i]))
            } else if outline_at(x, y) {
                Some(BLACK)
            } else {
                None
            };
            match (pixel, run.as_mut()) {
                (Some(px), Some(r)) => {
                    image.pixels.push(px);
                    r.len += 1;
                }
                (Some(px), None) => {
                    run = Some(Run {
                        x: (min_x as usize + x) as u16,
                        y: (min_y as usize + y) as u16,
                        start: image.pixels.len() as u32,
                        len: 1,
                    });
                    image.pixels.push(px);
                }
                (None, Some(_)) => image.runs.extend(run.take()),
                (None, None) => {}
            }
        }
        image.runs.extend(run.take());
    }
    image
}

/// `color` scaled towards black by `coverage` (opaque). Half coverage and
/// up is full colour: small-size strokes are ~1 px wide and rarely cover a
/// pixel completely, so a linear ramp would draw the HUD dim grey.
fn shade(color: u32, coverage: u8) -> u32 {
    let k = (coverage as u32 * 2).min(255);
    let channel = |shift: u32| (((color >> shift) & 0xFF) * k / 255) << shift;
    BLACK | channel(16) | channel(8) | channel(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(x: f32, align_right: bool, s: &str) -> OverlayText {
        OverlayText { x, y: 10.0, size_px: 13.0, align_right, color: rgb(255, 255, 255), text: s.into() }
    }

    fn render(texts: &[OverlayText], w: u32, h: u32) -> Vec<u32> {
        let image = rasterize(texts, &mut GlyphCache::default(), w, h);
        let mut fb = vec![0u32; (w * h) as usize];
        unsafe { image.blit(fb.as_mut_ptr() as usize, w * 4, w, h) };
        fb
    }

    #[test]
    fn draws_white_text_with_a_black_outline() {
        let fb = render(&[text(8.0, false, "fps: 60.0")], 200, 40);
        assert!(fb.iter().any(|&p| p == rgb(255, 255, 255)), "solid text pixels");
        assert!(fb.iter().any(|&p| p == BLACK), "outline pixels");
        // Nothing outside the text's rows, nothing left of x = 7 (outline).
        for y in 0..40 {
            for x in 0..200 {
                let p = fb[y * 200 + x];
                if p != 0 {
                    assert!(x >= 7 && (8..32).contains(&y), "stray pixel at {x},{y}");
                }
            }
        }
    }

    #[test]
    fn right_aligned_text_ends_at_x() {
        let fb = render(&[text(150.0, true, "123")], 200, 40);
        let rightmost = (0..200)
            .rev()
            .find(|&x| (0..40).any(|y| fb[y * 200 + x] != 0))
            .expect("some pixels");
        // Glyph ink plus the 1 px outline stays at the right edge.
        assert!((140..=152).contains(&rightmost), "rightmost {rightmost}");
    }

    #[test]
    fn clips_to_the_screen_and_blit_respects_the_buffer() {
        let image = rasterize(&[text(190.0, false, "WWWWWW")], &mut GlyphCache::default(), 200, 40);
        let mut fb = vec![0u32; 200 * 40];
        unsafe { image.blit(fb.as_mut_ptr() as usize, 200 * 4, 200, 40) };
        assert!(image.pixel_count() > 0);
        // A smaller buffer than the overlay was built for: runs past it are skipped.
        let mut small = vec![0u32; 100 * 20];
        unsafe { image.blit(small.as_mut_ptr() as usize, 100 * 4, 100, 20) };
        assert!(small.iter().all(|&p| p == 0));
    }

    #[test]
    fn spaces_and_empty_input_draw_nothing() {
        assert_eq!(rasterize(&[], &mut GlyphCache::default(), 960, 544).pixel_count(), 0);
        assert_eq!(rasterize(&[text(8.0, false, "   ")], &mut GlyphCache::default(), 960, 544).pixel_count(), 0);
    }

    #[test]
    fn monospace_advance_is_positive() {
        assert!(mono_advance(13.0) > 5.0);
    }
}
