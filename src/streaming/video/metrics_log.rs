//! Append-only CSV logging of the once-per-second metrics snapshot, so a
//! streaming session can be analysed offline.
//!
//! This version buffers rows in RAM and flushes once at session end,
//! avoiding filesystem I/O during the hot path.
//!
//! CSV is written to ux0:data/xcloud-rust/metrics.csv at session teardown.
//! During the session, zero touches ux0:.

use super::metrics::{MetricsSnapshot, drain_metrics, reset_session_metrics};
use std::io::Write;
use std::sync::{Arc, Mutex};


/// Extra per-tick values that live on the video receiver rather than in METRICS.
#[derive(Default)]
pub(crate) struct RowExtras {
    pub(crate) src_fps: u64,
    pub(crate) enc_width: u32,
    pub(crate) enc_height: u32,
    pub(crate) waiting_keyframe: bool,
    pub(crate) drops: u64,
    pub(crate) decode_errors: u64,
}

const MAX_ROWS: usize = 20_000;

/// RAM-buffered CSV log for a streaming session.
/// Rows are accumulated at 1 Hz from status() and flushed once at session end.
#[derive(Debug)]
pub(crate) struct MetricsCsvLog {
    /// Protected buffer of formatted CSV rows (no file I/O during session).
    rows: Arc<Mutex<Vec<String>>>,
    /// Counter for rows that were dropped due to capacity limit.
    dropped_rows: usize,
    /// Session start time, for timestamp computation.
    started_at: std::time::Instant,
}

impl MetricsCsvLog {
    /// Creates a new RAM-buffered log.
    pub(crate) fn new() -> Self {
        Self {
            rows: Arc::new(Mutex::new(Vec::new())),
            dropped_rows: 0,
            started_at: std::time::Instant::now(),
        }
    }

    /// Write a metrics snapshot as a CSV row into the RAM buffer.
    /// Returns `true` if row was added, `false` if buffer was full and row was dropped.
    pub(crate) fn write_row(&mut self, snapshot: &MetricsSnapshot, extras: &super::metrics_log::RowExtras) -> bool {
        let mut buffer = self.rows.lock().unwrap_or_else(|_| panic!("metrics_csv_log row mutex poisoned"));
        if buffer.len() >= MAX_ROWS {
            self.dropped_rows += 1;
            return false;
        }
        let t_s = self.started_at.elapsed().as_secs();
        let row = row(t_s, snapshot, extras);
        buffer.push(row);
        true
    }

    /// Flush the entire buffer to ux0:data/xcloud-rust/metrics.csv.
    /// Must be called once at session end (from RtcWorker::drop).
    /// Tolerant of path being unavailable (off-device: silently skip).
    pub(crate) fn flush(&self) {
        let buffer = self.rows.lock().unwrap_or_else(|_| panic!("metrics_csv_log flush mutex poisoned"));
        let path = std::path::Path::new("ux0:data/xcloud-rust/metrics.csv");
        // Ensure directory exists (no-op if already exists on-device; off-device will fail)
        let _ = std::fs::create_dir_all("ux0:data/xcloud-rust");
        // Build the full CSV content once: header + all rows + footer
        let duration_s = self.started_at.elapsed().as_secs();
        let footer = format!(
            "// session_duration_s={}, total_rows={}, dropped_rows={}",
            duration_s,
            buffer.len(),
            self.dropped_rows
        );
        let rows_content: String = buffer
            .iter()
            .map(|row| format!("{row}\n"))
            .collect();
        let content = format!("{}\n{rows_content}{footer}\n", header());
        // Try writing the full content; on failure, fallback to OpenOptions then eprintln
        match std::fs::write(path, &content) {
            Ok(()) => {
                eprintln!("Metrics CSV flushed: {} rows + {} dropped", buffer.len(), self.dropped_rows);
            }
            Err(e1) => {
                // Fallback: try OpenOptions path
                if let Ok(mut file) = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(path)
                {
                    let _ = writeln!(file, "{}", header());
                    for row in buffer.iter() {
                        let _ = writeln!(file, "{row}");
                    }
                    let _ = writeln!(file, "// session_duration_s={}, total_rows={}, dropped_rows={}", duration_s, buffer.len(), self.dropped_rows);
                    let _ = file.sync_data();
                    eprintln!("Metrics CSV flushed: {} rows + {} dropped (via fallback)", buffer.len(), self.dropped_rows);
                } else {
                    eprintln!("Metrics CSV: path unavailable, skipping flush (off-device build); write error: {e1}");
                }
            }
        }
    }
}

/// Number of CSV columns.
pub(crate) const COLUMNS: usize = 98;

