use crate::App;
use crate::app::ui::theme::Theme;
use crate::app::ui::widgets::menu_combo_args;
use crate::i18n::I18n;
use crate::settings::StreamDebugMode;
use egui::FontId;

/// Extract a value after `key` in the status string (e.g. `srcfps:60` → "60").
fn extract_field(status: &str, key: &str) -> String {
    if let Some(pos) = status.find(key) {
        let start = pos + key.len();
        let mut val = String::new();
        for ch in status[start..].chars() {
            if ch.is_ascii_alphanumeric() || ch == '/' || ch == '.' || ch == '%' {
                val.push(ch);
            } else {
                break;
            }
        }
        val
    } else {
        String::new()
    }
}

/// Full overlay layout in points, shared by the egui overlay (`show`) and the
/// decoder-drawn one (`hud_overlay_texts`) so the two cannot drift apart.
const FULL_HUD_ROW_HEIGHT: f32 = 13.0;
const FULL_HUD_LABEL_WIDTH: usize = 16;
const FULL_HUD_PAD: f32 = 8.0;
const FULL_HUD_GAP: f32 = 12.0;
const FULL_HUD_COLUMN_GAP: f32 = 32.0;

/// Build cached debug rows (rebuild ≤ every 250 ms to avoid per-frame overhead).
/// The matrix is recomputed no more than once per 250 ms window.
/// Each row is a fixed-width cell: padded label + right-aligned value, so when a value's
/// width changes only that cell's interior shifts and nothing layout-shifts.
fn build_debug_rows(status: &str) -> Vec<String> {
    // 0.5.47: a plain mutex cache. The old AtomicPtr cache leaked a boxed
    // copy of the rows on every rebuild (4 per second with the overlay on).
    static CACHE: std::sync::Mutex<Option<(std::time::Instant, Vec<String>)>> =
        std::sync::Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((built_at, rows)) = cache.as_ref()
        && built_at.elapsed() <= std::time::Duration::from_millis(250)
    {
        return rows.clone();
    }
    let f = |key: &str| extract_field(status, key);
    let dp = f("d/p:");
    let da = f("d/a:");
    let repl = f("repl:");
    let skip = f("skip:");
    let hwb = f("hwb:");
    let lag = f("lag:");
    let bw = f("bw:");
    let lagmax = f("lagMax:");
    let cta = f("cta:");
    let cta_max = f("ctaMax:");
    let q = f(" q:");
    let aq = f(" aq:");
    let age_max = f("ageMax:");
    let pick_max = f("pickMax:");
    let gaps = f("gaps:");
    let rs = f("rs:");
    let tw_s = f("tw:");
    let dec_lag = f("dl:");
    let pick = f("pick:");
    let enc = f("enc:");
    let err = f("err:");
    let cs = f("cs:");
    let rxd = f("rxd:");
    let rcpu = f("rcpu:");
    let ui = f("ui:");
    let uw = f("uw:");
    let kf = f("kf:");
    let idr = f("idr:");
    let scr = f("scr:");

    const LABEL_WIDTH: usize = FULL_HUD_LABEL_WIDTH;
    const VALUE_WIDTH: usize = 8;

    let res = if enc.is_empty() { "?".to_string() } else { enc };
    let err_val = if err.is_empty() { "0".to_string() } else { err };
    let color_val = if cs.is_empty() { "BT.709".to_string() } else { cs };

    let new_rows: Vec<String> = vec![
        format!("{:<LABEL_WIDTH$}{:>VALUE_WIDTH$}", format!("Dec/Pres:{}", dp), format!("Dec/Pip:{}ms", da)),
        format!("{:<LABEL_WIDTH$}{:>VALUE_WIDTH$}", format!("Repl:{}", repl), format!("Skip:{}", skip)),
        format!("{:<LABEL_WIDTH$}{:>VALUE_WIDTH$}", format!("HWbuf:{}", hwb), format!("Lag:{}ms", lag)),
        format!("{:<LABEL_WIDTH$}{:>VALUE_WIDTH$}", format!("BW:{}kbps", bw), format!("LagMx:{}ms", lagmax)),
        format!("{:<LABEL_WIDTH$}{:>VALUE_WIDTH$}", format!("CTA:{}ms", cta), format!("CTAMx:{}ms", cta_max)),
        format!("{:<LABEL_WIDTH$}{:>VALUE_WIDTH$}", format!("Q:{}us", q), format!("AQ:{}ms", aq)),
        format!("{:<LABEL_WIDTH$}{:>VALUE_WIDTH$}", format!("AgeMx:{}us", age_max), format!("DecLag:{}", dec_lag)),
        format!("{:<LABEL_WIDTH$}{:>VALUE_WIDTH$}", format!("Resync:{}", rs), format!("Gaps:{}", gaps)),
        format!("{:<LABEL_WIDTH$}{:>VALUE_WIDTH$}", format!("TWCC:{}", tw_s), format!("RxCPU:{}ms", rcpu)),
        format!("{:<LABEL_WIDTH$}{:>VALUE_WIDTH$}", format!("Pick:{}us", pick), format!("PickMx:{}us", pick_max)),
        format!("{:<LABEL_WIDTH$}{:>VALUE_WIDTH$}", "Decoder:avcdec", format!("Res:{}", res)),
        format!("{:<LABEL_WIDTH$}{:>VALUE_WIDTH$}", format!("Color:{}", color_val), format!("Err:{}", err_val)),
        format!("{:<LABEL_WIDTH$}{:>VALUE_WIDTH$}", format!("UIloop:{}ms", ui), format!("UIwork:{}ms", uw)),
        format!("{:<LABEL_WIDTH$}{:>VALUE_WIDTH$}", format!("KfReq:{}", kf), format!("IDR:{}KB", idr)),
        format!("{:<LABEL_WIDTH$}{:>VALUE_WIDTH$}", format!("RxdMax:{}", rxd), format!("Scratch:{}", scr)),
    ];

    *cache = Some((std::time::Instant::now(), new_rows.clone()));
    new_rows
}

