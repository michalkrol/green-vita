//! PS Vita hardware H.264 decoder (`sceVideodec`/`sceAvcdec`).
use super::memory::{CdramBlock, release_reserved_decoder_cdram};
use super::{DecoderConfig, VideoTextureTarget};
use anyhow::{Result, bail};
use std::os::raw::c_void;
use vitasdk_sys::*;

/// Result of one `decode` call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeStatus {
    /// The decoder accepted the AU and returned no picture (`hw_buffered`).
    Parked,
    /// A picture was written to the target.
    Picture,
}

// The idea of reducing the reference frames came from MattKC on his Vanilla project
// Make sure to check it out, good content :)
const AVCDEC_NUM_REF_FRAMES: u32 = 1;
// Output is always RGBA8888: the direct-present framebuffer is A8B8G8R8, and
// RGB565 showed dark-scene banding (the RGB565 option was removed 2026-12-14).
const RGBA8888_BYTES_PER_PIXEL: u32 = 4;

// sceAvcdecSetLowDelayModeNongameapp is exported by SceVideodecLowDelayUser
// (NID 0x6354EEFF), not the SceVideodecUser library the SDK stub imports
// from; build.rs assembles vita-stubs/SceVideodecLowDelayUser.S under a
// renamed symbol. Kernel side (SceAvcodec, 3.65, read 2026-12-14): codec
// must be 0x1001; mode may hold only bits 2 and 4, which are written to the
// codec engine (register bits 17/18).
#[cfg(target_os = "vita")]
unsafe extern "C" {
    #[link_name = "sceAvcdecSetLowDelayModeNongameapp_ld"]
    fn sceAvcdecSetLowDelayModeNongameapp(codec: SceVideodecType, mode: i32) -> i32;
    #[link_name = "sceVideodecSetConfig_ld"]
    fn sceVideodecSetConfig(codec: SceVideodecType, mode: i32) -> i32;
}

/// Kernel `_sceVideodecSetConfig` (3.65): codec 0x1001, refused while a
/// decoder instance exists; mode 2 lets the low-delay flags through.
fn apply_videodec_config() {
    let mode = super::drain::VIDEODEC_CONFIG.load(std::sync::atomic::Ordering::Relaxed);
    if mode < 0 {
        return;
    }
    #[cfg(target_os = "vita")]
    let ret = unsafe { sceVideodecSetConfig(SCE_VIDEODEC_TYPE_HW_AVCDEC, mode) };
    #[cfg(not(target_os = "vita"))]
    let ret = 0;
    eprintln!("videodec config {mode}: ret {ret:#x}");
    super::drain::note_session_fact(format!("videodec config {mode}: ret {ret:#x}"));
}

fn apply_low_delay_mode() {
    let mode = super::drain::LOW_DELAY_MODE.load(std::sync::atomic::Ordering::Relaxed);
    super::drain::LOW_DELAY_ACTIVE.store(false, std::sync::atomic::Ordering::Relaxed);
    if mode < 0 {
        return;
    }
    #[cfg(target_os = "vita")]
    let ret = unsafe { sceAvcdecSetLowDelayModeNongameapp(SCE_VIDEODEC_TYPE_HW_AVCDEC, mode) };
    #[cfg(not(target_os = "vita"))]
    let ret = 0;
    super::drain::LOW_DELAY_ACTIVE.store(ret == 0 && mode > 0, std::sync::atomic::Ordering::Relaxed);
    eprintln!("low delay mode {mode}: ret {ret:#x}");
    super::drain::note_session_fact(format!("low delay mode {mode}: ret {ret:#x}"));
}

struct AvcdecLibrary {
    module_loaded: bool,
}

