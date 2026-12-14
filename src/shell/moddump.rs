// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Research tool (decoder hold investigation, 2026-12-14): dumps the
//! modules loaded in this process so sceAvcdec's user-side code can be read
//! offline. A module's segments are decrypted once loaded, so no external
//! decryption tool is needed for the user part of the decoder.
//!
//! Runs only when `ux0:data/xcloud-rust/dump-modules` exists (the trigger
//! is deleted after one dump). Output in `ux0:data/xcloud-rust/moddump/`:
//! `modules.txt` (every module: id, name, path, segments) and
//! `<name>-seg<i>-<vaddr>.bin` for readable segments of modules whose name
//! matches the video decoder.

const TRIGGER: &str = "ux0:data/xcloud-rust/dump-modules";
const OUT_DIR: &str = "ux0:data/xcloud-rust/moddump";

/// Names worth dumping: the AVC decoder and the video-decoder library.
fn is_decoder_module(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    ["avc", "videodec", "codec"].iter().any(|n| lower.contains(n))
}

#[cfg(target_os = "vita")]
pub(crate) fn dump_if_requested() {
    use std::fmt::Write as _;
    use vitasdk_sys::{SceKernelModuleInfo, SceUID, sceKernelGetModuleInfo, sceKernelGetModuleList};

    if std::fs::remove_file(TRIGGER).is_err() {
        return;
    }
    let _ = std::fs::create_dir_all(OUT_DIR);
    let mut report = String::new();
    let mut ids: [SceUID; 128] = [0; 128];
    let mut count: u32 = ids.len() as u32;
    // 0xFF: every module type visible to this process.
    let ret = unsafe { sceKernelGetModuleList(0xFF, ids.as_mut_ptr(), &mut count) };
    let _ = writeln!(report, "sceKernelGetModuleList ret={ret:#x} count={count}");
    for &id in ids.iter().take(count as usize) {
        let mut info: SceKernelModuleInfo = unsafe { std::mem::zeroed() };
        info.size = std::mem::size_of::<SceKernelModuleInfo>() as u32;
        let ret = unsafe { sceKernelGetModuleInfo(id, &mut info) };
        let name = c_text(&info.module_name);
        let path = c_text(&info.path);
        let _ = writeln!(report, "\nmodule {id:#x} ret={ret:#x} name={name} path={path} attr={:#x} ver={:?}", info.modattr, info.modver);
        if ret < 0 {
            continue;
        }
        for (index, segment) in info.segments.iter().enumerate() {
            if segment.vaddr.is_null() || segment.memsz == 0 {
                continue;
            }
            let _ = writeln!(
                report,
                "  seg{index} vaddr={:p} memsz={:#x} filesz={:#x} perms={:#x}",
                segment.vaddr, segment.memsz, segment.filesz, segment.perms
            );
            // ELF-style permission bits: 4 = readable. Reading an unmapped or
            // unreadable segment would crash the app, so only those.
            if is_decoder_module(&name) && segment.perms & 4 != 0 {
                let bytes = unsafe {
                    std::slice::from_raw_parts(segment.vaddr as *const u8, segment.memsz as usize)
                };
                let file = format!("{OUT_DIR}/{name}-seg{index}-{:08x}.bin", segment.vaddr as usize);
                let result = std::fs::write(&file, bytes);
                let _ = writeln!(report, "    dumped -> {file} ({result:?})");
            }
        }
    }
    let _ = std::fs::write(format!("{OUT_DIR}/modules.txt"), report);
}

#[cfg(target_os = "vita")]
fn c_text(raw: &[std::ffi::c_char]) -> String {
    let bytes: Vec<u8> = raw.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(not(target_os = "vita"))]
pub(crate) fn dump_if_requested() {}

#[cfg(test)]
mod tests {
    use super::is_decoder_module;

    #[test]
    fn matches_decoder_module_names() {
        assert!(is_decoder_module("SceAvcodecUser"));
        assert!(is_decoder_module("SceVideodecUser"));
        assert!(!is_decoder_module("SceLibKernel"));
    }
}