/// 0.5.47: the stats HUD as texts in framebuffer pixels, for the decoder to
/// draw into each frame (`streaming::video::hud_overlay`). Mirrors the egui
/// overlays below (same rows, fonts, positions in points x `ppp`), minus the
/// translucent panel: the decoder outlines the text instead. Empty when the
/// overlay is off or there is no status yet. Pure (no `App`): it runs on the
/// HUD worker thread, off the input loop.
pub(crate) fn hud_overlay_texts(
    status: &str,
    mode: StreamDebugMode,
    ppp: f32,
) -> Vec<crate::streaming::video::hud_overlay::OverlayText> {
    use crate::streaming::video::hud_overlay::{OverlayText, mono_advance, rgb};
    if status.is_empty() {
        return Vec::new();
    }
    match mode {
        StreamDebugMode::Off => Vec::new(),
        StreamDebugMode::Minimal => {
            let bandwidth_kbps = crate::streaming::video::metrics::METRICS
                .video_bandwidth_kbps
                .load(std::sync::atomic::Ordering::Relaxed);
            let fps = extract_field(status, "d/p:")
                .split('/')
                .nth(1)
                .and_then(|p| p.trim().parse::<f64>().ok())
                .unwrap_or(0.0);
            let size_px = 14.0 * ppp;
            let line = |y_pt: f32, text: String| OverlayText {
                x: 8.0 * ppp,
                y: y_pt * ppp,
                size_px,
                align_right: false,
                color: rgb(255, 255, 255),
                text,
            };
            vec![
                line(8.0, format!("bw: {:.2} Mbps", bandwidth_kbps as f64 / 1000.0)),
                line(26.0, format!("fps: {fps:.1}")),
            ]
        }
        StreamDebugMode::Full => {
            const ROW_HEIGHT: f32 = FULL_HUD_ROW_HEIGHT;
            const LABEL_WIDTH: usize = FULL_HUD_LABEL_WIDTH;
            const PAD: f32 = FULL_HUD_PAD;
            const GAP: f32 = FULL_HUD_GAP;
            const COLUMN_GAP: f32 = FULL_HUD_COLUMN_GAP;
            let rows = build_debug_rows(status);
            let n = rows.len();
            let two_columns = n > 10;
            let n_left = if two_columns { n.div_ceil(2) } else { n };
            let size_px = 10.0 * ppp;
            let advance = mono_advance(size_px);
            let split = |row: &str| -> (String, String) {
                let cut = row
                    .char_indices()
                    .nth(LABEL_WIDTH)
                    .map(|(i, _)| i)
                    .unwrap_or(row.len());
                (row[..cut].to_owned(), row[cut..].to_owned())
            };
            let cells: Vec<(String, String)> = rows.iter().map(|r| split(r)).collect();
            let max_label_w =
                cells.iter().map(|(l, _)| l.chars().count()).max().unwrap_or(0) as f32 * advance;
            let max_value_w =
                cells.iter().map(|(_, v)| v.chars().count()).max().unwrap_or(0) as f32 * advance;
            let (pad, gap) = (PAD * ppp, GAP * ppp);
            let x2 = pad + max_label_w + gap + max_value_w + COLUMN_GAP * ppp;
            let theme = Theme::dark();
            let color = rgb(
                (theme.text.r() as f32 * 0.85) as u8,
                (theme.text.g() as f32 * 0.85) as u8,
                (theme.text.b() as f32 * 0.85) as u8,
            );
            let mut texts = Vec::with_capacity(n * 2);
            for (i, (label, value)) in cells.into_iter().enumerate() {
                let right = two_columns && i >= n_left;
                let row_in_col = if right { i - n_left } else { i };
                let y = (8.0 + row_in_col as f32 * ROW_HEIGHT) * ppp;
                let label_x = if right { x2 } else { pad };
                let value_x = label_x + max_label_w + gap + max_value_w;
                texts.push(OverlayText { x: label_x, y, size_px, align_right: false, color, text: label });
                texts.push(OverlayText { x: value_x, y, size_px, align_right: true, color, text: value });
            }
            texts
        }
    }
}

