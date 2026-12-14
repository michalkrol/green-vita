# TODO

Current open work (updated 2026-12-14, 0.5.39). Finished and dropped items
from the November list are summarized at the end; their details are in git
history (`git log -- TODO.md`).

## Open

1. **Device checks still pending:** Wi-Fi fully off at app start must show
   the "No Wi-Fi" screen, not crash; leaving a stream idle until the console
   screensaver must show the stall banner and a working "Reconnect stream".
2. **Gamepad button mapping page** (idea): per-title button → button table
   on top of the existing game profiles.
3. **Out-of-home play** is untested (needs the router to hairpin the
   console's Teredo-derived address, or a relay).

## Done in 0.5.39

- Earlier NACK: a hole inside a still-arriving frame is NACKed once it has
  lasted 4 ms (reorders arrive within ~3 ms), instead of at the frame's
  last packet. CSV `early_nacks`.
- Loss repair Auto: hysteresis on the cut-off (off below 40 % of repairs in
  time, back on above 60 %).
- Cap advisor: the banner shows only when its suggestion lowers the current
  cap. RTT alone lowers a suggestion only when the download test fails, so
  the constant-36 ms RTT question no longer drives the advice.
- Robustness: no `unwrap`/`expect` on session/network paths depends on
  network data; the guarded ones were rewritten without panics.
- Dropped: a second NACK for cloud. Cloud repairs take ~60 ms, longer than
  the 45 ms maximum hold, so a repeat request cannot land in time.

## Done or dropped (November list)

- fps wiring: dropped. The offer always asks for 60 fps; the console
  ignores `a=framerate` anyway.
- REMB (safe-ceiling and descent): removed; static `b=AS` cap plus the
  console's own congestion control is the stable setup.
- RGBA8888 / RGB565 colour profiles and dither: removed. Decoding is
  RGBA8888 only.
- H.264 High: offered first since 0.5.30, but every console and xCloud
  server answers Constrained Baseline (`42e020`).
- Documentation of HUD fields, CSV columns and settings: `docs/` and the
  README.
- Mini debug overlay (FPS + bitrate, top-right): done.
- Wi-Fi check before sign-in and the link check with a suggested cap: done.
- In-stream menu and PS button: done (SELECT held 1.5 s opens the menu; PS
  tap = Xbox guide, hold = Vita home; "Quit app" in the menu).
- Mid-stream settings: bitrate cap and codec stay next-stream only (SDP);
  Loss repair applies live.
- i18n: every string translated in all 19 language files; a test fails if
  a file lacks or adds a key.
- Latency profile / damage policies / micro jitter-buffer settings:
  removed; Loss repair (Auto/Off) replaced them.
- Errors: classified, localized messages ("Stream ended by the console",
  sign-in, network, DNS…), raw text kept under "Technical details".
- Idle stall: detection after 20 s without frames, one guide-button wake,
  then the stall banner with "Reconnect stream".
