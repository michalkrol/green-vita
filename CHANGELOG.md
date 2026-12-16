# Changelog

## 0.5.47

SELECT reaches your games again, the quick menu moves to a button combo,
the PS button gets a clear on-screen timer, and the stats overlay no longer
costs frame rate or delay. Your settings carry over.

### SELECT works in games again

- **SELECT now goes straight to the game,** for as long as you hold it.
  "Hold SELECT for the scoreboard" in shooters, action menus and other
  View-button actions work. Before, SELECT doubled as the hold-to-open-menu
  gesture, so a hold never reached the game and short presses were often
  lost.
- **The quick menu opens with a button combo:** hold SELECT, then press
  START (START is not sent to the game). With *Capture PS button* on you
  can choose SELECT + PS instead in Settings → Controls. The old "hold
  SELECT for 1.5 s" gesture is gone.
- **The connecting screen shows your controls** in a large banner: the
  combo that opens the quick menu and whether the PS button is captured,
  so it is always clear how to reach the menu or the Vita home screen.

### PS button (with *Capture PS button* on)

- **A big banner with a timer while you hold PS.** It says in large
  letters what letting go does right now (Xbox guide, then the Vita home
  screen), and a bar fills to a mark in the middle, turns from Xbox green
  to PlayStation blue, and runs on towards the Vita's own quick menu.
- **More time to reach the Vita home screen:** the button now goes to the
  Vita after 0.4 s (was 0.6 s), leaving more time to let go before the
  Vita's quick menu slides down. A quick tap (under 0.35 s) still opens
  the Xbox guide.
- The description in Settings now matches what the button does: let go
  once the bar turns blue, no second press needed.

### Stats overlay

- **Full frame rate with the overlay on.** Since 0.5.46, turning on the
  overlay (FPS + bitrate or Full) dropped video to about 5 fps; so did
  turning off the hidden `direct_present` setting. Both are fixed.
- **The overlay no longer changes what it measures.** It is now drawn into
  the video by the decoder, so the stream stays on the normal low-latency
  display path instead of switching to a slower one, which added delay and
  skipped frames. The stats are drawn just after each frame appears and
  are prepared in the background, so neither the picture nor the
  controller waits for them. The text has a thin black outline instead of
  a dark panel, and changing the overlay applies right away.
- Fixed a small memory leak while the Full overlay was on.

### For people analysing sessions

- `metrics.csv` gains `hud_blit_max_us` (time to draw the overlay into a
  frame, after the frame is on screen) and `hud_build_max_us` (time to
  prepare the overlay in the background): 98 columns.
- `shown_age_us` and `pipeline_age_us` are now taken at the moment the
  frame is put on screen.

## 0.5.46

### Much less delay

- **The Vita's video decoder no longer holds frames back.** Until now the
  hardware decoder kept 5 frames queued before showing one, adding about
  85 ms between a frame arriving and it appearing on screen. GreenVita now
  switches the decoder to its low-delay mode, so each frame is shown as soon
  as it is decoded: **about 13 ms instead of 85 ms** (measured on a home
  Xbox One). On by default; nothing to install or configure.
- If you ever need the old behaviour, set `low_delay_mode` to `-1` in
  `ux0:data/xcloud-rust/settings.json`.

### For people analysing sessions

- `metrics.csv` gains `shown_age_us` and `shown_age_max_us` (96 columns):
  the time from a frame being received to it being on screen.
- How the low-delay mode was found and measured:
  `docs/DECODER-LOW-DELAY.md`.

## 0.5.40

The biggest update since 0.4.0: a cleaner picture with less delay,
a rebuilt settings page and complete translations. Your settings carry over.

### Picture and latency

- **Fewer artefacts.** When Wi-Fi drops video packets, GreenVita asks the
  Xbox to send them again and briefly holds the damaged frame until they
  arrive, instead of showing blocky smears until the next full frame.
- **Loss repair: Auto** (new default) learns how quickly resent packets
  arrive on your connection. At home it waits a few milliseconds; over the
  internet it waits longer, or not at all when resends come too late to help.
  It also asks for missing packets sooner on large frames.
- **Less delay.** The Vita's hardware decoder used to keep extra frames
  queued, adding latency that never went away. GreenVita now clears that
  queue at the next full frame, and catches up after Wi-Fi bursts instead of
  carrying the delay forward.
- **Shorter freezes after damage.** Requests for a full frame are timed
  around how the console answers them, so a damaged picture recovers faster.
- **More responsive controls.** The gamepad is read every millisecond and
  changes are sent straight away.
- **Bitrate cap now defaults to 5000 kbps**, the best fit for the Vita's
  screen and 2.4 GHz Wi-Fi. A cap you already chose is kept.
- The bitrate suggestion after sign-in only appears when it would lower
  your cap.

### Xbox Cloud Gaming

- Cloud streaming is tested again alongside home streaming.
- Congestion feedback is turned on automatically for cloud streams and off
  for home streams.

### Settings

- **Reorganised settings page**: Language, This game, Controls, Video and
  Diagnostics, with a short explanation under every option.
- **Removed options that made the picture worse** (damage policy, Smooth
  latency profile, H.264 Baseline, 16-bit colour, long repair windows).
- **Advanced options live in `settings.json`**
  (`ux0:data/xcloud-rust/settings.json`). The file lists every option from
  the first start, so you only fill in a value. If the file cannot be read,
  GreenVita keeps it as `settings.invalid.json` and starts with defaults.
  The README explains each option.
- The xCloud **region bypass** moved to `settings.json`
  (`region_bypass_ip`).
- Latency test tools are hidden unless `dev_tools` is turned on in
  `settings.json`.
- **Debug overlay** with two levels: FPS + bitrate, or full statistics.

### Languages

- **All 19 languages are complete**: every menu, setting and message is
  translated. Arabic, Korean and Turkish texts have not yet been reviewed by
  a native speaker; corrections are welcome.
- Long translations now fit their buttons and menus.
- Hints name the Vita's real buttons: hold **SELECT** for the in-stream
  menu; **PS** tap = Xbox guide, hold = Vita home screen.

### Reliability

- If Wi-Fi is off or lost, GreenVita says "No Wi-Fi connection detected"
  before starting a stream and on any error, instead of a server error.
- The error screen no longer shows empty server lines before sign-in.