/// Fullscreen video view with debug overlays.
pub(crate) fn show(
    ctx: &egui::Context,
    app: &App,
    ps_hold: Option<crate::ps_button::PsHold>,
) {
    const HINT_VISIBLE: std::time::Duration = std::time::Duration::from_secs(2);
    const HINT_FADE: std::time::Duration = std::time::Duration::from_secs(1);

    let theme = Theme::dark();
    let i18n = I18n::new(app.settings.locale);
    let streaming = match &app.state {
        crate::AppState::Streaming(streaming) => streaming,
        _ => return,
    };
    let mut frame = egui::Frame::central_panel(&ctx.style());
    frame.fill = egui::Color32::TRANSPARENT;
    egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
        let elapsed = streaming.hint_started_at.elapsed();
        let alpha = if elapsed < HINT_VISIBLE {
            1.0
        } else if elapsed < HINT_VISIBLE + HINT_FADE {
            1.0 - (elapsed - HINT_VISIBLE).as_secs_f32() / HINT_FADE.as_secs_f32()
        } else {
            0.0
        };

        if alpha > 0.0 {
            ui.vertical_centered(|ui| {
                ui.add_space(16.0);
                ui.colored_label(
                    theme.text.gamma_multiply(alpha),
                    i18n.text_with(
                        "streaming-menu-combo",
                        menu_combo_args(app.settings.menu_combo()),
                    ),
                );
            });
        }

        // Latency test mode: blinking square + stopwatch on button press.
        // The square flips colour on every button-press edge and the readout shows
        // ms from that edge to this frame (client-side input -> present delay).
        if app.settings.latency_test_active() {
            let blink = crate::latency_test::BLINK.load(std::sync::atomic::Ordering::Relaxed);
            let age_ms = crate::latency_test::last_press_age_ms();

            egui::Area::new(egui::Id::new("latency_test_marker"))
                .order(egui::Order::Foreground)
                .anchor(egui::Align2::LEFT_TOP, egui::vec2(8.0, 8.0))
                .show(ctx, |ui| {
                    let painter = ui.painter();
                    let square = egui::Rect::from_min_size(
                        egui::pos2(0.0, 0.0),
                        egui::vec2(160.0, 160.0),
                    );
                    if blink {
                        painter.rect_filled(square, 0.0, egui::Color32::WHITE);
                        painter.rect_stroke(
                            square,
                            0.0,
                            egui::Stroke::new(2.0_f32, egui::Color32::BLACK),
                            egui::StrokeKind::Inside,
                        );
                    } else {
                        painter.rect_filled(square, 0.0, egui::Color32::BLACK);
                        painter.rect_stroke(
                            square,
                            0.0,
                            egui::Stroke::new(2.0_f32, egui::Color32::WHITE),
                            egui::StrokeKind::Inside,
                        );
                    }

                    let readout = match age_ms {
                        Some(ms) => format!("+{:.0} ms", ms),
                        None => "+--- ms".to_owned(),
                    };
                    let readout_rect = egui::Rect::from_min_size(
                        egui::pos2(168.0, 0.0),
                        egui::vec2(120.0, 40.0),
                    );
                    painter.rect_filled(readout_rect, 0.0, egui::Color32::from_black_alpha(200));
                    painter.text(
                        readout_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        readout,
                        FontId::monospace(16.0),
                        egui::Color32::from_rgb(144, 238, 144),
                    );

                    let _ = ui.allocate_space(egui::vec2(296.0, 160.0));
                });
        }

// Debug overlay modes: Full, Minimal (TOP-RIGHT), or Off.
match app.settings.stream_debug_mode {
    StreamDebugMode::Full if !streaming.status.is_empty() => {
        let rows = build_debug_rows(&streaming.status);

        if !rows.is_empty() {
            const ROW_HEIGHT: f32 = FULL_HUD_ROW_HEIGHT;
            const LABEL_WIDTH: usize = FULL_HUD_LABEL_WIDTH;
            const PAD: f32 = FULL_HUD_PAD;
            const GAP: f32 = FULL_HUD_GAP;
            const COLUMN_GAP: f32 = FULL_HUD_COLUMN_GAP;
            let n = rows.len();

            // Two-column layout when many rows (>10), otherwise single column
            let two_columns = n > 10;
            let n_left = if two_columns { (n + 1) / 2 } else { n };

            // 2026-11-01 fix: the panel is as tall as the TALLER column
            // (left), not all n rows stacked — right-column rows are
            // y-indexed within their own column (the old global-index
            // Y made the right column trail below the left = "broken
            // columns").
            let rows_tall = if two_columns { n_left } else { n };
            let panel_h = rows_tall as f32 * ROW_HEIGHT + 16.0;

            egui::Area::new(egui::Id::new("debug_overlay"))
                .order(egui::Order::Foreground)
                .anchor(egui::Align2::LEFT_TOP, egui::vec2(8.0, 8.0))
                .show(ctx, |ui| {
                    let painter = ui.painter();

                    // Measure real text widths across all rows (needs painter for font metrics)
                    let mut max_label_w = 0.0;
                    let mut max_value_w = 0.0;
                    for cell_text in &rows {
                        let label_part = &cell_text[..std::cmp::min(LABEL_WIDTH, cell_text.len())];
                        let value_part = if cell_text.len() > LABEL_WIDTH {
                            &cell_text[LABEL_WIDTH..]
                        } else {
                            ""
                        };
                        let g = painter.layout_no_wrap(label_part.to_owned(), FontId::monospace(10.0), theme.text.gamma_multiply(0.85));
                        let label_w = g.size().x;
                        let g2 = painter.layout_no_wrap(value_part.to_owned(), FontId::monospace(10.0), theme.text.gamma_multiply(0.85));
                        let value_w = g2.size().x;
                        if label_w > max_label_w { max_label_w = label_w; }
                        if value_w > max_value_w { max_value_w = value_w; }
                    }

                    let x2 = PAD + max_label_w + GAP + max_value_w + COLUMN_GAP;
                    let panel_w = if two_columns {
                        x2 + max_label_w + GAP + max_value_w + PAD
                    } else {
                        PAD + max_label_w + GAP + max_value_w + PAD
                    };

                    let rect = egui::Rect::from_min_size(
                        egui::pos2(0.0, 0.0),
                        egui::vec2(panel_w, panel_h),
                    );
                    painter.rect_filled(rect, 4.0, egui::Color32::from_black_alpha(200));

                    // Draw rows from build_debug_rows (measured-width columns)
                    for (i, cell_text) in rows.iter().enumerate() {
                        // Right-column rows are indexed within their own
                        // column so both columns start at the same top.
                        let row_in_col = if two_columns && i >= n_left {
                            i - n_left
                        } else {
                            i
                        };
                        let y = 8.0 + row_in_col as f32 * ROW_HEIGHT;

                        if two_columns && i >= n_left {
                            // Right column: split cell text into label and value
                            let label_part = &cell_text[..std::cmp::min(LABEL_WIDTH, cell_text.len())];
                            let value_part = if cell_text.len() > LABEL_WIDTH {
                                &cell_text[LABEL_WIDTH..]
                            } else {
                                ""
                            };
                            // Right label: LEFT-aligned at X2
                            painter.text(
                                egui::pos2(x2, y), egui::Align2::LEFT_TOP,
                                label_part,
                                FontId::monospace(10.0),
                                theme.text.gamma_multiply(0.85),
                            );
                            // Right value: RIGHT-aligned at X2 + max_label_w + GAP + max_value_w
                            let value_x = x2 + max_label_w + GAP + max_value_w;
                            painter.text(
                                egui::pos2(value_x, y), egui::Align2::RIGHT_TOP,
                                value_part,
                                FontId::monospace(10.0),
                                theme.text.gamma_multiply(0.85),
                            );
                            continue;
                        }

                        // Left column (or single column)
                        let label_part = &cell_text[..std::cmp::min(LABEL_WIDTH, cell_text.len())];
                        let value_part = if cell_text.len() > LABEL_WIDTH {
                            &cell_text[LABEL_WIDTH..]
                        } else {
                            ""
                        };

                        let x = PAD; // LEFT-aligned label at start of cell
                        painter.text(
                            egui::pos2(x, y), egui::Align2::LEFT_TOP,
                            label_part,
                            FontId::monospace(10.0),
                            theme.text.gamma_multiply(0.85),
                        );
                        // Value right-aligned at fixed right edge
                        let value_x = PAD + max_label_w + GAP + max_value_w;
                        painter.text(
                            egui::pos2(value_x, y), egui::Align2::RIGHT_TOP,
                            value_part,
                            FontId::monospace(10.0),
                            theme.text.gamma_multiply(0.85),
                        );
                    }
                });
        }
    }
    StreamDebugMode::Minimal if !streaming.status.is_empty() => {
        // Mini overlay: TOP-RIGHT corner, semi-transparent dark rect, white text.
        // Two lines: bw: {mbps:.2} Mbps and fps: {fps:.1}
        let bandwidth_kbps = crate::streaming::video::metrics::METRICS
            .video_bandwidth_kbps
            .load(std::sync::atomic::Ordering::Relaxed);
        let bandwidth_mbps = bandwidth_kbps as f64 / 1000.0;
        // Reuse the same FPS source the full overlay uses: the DISPLAYED
        // fps from the status "fps d/p" pair (decoded/presented) — TODO 6
        // requires displayed FPS, not the console's srcfps.
        let status = &streaming.status;
        let dp = extract_field(status, "d/p:");
        let fps = dp
            .split('/')
            .nth(1)
            .and_then(|p| p.trim().parse::<f64>().ok())
            .unwrap_or(0.0);

        egui::Area::new(egui::Id::new("minimal_debug_overlay"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::RIGHT_TOP, egui::vec2(8.0, 8.0))
            .show(ctx, |ui| {
                let painter = ui.painter();

                // Semi-transparent dark rect
                let rect = egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(200.0, 50.0),
                );
                painter.rect_filled(rect, 4.0, egui::Color32::from_black_alpha(128));

                // Bandwidth line
                let bw_text = format!("bw: {:.2} Mbps", bandwidth_mbps);
                let g = painter.layout_no_wrap(bw_text.clone(), FontId::monospace(14.0), egui::Color32::WHITE);
                painter.text(
                    egui::pos2(8.0 + g.size().x / 2.0, 8.0 + g.size().y / 2.0),
                    egui::Align2::CENTER_TOP,
                    bw_text,
                    FontId::monospace(14.0),
                    egui::Color32::WHITE,
                );

                // FPS line
                let fps_text = format!("fps: {:.1}", fps);
                let g2 = painter.layout_no_wrap(fps_text.clone(), FontId::monospace(14.0), egui::Color32::WHITE);
                painter.text(
                    egui::pos2(8.0 + g2.size().x / 2.0, 28.0 + g2.size().y / 2.0),
                    egui::Align2::CENTER_TOP,
                    fps_text,
                    FontId::monospace(14.0),
                    egui::Color32::WHITE,
                );
            });
    }
    _ => {}
}
    // PS button held (capture on, stream live): big centred banner with a
    // progress bar timed to the gesture (see `draw_ps_hold_overlay`).
    if let Some(hold) = ps_hold {
        draw_ps_hold_overlay(ctx, hold, &i18n);
    }
    });
}