impl AvcdecLibrary {
    fn initialize(width: u32, height: u32) -> Result<Self> {
        let module_loaded = unsafe {
            let loaded_before = sceSysmoduleIsLoaded(SCE_SYSMODULE_AVCDEC);
            let ret = sceSysmoduleLoadModule(SCE_SYSMODULE_AVCDEC);
            if ret >= 0 {
                true
            } else if ret as u32 == SCE_SYSMODULE_ERROR_INVALID_VALUE {
                eprintln!(
                    "sceSysmoduleLoadModule(SCE_SYSMODULE_AVCDEC=0x{SCE_SYSMODULE_AVCDEC:x}) returned {ret:#x}; continuing with SceVideodec imports; is_loaded_before={loaded_before:#x}",
                );
                false
            } else {
                bail!(
                    "sceSysmoduleLoadModule(SCE_SYSMODULE_AVCDEC=0x{SCE_SYSMODULE_AVCDEC:x}) failed: {ret:#x}; is_loaded_before={loaded_before:#x}",
                );
            }
        };

        let init_info = SceVideodecQueryInitInfoHwAvcdec {
            size: size_of::<SceVideodecQueryInitInfoHwAvcdec>() as u32,
            horizontal: width,
            vertical: height,
            numOfRefFrames: AVCDEC_NUM_REF_FRAMES,
            numOfStreams: 1,
        };
        apply_videodec_config();
        let ret = unsafe { sceVideodecInitLibrary(SCE_VIDEODEC_TYPE_HW_AVCDEC, &init_info) };
        if ret < 0 {
            if module_loaded {
                unsafe {
                    sceSysmoduleUnloadModule(SCE_SYSMODULE_AVCDEC);
                }
            }
            bail!("sceVideodecInitLibrary failed: {ret:#x}");
        }
        // Decoder-hold research: the decoder's modules are loaded now.
        crate::shell::moddump::dump_if_requested();
        apply_low_delay_mode();

        Ok(Self { module_loaded })
    }
}

impl Drop for AvcdecLibrary {
    fn drop(&mut self) {
        unsafe {
            sceVideodecTermLibrary(SCE_VIDEODEC_TYPE_HW_AVCDEC);
            if self.module_loaded {
                sceSysmoduleUnloadModule(SCE_SYSMODULE_AVCDEC);
            }
        }
    }
}

struct AvcdecDecoder {
    ctrl: SceAvcdecCtrl,
    /// False between a delete and a successful re-create (0.5.18 restart),
    /// so drop never deletes a handle twice.
    live: bool,
}

impl AvcdecDecoder {
    fn delete(&mut self) {
        if self.live {
            self.live = false;
            unsafe {
                sceAvcdecDeleteDecoder(&mut self.ctrl);
            }
        }
    }
}

impl Drop for AvcdecDecoder {
    fn drop(&mut self) {
        self.delete();
    }
}

pub struct HwVideoDecoder {
    decoder: AvcdecDecoder,
    /// Creation parameters, reused by `restart_in_place`.
    query: SceAvcdecQueryDecoderInfo,
    _frame_memory: CdramBlock,
    _library: AvcdecLibrary,
    width: u32,
    height: u32,
    /// `SceAvcdecPixelFormat` written into the direct texture
    /// (`SCE_AVCDEC_PIXELFORMAT_RGBA565` or `..._RGBA8888`).
    pixel_format: u32,
    /// Bytes per output pixel; divides the SDL texture byte pitch into the
    /// pixel pitch the decoder expects on `framePitch`.
    bytes_per_pixel: u32,
    /// 0.5.45: frame-origin tags. Each AU carries `pts.lower` = a tag; the
    /// output picture echoes its own AU's tag, so the time the shown picture's
    /// AU was received is known even when the decoder holds pictures back.
    origins: OriginTags,
}

/// Ring of (tag, AU queued time); the decoder holds at most ~24 pictures.
pub(crate) struct OriginTags {
    next_tag: u32,
    pending: Option<std::time::Instant>,
    ring: [(u32, Option<std::time::Instant>); ORIGIN_RING],
    /// Origin of the last picture returned by `decode`.
    last_output: Option<std::time::Instant>,
}

const ORIGIN_RING: usize = 64;

impl OriginTags {
    pub(crate) fn new() -> Self {
        Self { next_tag: 1, pending: None, ring: [(0, None); ORIGIN_RING], last_output: None }
    }

