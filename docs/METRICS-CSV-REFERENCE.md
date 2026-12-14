# Metrics CSV reference

**File:** `ux0:data/xcloud-rust/metrics.csv`. One row per second of each stream, kept in memory and written when the stream ends (`// session_duration_s=…` footer line per session).
**Source of truth:** `columns()` in `src/streaming/video/metrics_log.rs` (96 columns, in this order). Each metric is declared once in `video_metrics!` (`src/streaming/video/metrics.rs`) with a kind:
- **counter**: summed or maxed during the second, then reset (most columns; "max" means the maximum within that second);
- **gauge**: the latest value, reset at session start (`pli_idr_ms_last`, `pli_idr_ms_max`, `dec_lag`, `repair_budget_us`);
- **keep**: constant or slow-changing session values (`sr_anc_*`, `probe_*`, `jb_boost`, `jb_depth`, `clk_*`, `rcvbuf_def_bytes`).
`src_fps`, `enc_width`, `enc_height`, `waiting_keyframe`, `drops` and `decode_errors` come from the session state, not from `video_metrics!`.

Read the file by column name, not position: columns are added and removed between versions (0.5.35 removed `vt_*`, `sr_anc_ntp` and `sr_anc_rtp`, which were always 0).

| # | Column | Units | Meaning | "Bad" looks like |
|---|---|---|---|---|
| 1 | `t_s` | `i64` (seconds) | Session elapsed time since start. | Negative or absurdly large values indicate clock skew. |
| 2 | `rtp_assembly_sum_us` | `i64` µs | Cumulative RTP assembly time across all AUs this second. | High sum + high count = slow assembly (fragment processing bottleneck). |
| 3 | `rtp_assembly_count` | `i64` (count) | Number of RTP assembly operations this second. | Zero = no packets received; extremely high = packet storm. |
| 4 | `rtp_assembly_max_us` | `i64` µs | Maximum single AU assembly time this second. | Large values (>500 µs) indicate pathological fragment processing. |
| 5 | `decode_us` | `i64` µs | Time spent decoding this second. | High values indicate decoder struggling (complex frames, low hw acceleration). |
| 6 | `pipeline_age_us` | `i64` µs | Age of the decode pipeline (time since first AU in current pipeline). | High age = pipeline backing up; chronic high = under-run. |
| 7 | `decoded` | `i64` (count) | Frames successfully decoded this second. | Far below `presented` = decode bottleneck; far above = possible double-count. |
| 8 | `skipped` | `i64` (count) | Frames skipped by the pipeline this second. | High count = backpressure forcing skips; indicates queue full condition. |
| 9 | `presented` | `i64` (count) | Frames presented to display this second. | Significantly below `decoded` = frame drops; significantly above = possible duplication. |
| 10 | `replaced` | `i64` (count) | Frames replaced (dropped + new) this second. | High count = damaged frames being swapped out frequently. |
| 11 | `queue_full` | `i64` (count) | Number of times the access unit queue was full this second. | Non-zero = queue overflow risk; indicates congestion/backpressure. |
| 12 | `resyncs` | `i64` (count) | Number of resynchronization events (IDR/keyframe requests) this second. | Non-zero = decoder reference chain broken; recovery in progress. |
| 13 | `resets` | `i64` (count) | Decoder resets in the second (decoder state discarded, e.g. after a resolution change or a failed decode). | Frequent = unstable stream. |
| 14 | `hw_buffered` | `i64` (count) | Number of frames hardware-buffered in the AVC decoder. | Zero = decoder not using hardware buffers; high = buffer pressure. |
| 15 | `pipeline_age_max_us` | `i64` µs | Maximum pipeline age in the second. | High max = occasional severe backlog even if average is low. |
| 16 | `stream_lag_us` | `i64` µs | Stream slip: wall-time minus media-time (RTP clock at 90 kHz). Positive = falling behind. | Large positive = accumulating drift; negative = ahead of schedule. |
| 17 | `stream_lag_max_us` | `i64` µs | Maximum `stream_lag_us` in the second. | Large max = worst-case drift event recorded. |
| 18 | `rtp_gaps` | `i64` (count) | RTP sequence gaps detected this second. | Non-zero = missing sequence numbers (loss or reordering). |
| 19 | `rtp_invalid` | `i64` (count) | *Duplicate of col 24?* Invalid RTP packets. | — |
| 20 | `twcc_sent` | `i64` (count) | Number of TWCC feedback packets sent this second. | Zero = TWCC disabled/blind; high = heavy feedback load. |
| 21 | `rtp_ext_any` | `i64` (count) | Number of RTP packets with any extension header this second. | Low count = fewer extensions; high = more header overhead. |
| 22 | `video_bandwidth_kbps` | `i64` kbps | Achieved video bitrate this second. | Low values (<1000 kbps on 2.4 GHz) = constrained link; high = exceeding cap. |
| 23 | `display_pickup_us` | `i64` µs | Time from decode completion to display presentation this frame. | High values = display lag; desynchronization A/V. |
| 24 | `display_pickup_max_us` | `i64` µs | Maximum display_pickup_us in the second. | Large max = worst-case display delay event. |
| 25 | `stream_slip_us` | `i64` µs (signed) | Per-frame slip: wall time since anchor minus RTP media time advanced. Positive = behind. | Large positive = accumulating drift; chronic positive = pipeline falling behind. |
| 26 | `stream_slip_max_us` | `i64` µs (signed) | Maximum stream_slip_us in the second. | Large max = worst slip event; indicates single severe drift. |
| 27 | `audio_queue_ms` | `i64` ms | SDL audio queue depth this second. | High values = audio lag dragging; sync issues with video. |
| 28 | `src_fps` | `i64` (count) | Source FPS count (often fixed at 1; analyzed via decoded column). | Value of 1 is expected; other values indicate analyzer shift bug. |
| 29 | `enc_width` | `i64` pixels | Encoded frame width. | Change from expected = resolution switch or error. |
| 30 | `enc_height` | `i64` pixels | Encoded frame height. | Change from expected = resolution switch or error. |
| 31 | `waiting_keyframe` | 0/1 | 1 while the decoder waits for a keyframe after damage. | 1 for many seconds = keyframe requests unanswered. |
| 32 | `drops` | count (session total) | Frames dropped since the session started. | Rising fast = frames being lost. |
| 33 | `decode_errors` | count (session total) | Decode errors since the session started. | Rising = corrupted bitstream. |
| 34 | `q_us` | `i64` µs (signed) | decode queue depth estimate (microseconds of pending AUs). | Positive values = queue backing up; negative = unusual. |
| 35 | `q_us_max` | `i64` µs (unsigned peak) | Maximum q_us in the second. | High max = prolonged queue accumulation. |
| 36 | `q_slope_mpm` | `i64` µs/min (signed) | Queue depth slope per minute. Positive = accumulating backlog. | Positive slope = queue growing over time (accumulation risk). |
| 37 | `sh_hold_saved` | `i64` (count) | Slice-level hold-saved count (concealment avoided). | High count = concealment active on many frames. |
| 38 | `au_submitted` | `i64` (count) | Access units submitted for decoding this second. | Low count = few AUs reaching decoder; high = overflow. |
| 39 | `au_no_startcode` | `i64` (count) | AUs received without start code (00 00 00 01). | Non-zero = malformed AUs; downstream parse failures. |
| 40 | `au_idr_submitted` | `i64` (count) | IDR access units submitted this second. | Non-zero = keyframe request active; quality recovery. |
| 41 | `late_after_resolve` | `i64` (count) | Packets arriving at/older than last resolved AU timestamp (phantom guard). | Non-zero = stale-ts fall-through (historical root cause). |
| 42 | `dam_markerless` | `i64` (count) | Damaged AUs with no marker bit (marker-loss tail). | Non-zero = tail packets lost; never NACKed (marker never seen). |
| 43 | `dam_first_slice` | `i64` (count) | Damaged AUs where the first slice was lost (had_first_slice=false). | Non-zero = leading-slice loss; quality floor contributor. |
| 44 | `dam_holes` | `i64` (count) | Damaged AUs with intra-AU holes (missing sequences). | Non-zero = lost packets within a frame; RTX repair candidates. |
| 45 | `rtp_ext_twcc` | `i64` (count) | RTP packets with TWCC extension ID parsed/negotiated. | Low count = TWCC extension not active; loss of feedback. |
| 46 | `rtcp_rtpfb_any` | `i64` (count) | Any RTCP PT=205 (RTP FB) packets that left the socket this second. | Zero = no RTCP feedback sent; blind to congestion. |
| 47 | `rtcp_sr_count` | `i64` (count) | Number of RTCP Sender Report blocks this second. | Zero = no SRs received; clock model blind. |
| 48 | `rtcp_sr_raw` | `i64` (count) | Raw RTCP SR count from wire tap (before fork parsing). | Zero/fork-blind = RTCP-read fork cannot parse SRs. |
| 49 | `rtcp_nack_sent` | `i64` (count) | Number of RTCP NACK packets sent this second. | Non-zero = NACK feedback active (rare; our client rarely sends). |
| 50 | `rtx_packets_received` | `i64` (count) | RTX packets received this second (if RTX enabled). | Non-zero = RTX repair path active; loss recovery. |
| 51 | `rtx_crate_seen` | `i64` (count) | Number of times RTX crate/pattern observed. | Non-zero = RTX packets seen on wire. |
| 52 | `capture_to_arrival_us` | `i64` µs (signed) | End-to-end capture-to-arrival latency (console capture + transport + assembly). | High values = high latency path; includes console queue time. |
| 53 | `capture_to_arrival_max_us` | `i64` µs (signed) | Maximum capture_to_arrival_us in the second. | Large max = worst-case latency event. |
| 54 | `twcc_delay_med_us` | `i64` µs (unsigned) | TWCC delay median microseconds. | High median = consistent congestion delay. |
| 55 | `twcc_delay_max_us` | `i64` µs (unsigned) | TWCC delay maximum microseconds (worst-case per second). | Large max = occasional severe delay spikes. |
| 56 | `sr_anc_lus` | µs | Local time (since app start) at which the last RTCP Sender Report arrived. The SR body is SRTCP-encrypted, so only its arrival is recorded. | Not advancing = no Sender Reports arriving. |
| 57 | `sr_anc_wall` | µs (Unix) | Wall-clock time of the last Sender Report arrival. | — |
| 58 | `grace_held` | `i64` (count) | Damaged access units parked to wait for resent packets (the repair window). | High count = many damaged AUs awaiting RTX/RTX fill. |
| 59 | `grace_filled` | `i64` (count) | Held AUs resolved Complete via grace (RTX filled holes). | Low fill rate = RTX not landing or holes too deep. |
| 60 | `grace_expired` | `i64` (count) | Held AUs resolved Damaged via grace expiry. | Non-zero = parked AU expired without repair. |
| 61 | `probe_rtt_ms_x10` | `i64` (x10 ms) | Cap-advisor probe RTT (×10, so 36 = ~3.6 ms). | Constant ~360 (=36 ms) forces low bitrate suggestions session-wide. |
| 62 | `probe_dl_mbps_x10` | `i64` (x10 Mbps) | Cap-advisor probe downlink measured (×10, so 50 = ~5 Mbps). | Low measured = advisor suggests low cap. |
| 63 | `probe_suggest_kbps` | `i64` kbps | Cap-advisor suggested bitrate cap for this session. | Low suggestion = conservative cap; high = aggressive cap. |
| 64 | `jb_boost` | `i64` (count) | Micro-jb boost slots active at last submit. | Non-zero = burst-mode micro-dejitter engaged. |
| 65 | `jb_depth` | `i64` (count) | Micro-jb decode bank depth at last submit. | High depth = bank grew to absorb burst; latent accumulation. |
| 66 | `jb_absorbed` | `i64` (count) | Number of submits admitted under micro-jb boost. | High count = boost actively absorbing burst events. |
| 67 | `pli_idr_ms_last` | `i64` ms | Time from a keyframe request (PLI) after damage to the keyframe's arrival. Last event. | Sustained high = console slow to answer keyframe requests. |
| 68 | `pli_idr_ms_max` | `i64` ms | Worst PLI→IDR time this session. | High max = occasional long freezes waiting for a keyframe. |
| 69 | `ui_loop_us` | `i64` µs | Last UI-loop period (start of one iteration to the start of the next), sampled in the second. `0` = no sample landed before the drain. | Far from ~16 700 µs, or a wide spread: the loop is timer-paced, not vblank-locked. |
| 70 | `ui_work_us` | `i64` µs | Last UI-loop work time (iteration start to just after the frame is presented). | High = UI/render work leaves little of the frame budget; raises the loop period. |
| 71 | `rx_drain_max` | `i64` (count) | Largest number of datagrams the receive thread drained between two idle moments: how much had queued in the kernel socket. | Large values = the receive thread is not keeping up (starved or buffer too small). |
| 72 | `rtc_cpu_us` | `i64` µs | Time the RTC thread spent inside the WebRTC read path (`peer.handle_read`: SRTP decrypt, RTP demux) during the second. | A large share of 1 000 000 µs = the RTC thread is CPU-bound. |
| 73 | `idr_bytes` | `i64` bytes | Bytes of IDR (keyframe) access units submitted in the second. Divide by `video_bandwidth_kbps * 125` for the keyframe share of the stream. | A high share = bitrate spent on keyframes instead of picture. |
| 74 | `kf_req` | `i64` (count) | Keyframe requests actually sent in the second (after the cooldown gate). Compare with `au_idr_submitted`. | IDRs per request well above 1 = the console answers one request with several keyframes. |
| 75 | `clk_arm_mhz` | MHz | CPU clock for the session (constant). | Below 444 = the power profile is not at full speed. |
| 76 | `clk_bus_mhz` | MHz | Bus clock for the session (constant). | Below 222 = reduced bus speed. |
| 77 | `rcvbuf_def_bytes` | bytes | Kernel default UDP receive-buffer size of the WebRTC socket (constant). | — |
| 78 | `rx_gap_max_us` | µs | Longest interval between two polls of the receive socket in the second (how long the receive thread went unscheduled). | Tens of ms = the receive thread was starved; packets queue in the kernel. |
| 79 | `au_scratch` | count | Decoded pictures retired before display because a newer access unit was already queued behind them (decoder reference state stays correct). | Many per second = the decoder runs behind and skips ahead. |
| 80 | `input_sent` | count | Gamepad input packets sent in the second. | Far below the usual rate = input not reaching the console. |
| 81 | `probe_ms` | ms | Latency-probe result (press → reaction access unit complete) that landed in this second; 0 = none. Needs `dev_tools`. | — |
| 82 | `dec_lag` | pictures | Pictures the hardware decoder holds back (latest value; -1 = unknown). Each one is about 17 ms of latency. | Above 0 for long = decoder-held latency; the drain (`decoder_drain`) clears it at the next keyframe. |
| 83 | `dec_drains` | count | Decoder drains run in the second (decoder restarted before a keyframe to release held pictures). | Every keyframe = the decoder keeps rebuilding a backlog. |
| 84 | `dec_call_max_us` | µs | Longest single decode call in the second. | Above ~16 000 = a decode took longer than a frame. |
| 85 | `dec_lock_max_us` | µs | Longest wait for the output-target lock in the second. | Several ms = display and decode contend. |
| 86 | `dec_loop_max_us` | µs | Longest decode-loop iteration in the second (access unit received → ready for the next, including pacing). | Above ~16 000 = the loop fell behind a frame. |
| 87 | `rtx_lat_n` | count | Retransmitted (RTX) packets that answered one of our NACKs in the second. | — |
| 88 | `rtx_lat_late` | count | Of those, packets that arrived later than the repair budget after the NACK. | Most of `rtx_lat_n` = repairs arrive too late to help. |
| 89 | `rtx_lat_max_us` | µs | Slowest NACK → RTX delay in the second. | Above the repair budget = late repairs. |
| 90 | `au_superseded` | count | Queued access units skipped undecoded because a keyframe arrived behind them. | Frequent = decode queue backing up. |
| 91 | `overflow_freezes` | count | Decode-queue overflows turned into a freeze until the next keyframe. | Non-zero = visible freezes. |
| 92 | `kf_urgent` | count | Keyframe requests sent during a freeze that the request cooldown would otherwise have held back. | — |
| 93 | `repair_budget_us` | µs | Current wait of the adaptive repair window (Loss repair: Auto); 0 = repairs are not waited for. | 0 for long on a lossy link = resends arrive too late on this connection. |
| 94 | `early_nacks` | count | Frames whose missing packets were NACKed before the frame's last packet arrived (a hole that lasted 4 ms). | — (compare with `rtcp_nack_sent`: most NACKs should still come at the frame end on a clean link) |
| 95 | `shown_age_us` | µs | For the last picture put on screen in the second: time from its frame being fully received to the picture on screen, including any time the hardware decoder held it (frame tags echoed by the decoder). | The client-side latency to compare builds and decoder modes by. |
| 96 | `shown_age_max_us` | µs | Highest `shown_age_us` in the second. | Spikes = a picture shown late (catch-up, held pictures). |
