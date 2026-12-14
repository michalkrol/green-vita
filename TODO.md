# TODO

Current open work (updated 2026-12-14, 0.5.37). Finished and dropped items
from the November list are summarized at the end; their details are in git
history (`git log -- TODO.md`).

## Open

1. **Ask for resends sooner.** Missing packets are NACKed only after the
   frame's last packet (marker) or a ~12 ms wait. Cutting that wait to
   ~3 ms gives the repair window more of its budget.
2. **Hysteresis for Loss repair: Auto.** On cloud streams the adaptive
   budget flips between 0 and 45 ms around the 50 % on-time threshold.
   Switch off below 40 % and back on above 60 % instead.
3. **Re-NACK unanswered packets (cloud).** About 9 % of cloud NACKs got no
   resend (0.5.30 cloud session); one repeat NACK inside the budget may
   recover some.
4. **Robustness sweep** of `unwrap`/`expect` on session and network paths
   (SDP parsing holds most of them).
5. **Device checks still pending:** Wi-Fi fully off at app start must show
   the "No Wi-Fi" screen, not crash; leaving a stream idle until the console
   screensaver must show the stall banner and a working "Reconnect stream".
6. **Cap advisor RTT.** The sign-in link check measured a constant ~36 ms
   gateway RTT in one Wi-Fi association (2 ms from a Mac on the same
   channel), which pushes its suggested cap down. Re-measure after sign-in
   or with UDP.
7. **Gamepad button mapping page** (idea): per-title button → button table
   on top of the existing game profiles.
8. **Out-of-home play** is untested (needs the router to hairpin the
   console's Teredo-derived address, or a relay).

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
