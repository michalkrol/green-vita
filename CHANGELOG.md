# Changelog

## 0.5.47

### SELECT works in games again

- **SELECT now goes straight to the game,** for as long as you hold it.
  "Hold SELECT for the scoreboard" in shooters, action menus and other
  View-button actions work. Before, SELECT was held back as the menu
  gesture, so a hold never reached the game and a short press often got
  lost.
- **The quick menu opens with a button combo:** hold SELECT, then press
  START. With *Capture PS button* on you can pick SELECT + PS instead in
  Settings → Controls (then SELECT + START goes to the game).
- **The connecting screen shows your controls:** the combo that opens the
  quick menu and whether the PS button is captured, so it is clear how to
  get back to the menu or to the Vita home screen.
- **Holding PS shows a big banner with a timer:** while you hold the
  button it says in large letters what letting go does right now (Xbox
  guide, then the Vita home screen), and a bar fills up to the switch
  point in the middle of the screen, changes colour, and runs on to the
  Vita's own quick menu.
- **More time to reach the Vita home screen:** the PS button is handed to
  the Vita after 0.4 s instead of 0.6 s, so there is more time to let go
  before the Vita's own quick menu slides down. A quick tap (under 0.35 s)
  still opens the Xbox guide.

### Video

- **Full frame rate with the on-screen stats overlay again.** With the
  overlay (or a menu) on screen, video dropped to about 5 fps since
  0.5.46: the low-delay decoder takes longer per frame, and this display
  path still waited for each frame to be shown before decoding the next.
- **The stats overlay no longer changes what it measures.** Both overlays
  (FPS + bitrate, and Full) are now drawn into the video frames by the
  decoder, so the stream stays on the normal low-latency display path
  instead of switching to the slower one. With the overlay on you see the
  same frame rate and delay as with it off; before, it showed 40-50 fps
  because the slower path skipped frames. The stats are drawn just after
  each frame appears and prepared in the background, so the picture and
  the controller never wait for them. The text has a thin black outline
  instead of the dark panel. Changing the overlay applies right away.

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
