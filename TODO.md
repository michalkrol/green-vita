# TODO

Current open work (updated 2026-12-14, 0.5.40). Finished and dropped items
from the November list are summarized at the end; their details are in git
history (`git log -- TODO.md`).

## Open

1. **Device checks still pending:** Wi-Fi fully off at app start must show
   the "No Wi-Fi" screen, not crash; leaving a stream idle until the console
   screensaver must show the stall banner and a working "Reconnect stream".
2. **Button remapping + scripting** (next minor version, 0.6): per-title
   button → button table on top of the game profiles, plus recorded
   press sequences replayed on a trigger button.
3. **Out-of-home play** is untested (needs the router to hairpin the
   console's Teredo-derived address, or a relay).
4. **Home streaming over Tailscale / a VPN** (looks possible, untested).
   The Vita cannot run Tailscale or WireGuard itself (no VPN client or
   kernel tunnel in homebrew), so the tunnel lives in the network:
   - at home, a Tailscale subnet router (or a WireGuard server on the
     router) advertises the LAN with the console;
   - away, the Vita joins the Wi-Fi of a travel router (e.g. GL.iNet) that
     runs the Tailscale/WireGuard client and routes that subnet;
   - `home_console_ip` in settings.json = the console's LAN address, so ICE
     goes straight through the tunnel (sign-in and session brokering use
     Microsoft's servers as usual).
   To check: the console accepts a session from an address outside its LAN
   (it may refuse non-local Remote Play peers); WireGuard MTU (1280-1420)
   vs our RTP packet size; added latency per hop. Possible app work:
   document the setup, a settings.json key per network (home vs travel), a
   HUD hint when the path is the tunnel.

5. **Decoder hold (research, in progress, 2026-12-14).** sceAvcdec holds 5
   pictures before its first output (the H.264 maximum for 720p at level
   3.2, ~83 ms at 60 fps) although the stream signals
   `max_dec_frame_buffering` 1.
   - User-side library (`SceAvcodecUser`) = syscall wrappers only (0.5.41
     dump), so the logic is in the kernel.
   - Kernel `SceAvcodec` dumped through taiHEN (0.5.42, `kplugin/gvkdump`,
     firmware 3.65). Export `_sceAvcdecSetLowDelayModeNongameapp`
     (0x6B5D2664 -> 0x2276ebc): codec must be 0x1001, mode may hold only
     bits 2 and 4, written to the codec engine (register bits 17/18,
     mask 0x60000). Mode 0 clears them, 1 is rejected (0x80620002): exactly
     the 0.5.19/0.5.21 results. Modes 2, 4, 6 never tried.
   - 0.5.43 device test: mode 2 refused (0x80620002). The codec engine
     wrapper (`SceCodecEngineWrapper` 0x1ebce2c) passes the low-delay bits
     only when its per-process context has field +4 == 1; that is set by
     wrapper 0x1ebcd9c mode 2, reached from user space through
     `sceVideodecSetConfig(0x1001, 2)` (kernel `_sceVideodecSetConfig`,
     refused while a decoder instance exists).
   - Next: device test of `videodec_config` 2 + `low_delay_mode` 2/4/6
     (0.5.44). If none
     changes the hold, trace `_sceAvcdecDecode` (0x2280be1 -> core
     0x2278c54) to where a finished picture is held back, and patch it
     from a kernel plugin loaded by GreenVita through taiHEN.
6. **Multi-slot decoder output (future test).** Ask sceAvcdec for up to 4
   output pictures per decode call (removed experiment, drain mode 3 in
   0.5.16, never tested on device). It cannot shrink the 5-picture hold, but
   may release pictures held beyond it without the drain's keyframe request
   and 63 ms decoder restart.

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

## Done in 0.5.40

- Wi-Fi check beyond start-up: before a stream starts, and on any error
  while the Vita reports no Wi-Fi (radio off, out of range), the screen says
  "No Wi-Fi connection detected" instead of a DNS/timeout/WebRTC error (the
  raw error stays under the details).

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