    /// Tag for the next AU, recording its origin.
    pub(crate) fn issue(&mut self) -> u32 {
        let tag = self.next_tag;
        // 0 and 0xFFFFFFFF are never issued (0xFFFFFFFF = "no timestamp").
        self.next_tag = match tag.wrapping_add(1) {
            0 | 0xFFFF_FFFF => 1,
            next => next,
        };
        self.ring[tag as usize % ORIGIN_RING] = (tag, self.pending.take());
        tag
    }

    /// Records the origin of the picture that came out with `tag`.
    pub(crate) fn resolve(&mut self, tag: u32) {
        let (stored, origin) = self.ring[tag as usize % ORIGIN_RING];
        self.last_output = if stored == tag { origin } else { None };
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::new();
    }
}

impl HwVideoDecoder {
    /// Time the next AU was received (queued for decode); see `origins`.
    pub fn set_next_origin(&mut self, queued_at: std::time::Instant) {
        self.origins.pending = Some(queued_at);
    }

    /// When the AU of the last returned picture was received; `None` if the
    /// decoder did not echo the tag.
    pub fn last_output_origin(&self) -> Option<std::time::Instant> {
        self.origins.last_output
    }

    pub fn new(config: DecoderConfig) -> Result<Self> {
        let (pixel_format, bytes_per_pixel) =
            (SCE_AVCDEC_PIXELFORMAT_RGBA8888 as u32, RGBA8888_BYTES_PER_PIXEL);
        unsafe {
            let library = AvcdecLibrary::initialize(config.decode_width, config.decode_height)?;

            let query = SceAvcdecQueryDecoderInfo {
                horizontal: config.decode_width,
                vertical: config.decode_height,
                numOfRefFrames: AVCDEC_NUM_REF_FRAMES,
            };
            let mut decoder_info = SceAvcdecDecoderInfo { frameMemSize: 0 };
            let ret = sceAvcdecQueryDecoderMemSize(
                SCE_VIDEODEC_TYPE_HW_AVCDEC,
                &query,
                &mut decoder_info,
            );
            if ret < 0 {
                bail!("sceAvcdecQueryDecoderMemSize failed: {ret:#x}");
            }
            release_reserved_decoder_cdram();
            let frame_memory =
                CdramBlock::allocate("xcloud_hw_video_frame", decoder_info.frameMemSize)?;
            let mut decoder_control = SceAvcdecCtrl {
                handle: 0,
                frameBuf: SceAvcdecBuf {
                    pBuf: frame_memory.ptr.cast(),
                    size: decoder_info.frameMemSize,
                },
            };
            let ret =
                sceAvcdecCreateDecoder(SCE_VIDEODEC_TYPE_HW_AVCDEC, &mut decoder_control, &query);
            if ret < 0 {
                bail!("sceAvcdecCreateDecoder failed: {ret:#x}");
            }
            let decoder = AvcdecDecoder {
                ctrl: decoder_control,
                live: true,
            };

            Ok(Self {
                decoder,
                query,
                _frame_memory: frame_memory,
                _library: library,
                width: config.output_width,
                height: config.output_height,
                pixel_format,
                bytes_per_pixel,
                origins: OriginTags::new(),
            })
        }
    }