/// Xbox brand green, for the half of the PS hold that goes to the Xbox.
const PS_HOLD_XBOX: egui::Color32 = egui::Color32::from_rgb(0x10, 0x7c, 0x10);
/// PlayStation blue, for the half that goes to the Vita.
const PS_HOLD_VITA: egui::Color32 = egui::Color32::from_rgb(0x00, 0x70, 0xd1);

/// Lay out `text` at `max_size`, shrunk to fit `max_width` (long locales).
fn fit_text(
    painter: &egui::Painter,
    text: String,
    max_size: f32,
    max_width: f32,
    color: egui::Color32,
) -> std::sync::Arc<egui::Galley> {
    let galley = painter.layout_no_wrap(text.clone(), FontId::proportional(max_size), color);
    if galley.size().x <= max_width {
        return galley;
    }
    let size = (max_size * max_width / galley.size().x).floor().max(10.0);
    painter.layout_no_wrap(text, FontId::proportional(size), color)
}

/// PS hold banner: it is on screen for under two seconds, so the action
/// that a release would trigger right now is drawn as large as fits, with a
/// bar underneath. The bar's first half (green) runs to the unlock, where it
/// turns PlayStation blue; its second half runs to the Vita Quick Menu.
fn draw_ps_hold_overlay(ctx: &egui::Context, hold: crate::ps_button::PsHold, i18n: &I18n) {
    use crate::ps_button::{PsHoldPhase, HOLD_BAR_CHECKPOINT};

    let screen = ctx.screen_rect();
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::new("ps_hold_overlay"),
    ));

    let vita_side = matches!(hold.phase, PsHoldPhase::VitaHome | PsHoldPhase::VitaQuickMenu);
    let accent = if vita_side { PS_HOLD_VITA } else { PS_HOLD_XBOX };
    let (caption, action, action_color) = match hold.phase {
        PsHoldPhase::XboxGuide => (
            Some(i18n.text("ps-hold-release-now")),
            i18n.text("ps-hold-xbox-guide"),
            egui::Color32::WHITE,
        ),
        PsHoldPhase::KeepHolding => (
            Some(i18n.text("ps-hold-keep-holding")),
            i18n.text("ps-hold-vita-home"),
            egui::Color32::from_gray(150),
        ),
        PsHoldPhase::VitaHome => (
            Some(i18n.text("ps-hold-release-now")),
            i18n.text("ps-hold-vita-home"),
            egui::Color32::WHITE,
        ),
        PsHoldPhase::VitaQuickMenu => (None, i18n.text("ps-hold-quick-menu"), egui::Color32::WHITE),
    };

    let band = egui::Rect::from_center_size(
        screen.center(),
        egui::vec2(screen.width() - 32.0, 236.0),
    );
    painter.rect_filled(band, 14.0, egui::Color32::from_black_alpha(215));
    painter.rect_stroke(
        band,
        14.0,
        egui::Stroke::new(4.0_f32, accent),
        egui::StrokeKind::Inside,
    );

    let inner_w = band.width() - 48.0;
    let mut y = band.top() + 18.0;
    if let Some(caption) = caption {
        let g = fit_text(&painter, caption, 26.0, inner_w, egui::Color32::from_gray(200));
        painter.galley(egui::pos2(screen.center().x - g.size().x / 2.0, y), g, egui::Color32::WHITE);
    }
    y += 32.0;

    // Action: as large as fits, drawn twice 1 pt apart for a heavier stroke.
    let g = fit_text(&painter, action, 72.0, inner_w, action_color);
    let action_h = g.size().y;
    let x = screen.center().x - g.size().x / 2.0;
    let action_y = y + (84.0 - action_h).max(0.0) / 2.0;
    painter.galley(egui::pos2(x + 1.0, action_y), g.clone(), action_color);
    painter.galley(egui::pos2(x, action_y), g, action_color);
    y += 92.0;

    // Bar with the Xbox→Vita checkpoint in the middle.
    let bar = egui::Rect::from_min_size(
        egui::pos2(band.left() + 24.0, y),
        egui::vec2(inner_w, 26.0),
    );
    painter.rect_filled(bar, 13.0, egui::Color32::from_gray(55));
    let fill_w = bar.width() * hold.bar_fraction();
    if fill_w > 0.5 {
        let fill = egui::Rect::from_min_size(bar.min, egui::vec2(fill_w, bar.height()));
        painter.rect_filled(fill, 13.0, accent);
    }
    let cx = bar.left() + bar.width() * HOLD_BAR_CHECKPOINT;
    painter.line_segment(
        [egui::pos2(cx, bar.top() - 8.0), egui::pos2(cx, bar.bottom() + 8.0)],
        egui::Stroke::new(4.0_f32, egui::Color32::WHITE),
    );

    // Small labels under the bar: start, checkpoint, end.
    let label_y = bar.bottom() + 12.0;
    let label_w = inner_w / 3.0 - 8.0;
    let label_color = egui::Color32::from_gray(190);
    let start = fit_text(&painter, i18n.text("ps-hold-xbox-guide"), 17.0, label_w, label_color);
    painter.galley(egui::pos2(bar.left(), label_y), start, label_color);
    let mid = fit_text(&painter, i18n.text("ps-hold-vita-home"), 17.0, label_w, label_color);
    painter.galley(egui::pos2(cx - mid.size().x / 2.0, label_y), mid, label_color);
    let end = fit_text(&painter, i18n.text("ps-hold-quick-menu"), 17.0, label_w, label_color);
    painter.galley(egui::pos2(bar.right() - end.size().x, label_y), end, label_color);
}
