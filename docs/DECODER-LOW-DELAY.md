# Decoder low-delay mode

Since 0.5.46 GreenVita puts the Vita's hardware H.264 decoder (sceAvcdec) in
its low-delay mode. The decoder then hands out each picture as soon as it is
decoded, instead of holding 5 pictures back. This removes about 72 ms of delay
from every frame.

**Requirements:** none beyond what GreenVita already needs. Both calls are
ordinary user-mode functions of the system decoder library. **taiHEN is not
needed to run it.** taiHEN was only needed for the research tool that found
it (see "How it was found" below).

## What changes

| | Low delay off (`low_delay_mode` -1) | Low delay on (`low_delay_mode` 2, default) |
|---|---|---|
| Pictures held by the decoder | 5 (up to 24 after the start-up burst, until the drain) | 1 |
| Frame fully received -> on screen (median) | 85.4 ms | 13.5 ms |
| Same, slowest 10 % of seconds | 96.9 ms | 16.4 ms |
| Worst frame of the session | 172 ms | 55 ms |
| Time per `sceAvcdecDecode` call | ~2.3 ms | ~13.3 ms |
| Frame rate (median / slowest 5 % of seconds) | 60 / 57 | 60 / 59 |

A/B of 2026-12-14, home Xbox One, same spot, 0.5.45, sessions back to back
(`metrics-archive/*0.5.45-lowdelay-*` in the parent repo). "Received -> on
screen" is the CSV column `shown_age_us`: every access unit is tagged in its
`pts`, the decoder echoes the tag on the picture it outputs, so the time is
measured for the picture actually shown.

**Cost.** Each decode call now waits for its picture (~13.3 ms), so the
decoder can catch up at about 75 fps instead of several hundred. A small
backlog (2-6 frames) takes ~0.4-0.6 s to clear instead of ~0.1-0.2 s; even
then the delay is below low-delay-off at rest. Large bursts are unaffected:
a decode-queue overflow (more than 6 frames) still drops the backlog and
waits for a fresh keyframe.

## How it is applied

`src/streaming/video/decoder.rs`, at every decoder library start:

1. `sceVideodecSetConfig(SCE_VIDEODEC_TYPE_HW_AVCDEC, 2)` before
   `sceVideodecInitLibrary` (setting `videodec_config`).
2. `sceAvcdecSetLowDelayModeNongameapp(SCE_VIDEODEC_TYPE_HW_AVCDEC, 2)`
   after it, before the decoder is created (setting `low_delay_mode`).

Neither function is in the VitaSDK stubs; `vita-stubs/SceVideodecLowDelayUser.S`
(assembled by `build.rs`) imports them:

| Function | Library (NID) | Function NID |
|---|---|---|
| `sceAvcdecSetLowDelayModeNongameapp` | SceVideodecLowDelayUser (0x6354EEFF) | 0xD57F82C1 |
| `sceVideodecSetConfig` | SceVideodecUser (0x163C3727) | 0x9B871779 |

Both results are logged to `ux0:data/xcloud-rust/decoder-drain.txt`
(`videodec config 2: ret 0x0`, `low delay mode 2: ret 0x0`). If either call
fails, the decoder runs as before (5 held pictures); nothing else depends on
it. With low delay accepted, the drain's floor may go down to 1 picture.

Modes: the kernel accepts only flag bits 2 and 4. `2` = immediate output;
`6` measured identical to `2`; `4` only shrinks the start-up hold to 2 and
pictures still pile up (median 3, peak 6). `0` clears the flags, `1` is
rejected (0x80620002).

## Why earlier attempts failed

0.5.19 and 0.5.21 called the low-delay function with modes 0 and 1, the
values Vita Moonlight uses. 0 means "no flags" and 1 is invalid, so both did
nothing. 0.5.43 tried 2 and was refused (0x80620002): the codec engine only
accepts low-delay flags after `sceVideodecSetConfig(.., 2)`, and only while
no decoder instance exists.

## How it was found (firmware 3.65)

The user-side library `SceAvcodecUser` (`os0:us/avcodec_us.suprx`) is only
syscall wrappers, so the logic lives in kernel modules. Kernel addresses
below are from one boot of a 3.65 unit (`SceAvcodec` seg0 at 0x02260000,
`SceCodecEngineWrapper` seg0 at 0x01eb0000) and move between boots.

- `SceAvcodec` export `_sceAvcdecSetLowDelayModeNongameapp` (NID 0x6B5D2664)
  -> 0x2276ebc: codec must be 0x1001; mode may hold only bits 2 and 4; they
  are passed as `mode << 16` with mask 0x60000 to `SceCodecEngineWrapper`
  NID 0x62996F94 (0x1ebce2c).
- That wrapper allows the 0x60000 bits only when its per-process context
  (process-local storage, 0x78c bytes) has field +4 == 1, else returns
  0x80620101, which `SceAvcodec` maps to 0x80620002. It also refuses
  (0x80620106) while a decoder instance exists.
- Field +4 is set by wrapper NID 0x86861877 (0x1ebcd9c): mode 2 -> 1,
  mode 1 -> 0. `SceAvcodec` calls it from `_sceVideodecSetConfig`
  (syscall export NID 0x89324E23 -> 0x226fc34), which any app can call.

### Research tooling (removed, in git history)

The modules were read with two tools, removed in 0.5.46 because GreenVita
does not need them to run:

- **User-module dump** (0.5.41, commit 79b1b00, `src/shell/moddump.rs`): on a
  trigger file `ux0:data/xcloud-rust/dump-modules`, writes the segments of
  the decoder modules loaded in GreenVita's own process (decrypted in memory)
  to `ux0:data/xcloud-rust/moddump/`.
- **Kernel-module dump** (0.5.42, commit 6f60e72, `kplugin/gvkdump.c`): a
  read-only kernel module that saves the kernel's decoder modules
  (`SceAvcodec`, `SceCodecEngineWrapper`, ...) to the same folder.
  **Needs taiHEN** (HENkaku/h-encore with taiHEN, as on any homebrew-capable
  Vita) and GreenVita built as unsafe homebrew (no `-s` in
  `vita_make_fself_flags`, the default here). GreenVita loads it with
  `taiLoadStartKernelModuleForUser` from `ux0:data/xcloud-rust/gvkdump.skprx`
  and unloads it right after; nothing is added to `ur0:tai/config.txt`, so a
  crash only reboots the Vita. Kernel functions are resolved by NID at run
  time (3.60 table, then 3.63+), so one build works on both firmware lines.
  Build: `docker run --rm -v "$PWD/kplugin":/k -w /k
  ghcr.io/vita-rust/vitasdk-rs:latest bash -lc ./build.sh`.

To bring them back: `git show 6f60e72` and `git show 79b1b00` (or check out
`kplugin/` and `src/shell/moddump.rs` from c1451ef), re-add
`SceKernelModulemgr_stub` to the vitasdk-sys features, and call
`crate::shell::moddump::dump_if_requested()` after `sceVideodecInitLibrary`.
The dumps were disassembled with Capstone (Thumb-2); export tables were
found by scanning the segments for `sce_module_exports` entries.