/// The CSV columns of one row, name next to value: the header, the row
/// writer and the tests all come from this one list, so names and values
/// cannot drift apart. Add a metric's column here (scripts read by name).
fn columns(t_s: u64, s: &MetricsSnapshot, x: &RowExtras) -> [(&'static str, i64); COLUMNS] {
    [
        ("t_s", t_s as i64),
        ("rtp_assembly_sum_us", s.rtp_assembly_sum_us as i64),
        ("rtp_assembly_count", s.rtp_assembly_count as i64),
        ("rtp_assembly_max_us", s.rtp_assembly_max_us as i64),
        ("decode_us", s.decode_us as i64),
        ("pipeline_age_us", s.pipeline_age_us as i64),
        ("decoded", s.decoded as i64),
        ("skipped", s.skipped as i64),
        ("presented", s.presented as i64),
        ("replaced", s.replaced as i64),
        ("queue_full", s.queue_full as i64),
        ("resyncs", s.resyncs as i64),
        ("resets", s.resets as i64),
        ("hw_buffered", s.hw_buffered as i64),
        ("pipeline_age_max_us", s.pipeline_age_max_us as i64),
        ("stream_lag_us", s.stream_lag_us as i64),
        ("stream_lag_max_us", s.stream_lag_max_us as i64),
        ("rtp_gaps", s.rtp_gaps as i64),
        ("rtp_invalid", s.rtp_invalid as i64),
        ("twcc_sent", s.twcc_sent as i64),
        ("rtp_ext_any", s.rtp_ext_any as i64),
        ("video_bandwidth_kbps", s.video_bandwidth_kbps as i64),
        ("display_pickup_us", s.display_pickup_us as i64),
        ("display_pickup_max_us", s.display_pickup_max_us as i64),
        ("stream_slip_us", s.stream_slip_us as i64),
        ("stream_slip_max_us", s.stream_slip_max_us as i64),
        ("audio_queue_ms", s.audio_queue_ms as i64),
        ("src_fps", x.src_fps as i64),
        ("enc_width", u64::from(x.enc_width) as i64),
        ("enc_height", u64::from(x.enc_height) as i64),
        ("waiting_keyframe", u64::from(x.waiting_keyframe) as i64),
        ("drops", x.drops as i64),
        ("decode_errors", x.decode_errors as i64),
        ("q_us", s.q_us as i64),
        ("q_us_max", s.q_us_max as i64),
        ("q_slope_mpm", s.q_slope_mpm as i64),
        ("sh_hold_saved", s.sh_hold_saved as i64),
        ("au_submitted", s.au_submitted as i64),
        ("au_no_startcode", s.au_no_startcode as i64),
        ("au_idr_submitted", s.au_idr_submitted as i64),
        ("late_after_resolve", s.late_after_resolve as i64),
        ("dam_markerless", s.dam_markerless as i64),
        ("dam_first_slice", s.dam_first_slice as i64),
        ("dam_holes", s.dam_holes as i64),
        ("rtp_ext_twcc", s.rtp_ext_twcc as i64),
        ("rtcp_rtpfb_any", s.rtcp_rtpfb_any as i64),
        ("rtcp_sr_count", s.rtcp_sr_count as i64),
        ("rtcp_sr_raw", s.rtcp_sr_raw as i64),
        ("rtcp_nack_sent", s.rtcp_nack_sent as i64),
        ("rtx_packets_received", s.rtx_packets_received as i64),
        ("rtx_crate_seen", s.rtx_crate_seen as i64),
        ("capture_to_arrival_us", s.capture_to_arrival_us as i64),
        ("capture_to_arrival_max_us", s.capture_to_arrival_max_us as i64),
        ("twcc_delay_med_us", s.twcc_delay_med_us as i64),
        ("twcc_delay_max_us", s.twcc_delay_max_us as i64),
        ("sr_anc_lus", s.sr_anchor_local_us as i64),
        ("sr_anc_wall", s.sr_anchor_local_wall_us as i64),
        ("grace_held", s.grace_held as i64),
        ("grace_filled", s.grace_filled as i64),
        ("grace_expired", s.grace_expired as i64),
        ("probe_rtt_ms_x10", s.probe_rtt_ms_x10 as i64),
        ("probe_dl_mbps_x10", s.probe_dl_mbps_x10 as i64),
        ("probe_suggest_kbps", s.probe_suggest_kbps as i64),
        ("jb_boost", s.jb_boost as i64),
        ("jb_depth", s.jb_depth as i64),
        ("jb_absorbed", s.jb_absorbed as i64),
        ("pli_idr_ms_last", s.pli_idr_ms_last as i64),
        ("pli_idr_ms_max", s.pli_idr_ms_max as i64),
        ("ui_loop_us", s.ui_loop_us as i64),
        ("ui_work_us", s.ui_work_us as i64),
        ("rx_drain_max", s.rx_drain_max as i64),
        ("rtc_cpu_us", s.rtc_cpu_us as i64),
        ("idr_bytes", s.idr_bytes as i64),
        ("kf_req", s.kf_req as i64),
        ("clk_arm_mhz", s.clk_arm_mhz as i64),
        ("clk_bus_mhz", s.clk_bus_mhz as i64),
        ("rcvbuf_def_bytes", s.rcvbuf_def_bytes as i64),
        ("rx_gap_max_us", s.rx_gap_max_us as i64),
        ("au_scratch", s.au_scratch as i64),
        ("input_sent", s.input_sent as i64),
        ("probe_ms", s.probe_ms as i64),
        ("dec_lag", s.dec_lag),
        ("dec_drains", s.dec_drains as i64),
        ("dec_call_max_us", s.dec_call_max_us as i64),
        ("dec_lock_max_us", s.dec_lock_max_us as i64),
        ("dec_loop_max_us", s.dec_loop_max_us as i64),
        ("rtx_lat_n", s.rtx_lat_n as i64),
        ("rtx_lat_late", s.rtx_lat_late as i64),
        ("rtx_lat_max_us", s.rtx_lat_max_us as i64),
        ("au_superseded", s.au_superseded as i64),
        ("overflow_freezes", s.overflow_freezes as i64),
        ("kf_urgent", s.kf_urgent as i64),
        ("repair_budget_us", s.repair_budget_us as i64),
        ("early_nacks", s.early_nacks as i64),
        ("shown_age_us", s.shown_age_us as i64),
        ("shown_age_max_us", s.shown_age_max_us as i64),
        ("hud_blit_max_us", s.hud_blit_max_us as i64),
        ("hud_build_max_us", s.hud_build_max_us as i64),
    ]
}

/// The CSV header line.
pub(crate) fn header() -> String {
    columns(0, &MetricsSnapshot::default(), &RowExtras::default())
        .iter()
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join(",")
}

fn row(t_s: u64, snapshot: &MetricsSnapshot, extras: &RowExtras) -> String {
    columns(t_s, snapshot, extras)
        .iter()
        .map(|(_, value)| value.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn header_and_row_have_the_same_columns() {
        let header = header();
        let row = row(0, &MetricsSnapshot::default(), &RowExtras::default());
        assert_eq!(header.split(',').count(), COLUMNS);
        assert_eq!(row.split(',').count(), COLUMNS);
        assert!(header.starts_with("t_s,"));
        assert!(header.ends_with(",shown_age_us,shown_age_max_us,hud_blit_max_us,hud_build_max_us"));
    }

    #[test]
    fn column_names_are_unique() {
        let header = header();
        let mut names: Vec<&str> = header.split(',').collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), COLUMNS);
    }

    #[test]
    fn negative_values_keep_their_sign() {
        let snapshot = MetricsSnapshot {
            q_us: -1000,
            ..MetricsSnapshot::default()
        };
        let row = row(0, &snapshot, &RowExtras::default());
        assert!(row.contains("-1000"), "row: {row}");
    }

    #[test]
    fn drained_row_carries_nonzero_q_us_for_delayed_stream() {
        // 7b gate test: a synthetic delayed stream must surface a non-zero
        // q_us through the production publish path (METRICS stores) and the
        // drain into a real CSV row. At runtime media.rs status() performs
        // the q_us store and rtp.rs the q_us_max fetch_max at push time.
        use crate::pipeline::clock::queue_delay::{PacketInput, QueueDelayEstimator};
        use crate::streaming::video::metrics::METRICS;
        use std::sync::atomic::Ordering;

        reset_session_metrics();

        let mut estimator = QueueDelayEstimator::new();
        // Flat phase: inter-arrival == inter-send ⇒ q ≈ 0.
        for i in 0..50 {
            let send_us = i as u64 * 20_000;
            estimator
                .push(PacketInput { send_us, arrival_us: send_us })
                .unwrap();
        }
        // Step: 100 ms standing delay ⇒ q rises to ~100_000 µs.
        for i in 0..50 {
            let send_us = 50 as u64 * 20_000 + i as u64 * 20_000;
            estimator
                .push(PacketInput {
                    send_us,
                    arrival_us: send_us + 100_000,
                })
                .unwrap();
        }
        let q = estimator.q_us();
        assert!(
            q > 80_000,
            "synthetic 100 ms delay should yield q > 80 ms, got {q}"
        );

        // Mirror the production stores (media.rs drain site / rtp.rs push site).
        METRICS.q_us.store(q, Ordering::Relaxed);
        METRICS.q_us_max.fetch_max(q.max(0) as u64, Ordering::Relaxed);

        let snapshot = drain_metrics();
        assert_eq!(snapshot.q_us, q, "drained q_us must carry the estimate");
        assert!(
            snapshot.q_us_max >= q as u64,
            "drained q_us_max must carry the peak"
        );

        let row = row(0, &snapshot, &RowExtras::default());
        let header = header();
        let header: Vec<&str> = header.split(',').collect();
        let fields: Vec<&str> = row.split(',').collect();
        let idx = header
            .iter()
            .position(|h| *h == "q_us")
            .expect("q_us column in header");
        assert_ne!(
            fields[idx], "0",
            "CSV q_us must be non-zero for a delayed stream, row: {row}"
        );
        reset_session_metrics();
    }
}