    /// Decodes one Access Unit into `direct_target`. `Parked` if the hardware
    /// kept it without producing a picture (sceAvcdec hands out at most one
    /// picture per call, so a parked picture stays parked until the decoder
    /// is restarted -- see `drain`).
    pub fn decode(
        &mut self,
        access_unit: &[u8],
        direct_target: VideoTextureTarget,
    ) -> Result<DecodeStatus> {
        let no_timestamp = SceVideodecTimeStamp {
            upper: 0xFFFFFFFF,
            lower: 0xFFFFFFFF,
        };
        let tag = self.origins.issue();
        let au = SceAvcdecAu {
            pts: SceVideodecTimeStamp { upper: 0, lower: tag },
            dts: no_timestamp,
            es: SceAvcdecBuf {
                pBuf: access_unit.as_ptr() as *mut c_void,
                size: access_unit.len() as u32,
            },
        };

        let output_ptr = direct_target.ptr as *mut u8;
        let output_pitch = direct_target.pitch / self.bytes_per_pixel;
        let output_capacity = direct_target.capacity;
        if output_pitch < self.width {
            bail!(
                "direct video texture pitch {output_pitch} is smaller than {}",
                self.width
            );
        }

        let mut picture = self.picture_template(output_ptr, output_pitch);
        let mut picture_ptr = std::ptr::from_mut(&mut picture);
        let mut array_picture = SceAvcdecArrayPicture {
            numOfOutput: 0,
            numOfElm: 1,
            pPicture: &mut picture_ptr,
        };

        let ret = unsafe { sceAvcdecDecode(&self.decoder.ctrl, &au, &mut array_picture) };
        if ret < 0 {
            bail!("sceAvcdecDecode failed: {ret:#x}");
        }
        if array_picture.numOfOutput == 0 {
            return Ok(DecodeStatus::Parked);
        }
        if picture.info.pts.upper == 0 {
            self.origins.resolve(picture.info.pts.lower);
        } else {
            self.origins.last_output = None;
        }

        // `framePitch` is in pixels. Validate the complete byte size before trusting the
        // decoder-provided pitch to write into the SDL texture.
        let row_bytes = picture
            .frame
            .framePitch
            .checked_mul(self.bytes_per_pixel)
            .ok_or_else(|| {
                anyhow::anyhow!("video frame pitch overflow: {}", picture.frame.framePitch)
            })?;
        let output_len = row_bytes.checked_mul(self.height).ok_or_else(|| {
            anyhow::anyhow!("video output size overflow: {row_bytes} * {}", self.height)
        })?;
        if output_len > output_capacity {
            bail!(
                "sceAvcdecDecode produced pitch requiring {output_len} bytes, but output buffer has {} bytes",
                output_capacity
            );
        }
        Ok(DecodeStatus::Picture)
    }

    /// 0.5.18: empties the decoder by deleting and recreating only its
    /// handle on the same frame memory (the library and the CDRAM block stay;
    /// the full rebuild took ~208 ms on device, sceAvcdecDecodeStop fails with
    /// 0x80620002). The next AU fed must be an IDR. On error the handle is
    /// gone and the caller must drop this decoder.
    pub fn restart_in_place(&mut self) -> Result<()> {
        self.decoder.delete();
        let mut control = SceAvcdecCtrl {
            handle: 0,
            frameBuf: self.decoder.ctrl.frameBuf,
        };
        let ret = unsafe {
            sceAvcdecCreateDecoder(SCE_VIDEODEC_TYPE_HW_AVCDEC, &mut control, &self.query)
        };
        if ret < 0 {
            bail!("sceAvcdecCreateDecoder (restart) failed: {ret:#x}");
        }
        self.decoder.ctrl = control;
        self.decoder.live = true;
        self.origins.clear();
        Ok(())
    }

    fn picture_template(&self, output_ptr: *mut u8, output_pitch: u32) -> SceAvcdecPicture {
        SceAvcdecPicture {
            size: size_of::<SceAvcdecPicture>() as u32,
            frame: SceAvcdecFrame {
                pixelType: self.pixel_format,
                framePitch: output_pitch,
                frameWidth: self.width,
                frameHeight: self.height,
                horizontalSize: self.width,
                verticalSize: self.height,
                frameCropLeftOffset: 0,
                frameCropRightOffset: 0,
                frameCropTopOffset: 0,
                frameCropBottomOffset: 0,
                opt: SceAvcdecFrameOption {
                    rgba: SceAvcdecFrameOptionRGBA {
                        alpha: 0xff,
                        cscCoefficient: 0,
                        reserved: [0; 14],
                    },
                },
                pPicture: [output_ptr.cast(), std::ptr::null_mut()],
            },
            // SAFETY: plain C struct; all-zero is a valid "no info" value.
            info: unsafe { std::mem::zeroed() },
        }
    }
}

// SAFETY: the CDRAM blocks and decoder handle have no thread affinity in the underlying SCE API -
// this is only ever moved once (into `VideoDecodeWorker`'s thread), never accessed concurrently.
unsafe impl Send for HwVideoDecoder {}
