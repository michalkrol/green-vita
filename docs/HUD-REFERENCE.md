# Debug overlay reference

Settings → Diagnostics → **Debug overlay** cycles Off / FPS + bitrate / Full.
While an overlay is on, the stream uses the standard display path (about one
frame, ~17 ms, more latency), so turn it off for latency comparisons. It
applies from the next stream.

**Source:** `build_debug_rows()` in `src/app/ui/screens/streaming.rs` reads
the per-second status line built by `video_performance_summary()`
(`src/streaming/video/metrics.rs`) and `media.rs`. The overlay refreshes at
most every 250 ms. Unless a field says otherwise, a value covers the last
second; "max" means the largest value in that second. The same numbers are
in `metrics.csv` (see [METRICS-CSV-REFERENCE.md](METRICS-CSV-REFERENCE.md)).

## FPS + bitrate (top-right)

| Line | Meaning |
|---|---|
| `bw: X Mbps` | Video bandwidth received (`video_bandwidth_kbps`). |
| `fps: X` | Frames presented on screen per second. Below the console's ~60 = drops. |

## Full (two columns)

| Label | Source | Meaning | Bad looks like |
|---|---|---|---|
| `Dec/Pres` | `decoded/presented` | Frames decoded / presented. | Presented well below decoded = frames dropped before display. |
| `Dec/Pip` | `decode_us/1000 / pipeline_age_us/1000` | Decode time and pipeline age (assembled → presented), ms. | Pipeline age growing = backlog. |
| `Repl` | `replaced` | Frames replaced by a newer one before display. | Many = display falling behind. |
| `Skip` | `skipped` | Frames skipped by the decode scheduler. | Many = decoder behind. |
| `HWbuf` | `hw_buffered` | Pictures the hardware decoder had buffered. | Above 0 for long = decoder-held latency. |
| `Lag` | `stream_lag_us/1000` | How far presentation runs behind the stream's own timing, ms. | Growing = latency building up. |
| `BW` | `video_bandwidth_kbps` | Video bandwidth received, kbps. | Far below the cap with artefacts = weak link. |
| `LagMx` | `stream_lag_max_us/1000` | Largest `Lag`, ms. | Spikes = freezes/catch-up. |
| `CTA` | `capture_to_arrival_us/1000` | Capture-to-arrival estimate from the RTP timestamps, ms (relative to the session's best). | Rising = network/console queueing. |
| `CTAMx` | `capture_to_arrival_max_us/1000` | Largest `CTA`, ms. | Spikes = Wi-Fi bursts. |
| `Q` | `q_us` | Decode-queue depth, µs of pending video. | Positive and growing = queue backing up. |
| `AQ` | `audio_queue_ms` | Audio queued for playback, ms. | Growing = audio lag. |
| `AgeMx` | `pipeline_age_max_us` | Largest pipeline age, µs. | Above ~33 000 = a frame waited two refreshes. |
| `DecLag` | `dec_lag` | Pictures held back by the decoder (-1 = unknown). Each is ~17 ms. | Above 0 for long; the decoder drain clears it at a keyframe. |
| `Resync` | `resyncs` | Resynchronisations (stream jumped forward). | Frequent = unstable stream. |
| `Gaps` | `rtp_gaps` | Gaps in the RTP sequence (lost or reordered packets). | Many = packet loss. |
| `TWCC` | `twcc_sent/rtp_ext_any` | Congestion-feedback reports sent / packets carrying the transport sequence extension. | First 0 while TWCC is on = no feedback sent. |
| `RxCPU` | `rtc_cpu_us/1000` | Time the network thread spent in WebRTC receive processing, ms. | A large share of 1000 = CPU-bound. |
| `Pick` | `display_pickup_us` | Time from a decoded picture being ready to being shown, µs. | Above ~17 000 = waited a refresh. |
| `PickMx` | `display_pickup_max_us` | Largest `Pick`, µs. | Spikes = display stalls. |
| `Decoder` | — | Always `avcdec` (Vita hardware decoder). | — |
| `Res` | `enc:` | Resolution of the received stream. | Below 960x540 = console lowered resolution. |
| `Color` | `cs:` | Colour matrix signalled in the stream (BT.709 when not signalled). | — |
| `Err` | `err:` | Decode errors since the stream started. | Rising = corrupted bitstream. |
| `UIloop` | `ui_loop_us/1000` | UI loop period, ms. | Not ~17 or jumpy = loop not locked to the display. |
| `UIwork` | `ui_work_us/1000` | UI loop work time, ms. | Close to `UIloop` = no headroom. |
| `KfReq` | `kf_req` | Keyframe requests sent. | Several per second = keyframe storm. |
| `IDR` | `idr_bytes/1024` | Keyframe data received, KB. | Large share of `BW` = bitrate spent on keyframes. |
| `RxdMax` | `rx_drain_max` | Largest batch of packets read at once by the receive thread. | Large = packets piling up before being read. |
| `Scratch` | `au_scratch` | Decoded pictures retired before display because a newer one was queued. | Many = decoder runs behind and skips ahead. |
