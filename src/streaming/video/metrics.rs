use std::sync::{Arc, LazyLock, Mutex};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

/// Declares every video metric ONCE and generates from that list: the
/// atomic `VideoMetrics` and its `METRICS` static, the plain
/// `MetricsSnapshot`, `drain_metrics()` and `reset_session_metrics()`.
/// Adding a metric = one line here + its CSV column in metrics_log.rs.
///
/// Kinds:
/// - `counter`: per-second value; drained with swap(init), reset at session start.
/// - `gauge`: last value; drained with load, reset at session start.
/// - `keep`: session/provenance constant; drained with load, never reset.
macro_rules! video_metrics {
    ($(
        $(#[$doc:meta])*
        $kind:ident $name:ident: $atomic:ident => $snap:ty = $init:expr;
    )*) => {
        pub(crate) struct VideoMetrics {
            $($(#[$doc])* pub(crate) $name: $atomic,)*
        }

        pub(crate) static METRICS: VideoMetrics = VideoMetrics {
            $($name: $atomic::new($init),)*
        };

        /// Snapshot of the per-second metrics drained from METRICS at
        /// status() time (one CSV row).
        #[derive(Debug, Clone, Default)]
        pub(crate) struct MetricsSnapshot {
            $($(#[$doc])* pub(crate) $name: $snap,)*
        }

        /// Drain the per-second metrics into a snapshot: counters are
        /// zeroed so the next status() call starts clean.
        pub(crate) fn drain_metrics() -> MetricsSnapshot {
            MetricsSnapshot {
                $($name: video_metrics!(@drain $kind $name $init),)*
            }
        }

        /// Reset counters and gauges at session start so values do not leak
        /// across sessions (`keep` metrics survive).
        pub(crate) fn reset_session_metrics() {
            $(video_metrics!(@reset $kind $name $init);)*
        }
    };
    (@drain counter $name:ident $init:expr) => { METRICS.$name.swap($init, Ordering::Relaxed) };
    (@drain gauge $name:ident $init:expr) => { METRICS.$name.load(Ordering::Relaxed) };
    (@drain keep $name:ident $init:expr) => { METRICS.$name.load(Ordering::Relaxed) };
    (@reset counter $name:ident $init:expr) => { METRICS.$name.store($init, Ordering::Relaxed) };
    (@reset gauge $name:ident $init:expr) => { METRICS.$name.store($init, Ordering::Relaxed) };
    (@reset keep $name:ident $init:expr) => { () };
}

video_metrics! {
    counter rtp_assembly_sum_us: AtomicU64 => u64 = 0;
    counter rtp_assembly_count: AtomicU64 => u64 = 0;
    counter rtp_assembly_max_us: AtomicU64 => u64 = 0;
    counter decode_us: AtomicU64 => u64 = 0;
    counter pipeline_age_us: AtomicU64 => u64 = 0;
    counter decoded: AtomicU64 => u64 = 0;
    counter skipped: AtomicU64 => u64 = 0;
    counter presented: AtomicU64 => u64 = 0;
    counter replaced: AtomicU64 => u64 = 0;
    counter queue_full: AtomicU64 => u64 = 0;
    counter resyncs: AtomicU64 => u64 = 0;
    counter rtcp_sr_count: AtomicU64 => u64 = 0;
    counter rtcp_sr_raw: AtomicU64 => u64 = 0;
    counter rtcp_nack_sent: AtomicU64 => u64 = 0;
    counter rtx_packets_received: AtomicU64 => u64 = 0;
    counter rtx_crate_seen: AtomicU64 => u64 = 0;
    /// Absolute latency metrics (Task D)
    /// SR anchor timestamps and per-second derived metrics
    /// Local monotonic time when SR arrived (us since boot)
    keep sr_anchor_local_us: AtomicU64 => u64 = 0;
    /// Client wall clock at SR arrival (us since UNIX epoch)
    keep sr_anchor_local_wall_us: AtomicU64 => u64 = 0;
    /// Per-second absolute latency metrics (microseconds, signed i64)
    /// True end-to-end capture-to-arrival latency (microseconds, signed i64)
    /// Measures console capture queue + transport + assembly; NOT blind to pre-RTP-stamp queue
    counter capture_to_arrival_us: AtomicI64 => i64 = 0;
    counter capture_to_arrival_max_us: AtomicI64 => i64 = 0;
    counter resets: AtomicU64 => u64 = 0;
    counter hw_buffered: AtomicU64 => u64 = 0;
    counter pipeline_age_max_us: AtomicU64 => u64 = 0;
    counter stream_lag_us: AtomicU64 => u64 = 0;
    counter stream_lag_max_us: AtomicU64 => u64 = 0;
    counter stream_slip_us: AtomicI64 => i64 = 0;
    counter stream_slip_max_us: AtomicU64 => u64 = 0;
    counter stream_slip_slope_mpm: AtomicI64 => i64 = 0;
    counter audio_queue_ms: AtomicU64 => u64 = 0;
    counter q_us: AtomicI64 => i64 = 0;
    counter q_us_max: AtomicU64 => u64 = 0;
    counter q_slope_mpm: AtomicI64 => i64 = 0;
    counter rtp_gaps: AtomicU64 => u64 = 0;
    counter rtp_invalid: AtomicU64 => u64 = 0;
    counter twcc_sent: AtomicU64 => u64 = 0;
    counter rtp_ext_any: AtomicU64 => u64 = 0;
    counter video_bandwidth_kbps: AtomicU64 => u64 = 0;
    counter display_pickup_us: AtomicU64 => u64 = 0;
    counter display_pickup_max_us: AtomicU64 => u64 = 0;
    counter twcc_delay_med_us: AtomicU64 => u64 = 0;
    counter twcc_delay_max_us: AtomicU64 => u64 = 0;
    counter sh_hold_saved: AtomicU64 => u64 = 0;
    counter au_submitted: AtomicU64 => u64 = 0;
    counter au_no_startcode: AtomicU64 => u64 = 0;
    counter au_idr_submitted: AtomicU64 => u64 = 0;
    counter late_after_resolve: AtomicU64 => u64 = 0;
    /// §11.4 amendment re-gate: Damaged outcome clause splits (a case may
    /// increment several; mirrors the bucket-1 histogram in 8B-GATE-REPORT §3).
    counter dam_markerless: AtomicU64 => u64 = 0;
    counter dam_first_slice: AtomicU64 => u64 = 0;
    counter dam_holes: AtomicU64 => u64 = 0;
    /// 2c diagnostics:
    /// packets whose negotiated TWCC ext id parsed
    counter rtp_ext_twcc: AtomicU64 => u64 = 0;
    /// any RTCP PT=205 that left the socket
    counter rtcp_rtpfb_any: AtomicU64 => u64 = 0;
    /// Grace hold metrics for damaged-AU grace hold feature:
    counter grace_held: AtomicU64 => u64 = 0;
    /// held AU resolved complete
    counter grace_filled: AtomicU64 => u64 = 0;
    /// held AU resolved damaged
    counter grace_expired: AtomicU64 => u64 = 0;
    /// Cap-advisor provenance (set at stream start, NOT reset mid-session).
    keep probe_rtt_ms_x10: AtomicU64 => u64 = 0;
    keep probe_dl_mbps_x10: AtomicU64 => u64 = 0;
    keep probe_suggest_kbps: AtomicU64 => u64 = 0;
    /// Micro-jb (Step 5): boost/depth are last-value stores, absorbed counts.
    keep jb_boost: AtomicU64 => u64 = 0;
    keep jb_depth: AtomicU64 => u64 = 0;
    counter jb_absorbed: AtomicU64 => u64 = 0;
    /// PLI→IDR latency metrics (Task D): last-value and max-over-session.
    gauge pli_idr_ms_last: AtomicU64 => u64 = 0;
    gauge pli_idr_ms_max: AtomicU64 => u64 = 0;
    /// Perf-plan stage 0 probes (2026-11-24).
    counter ui_loop_us: AtomicU64 => u64 = 0;
    counter ui_work_us: AtomicU64 => u64 = 0;
    counter rx_drain_max: AtomicU64 => u64 = 0;
    counter rtc_cpu_us: AtomicU64 => u64 = 0;
    counter idr_bytes: AtomicU64 => u64 = 0;
    counter kf_req: AtomicU64 => u64 = 0;
    /// Session constants (perf plan 2026-11-24); see MetricsSnapshot.
    keep clk_arm_mhz: AtomicU64 => u64 = 0;
    keep clk_bus_mhz: AtomicU64 => u64 = 0;
    keep rcvbuf_def_bytes: AtomicU64 => u64 = 0;
    /// Pause probes (perf plan 2026-11-25); see MetricsSnapshot.
    counter rx_gap_max_us: AtomicU64 => u64 = 0;
    /// Perf-plan stage 3; see MetricsSnapshot.
    counter au_scratch: AtomicU64 => u64 = 0;
    /// 0.5.9: gamepad input packets actually sent per second.
    counter input_sent: AtomicU64 => u64 = 0;
    /// 0.5.12: latency probe result (press -> reaction AU complete, ms) that
    /// landed in this second; 0 = none.
    counter probe_ms: AtomicU64 => u64 = 0;
    /// 0.5.16 decoder drain; see MetricsSnapshot.
    gauge dec_lag: AtomicI64 => i64 = -1;
    counter dec_drains: AtomicU64 => u64 = 0;
    /// 0.5.17 decode-loop timing, per-second maxima in us: the decode call,
    /// the wait for the output target lock, one whole loop iteration (AU
    /// received -> ready for the next, including the pause).
    counter dec_call_max_us: AtomicU64 => u64 = 0;
    counter dec_lock_max_us: AtomicU64 => u64 = 0;
    counter dec_loop_max_us: AtomicU64 => u64 = 0;
    /// 0.5.22: RTX packets that answered one of our NACKs (rtx_timing.rs).
    counter rtx_lat_n: AtomicU64 => u64 = 0;
    /// ... of which arrived later than the repair budget after the NACK.
    counter rtx_lat_late: AtomicU64 => u64 = 0;
    /// Slowest NACK-to-RTX delay this second.
    counter rtx_lat_max_us: AtomicU64 => u64 = 0;
    /// 0.5.23: queued AUs skipped undecoded because an IDR arrived behind them.
    counter au_superseded: AtomicU64 => u64 = 0;
    /// 0.5.23: decode-queue overflows turned into freeze-until-IDR.
    counter overflow_freezes: AtomicU64 => u64 = 0;
    /// 0.5.23: keyframe requests sent during a freeze that the storm cooldown would have held back.
    counter kf_urgent: AtomicU64 => u64 = 0;
    /// 0.5.39: AUs whose holes were NACKed before their marker.
    counter early_nacks: AtomicU64 => u64 = 0;
    /// 0.5.30: adaptive repair window's current park budget (gauge).
    gauge repair_budget_us: AtomicU64 => u64 = 0;
    /// 0.5.45: received -> on screen of the shown picture (last value in the second).
    counter shown_age_us: AtomicU64 => u64 = 0;
    /// 0.5.45: max of `shown_age_us` in the second.
    counter shown_age_max_us: AtomicU64 => u64 = 0;
    /// 0.5.47: max time the decoder spent copying the stats HUD into a frame
    /// (after the flip, so not on the frame's path to the screen).
    counter hud_blit_max_us: AtomicU64 => u64 = 0;
    /// 0.5.47: max time the HUD worker thread spent laying out + rasterizing.
    counter hud_build_max_us: AtomicU64 => u64 = 0;
}

pub(crate) static METRICS_CSV_LOG: LazyLock<Mutex<Option<crate::streaming::video::metrics_log::MetricsCsvLog>>> =
    LazyLock::new(|| Mutex::new(None));

/// Initialize the RAM-buffered CSV log for a new streaming session.
/// Sets the global static to a freshly opened log (header-on-open semantics).
/// Called once from RtcSession::new so the first CSV rows cannot report
/// the previous session's values.
pub(crate) fn init_csv_log() {
    // Flush any previous session's log that never got flushed, then replace with a fresh log.
    if let Some(old) = METRICS_CSV_LOG.lock().unwrap().take() {
        old.flush();
    }
    *METRICS_CSV_LOG.lock().unwrap() = Some(crate::streaming::video::metrics_log::MetricsCsvLog::new());
    // 0.5.16: the decoder drain log shares the CSV's session lifetime.
    crate::streaming::video::drain::begin_session();
}

pub fn video_performance_summary() -> String {
    // Use load() instead of swap(0) to read current metrics without draining.
    // The actual draining is handled by drain_metrics() in the status() method.
    let rtp_sum = METRICS.rtp_assembly_sum_us.load(Ordering::Relaxed);
    let rtp_count = METRICS.rtp_assembly_count.load(Ordering::Relaxed);
    let rtp_average = rtp_sum.checked_div(rtp_count).unwrap_or(0);
    let rtp_max = METRICS.rtp_assembly_max_us.load(Ordering::Relaxed);
    // Two lines: the HUD label clips long single-line output on the Vita panel.
    let line1 = format!(
        "d/p:{}/{} d/a:{}/{} skip:{} repl:{} q:{} hwb:{} ageMax:{} lag:{} lagMax:{} bw:{} aq:{} slip:{} slipS:{} qS:{} cta:{} ctaMax:{}",
        METRICS.decoded.load(Ordering::Relaxed),
        METRICS.presented.load(Ordering::Relaxed),
        METRICS.decode_us.load(Ordering::Relaxed) / 1000,
        METRICS.pipeline_age_us.load(Ordering::Relaxed) / 1000,
        METRICS.skipped.load(Ordering::Relaxed),
        METRICS.replaced.load(Ordering::Relaxed),
        METRICS.q_us.load(Ordering::Relaxed),
        METRICS.hw_buffered.load(Ordering::Relaxed),
        METRICS.pipeline_age_max_us.load(Ordering::Relaxed),
        METRICS.stream_lag_us.load(Ordering::Relaxed) / 1000,
        METRICS.stream_lag_max_us.load(Ordering::Relaxed) / 1000,
        METRICS.video_bandwidth_kbps.load(Ordering::Relaxed),
        METRICS.audio_queue_ms.load(Ordering::Relaxed),
        METRICS.stream_slip_us.load(Ordering::Relaxed),
        METRICS.stream_slip_slope_mpm.load(Ordering::Relaxed),
        METRICS.q_slope_mpm.load(Ordering::Relaxed),
        METRICS.capture_to_arrival_us.load(Ordering::Relaxed) / 1000,
        METRICS.capture_to_arrival_max_us.load(Ordering::Relaxed) / 1000,
    );
    let line2 = format!(
        "r:{rtp_average}/{rtp_max} rs:{} rst:{} gaps:{} iv:{} tw:{}/{} pick:{} pickMax:{} rxd:{} rcpu:{} ui:{} uw:{} kf:{} idr:{} scr:{} dl:{}",
        METRICS.resyncs.load(Ordering::Relaxed),
        METRICS.resets.load(Ordering::Relaxed),
        METRICS.rtp_gaps.load(Ordering::Relaxed),
        METRICS.rtp_invalid.load(Ordering::Relaxed),
        METRICS.twcc_sent.load(Ordering::Relaxed),
        METRICS.rtp_ext_any.load(Ordering::Relaxed),
        METRICS.display_pickup_us.load(Ordering::Relaxed),
        METRICS.display_pickup_max_us.load(Ordering::Relaxed),
        METRICS.rx_drain_max.load(Ordering::Relaxed),
        METRICS.rtc_cpu_us.load(Ordering::Relaxed) / 1000,
        METRICS.ui_loop_us.load(Ordering::Relaxed) / 1000,
        METRICS.ui_work_us.load(Ordering::Relaxed) / 1000,
        METRICS.kf_req.load(Ordering::Relaxed),
        METRICS.idr_bytes.load(Ordering::Relaxed) / 1024,
        METRICS.au_scratch.load(Ordering::Relaxed),
        METRICS.dec_lag.load(Ordering::Relaxed),
    );
    format!("{line1}\n{line2}")
}

    /// Flush the RAM-buffered metrics CSV log to disk once at session end.
    /// Called from RtcWorker::drop after session teardown; no filesystem I/O during session.
    /// Sets the global log to None after flush so a new session starts clean.
    pub(crate) fn flush_csv_log() {
        let mut log = METRICS_CSV_LOG.lock().unwrap();
        if let Some(log) = log.as_ref() {
            log.flush();
        }
        *log = None;
        crate::streaming::video::drain::flush();
    }
