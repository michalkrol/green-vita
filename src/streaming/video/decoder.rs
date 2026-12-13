//! PS Vita hardware H.264 decoder (`sceVideodec`/`sceAvcdec`).
use super::memory::{CdramBlock, release_reserved_decoder_cdram};
use super::{DecoderConfig, VideoTextureTarget};
use crate::settings::ColorProfile;
use anyhow::{Result, bail};
use std::os::raw::c_void;
use vitasdk_sys::*;

// 0.5.19 (from 0.4.3): exported by SceVideodecLowDelayUser (NID 0x6354EEFF),
// not by SceVideodecUser, whose SDK stub resolves to NULL on device. build.rs
// assembles vita-stubs/SceVideodecLowDelayUser.S under a renamed symbol.
#[cfg(target_os = "vita")]
unsafe extern "C" {
    #[link_name = "sceAvcdecSetLowDelayModeNongameapp_ld"]
    fn sceAvcdecSetLowDelayModeNongameapp(codec: SceVideodecType, mode: i32) -> i32;
}

#[cfg(target_os = "vita")]
fn set_low_delay_mode(mode: i32) -> i32 {
    unsafe { sceAvcdecSetLowDelayModeNongameapp(SCE_VIDEODEC_TYPE_HW_AVCDEC, mode) }
}

/// Host builds have no decoder library.
#[cfg(not(target_os = "vita"))]
fn set_low_delay_mode(_mode: i32) -> i32 {
    -1
}

/// Most output slots a decode call may offer (drain mode 3).
const MAX_OUTPUT_SLOTS: usize = 4;

/// Result of one `decode` call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeStatus {
    /// The decoder accepted the AU and returned no picture (`hw_buffered`).
    Parked,
    /// A picture was written to the target. `lag` = how many AUs were fed
    /// after the one whose picture this is (0 = this AU's own picture), read
    /// back from the pts tag; `None` if the decoder did not echo the tag.
    /// `extra` = older pictures handed out in the same call and overwritten
    /// (only with more than one output slot).
    Picture { lag: Option<u32>, extra: u32 },
}

// The idea of reducing the reference frames came from MattKC on his Vanilla project
// Make sure to check it out, good content :)
const AVCDEC_NUM_REF_FRAMES: u32 = 1;
// AVCDEC and SDL's Vita GXM renderer both support RGB565 natively. At 960x544 this halves the
// decoder-to-texture traffic from roughly 2 MiB to 1 MiB per frame, which matters at 60 FPS.
// RGBA8888 (ColorProfile::Rgba8888) is the optional quality mode: true 8-bit channels, no
// RGB565 dark-scene banding, at the cost of doubled per-frame decode output bandwidth.
const RGB565_BYTES_PER_PIXEL: u32 = 2;
const RGBA8888_BYTES_PER_PIXEL: u32 = 4;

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

        // 0.5.21 hidden `low_delay_mode` (< 0 = not called, default). Called
        // BEFORE sceVideodecInitLibrary, as Vita Moonlight 1.0.0 does
        // (vita_init.cpp: SetLowDelayModeNongameapp(HW_AVCDEC, 0) then
        // InitLibrary). 0.5.19 called it after init: mode 0 returned 0 but
        // the decoder still held 5 pictures; mode 1 returned 0x80620002.
        let low_delay = super::drain::LOW_DELAY_MODE.load(std::sync::atomic::Ordering::Relaxed);
        if low_delay >= 0 {
            let ret = set_low_delay_mode(low_delay);
            super::drain::LOW_DELAY_RET.store(i64::from(ret), std::sync::atomic::Ordering::Relaxed);
            super::drain::note(|| format!("low delay mode {low_delay} (before init): ret {ret:#x}"));
        }

        let init_info = SceVideodecQueryInitInfoHwAvcdec {
            size: size_of::<SceVideodecQueryInitInfoHwAvcdec>() as u32,
            horizontal: width,
            vertical: height,
            numOfRefFrames: AVCDEC_NUM_REF_FRAMES,
            numOfStreams: 1,
        };
        let ret = unsafe { sceVideodecInitLibrary(SCE_VIDEODEC_TYPE_HW_AVCDEC, &init_info) };
        if ret < 0 {
            if module_loaded {
                unsafe {
                    sceSysmoduleUnloadModule(SCE_SYSMODULE_AVCDEC);
                }
            }
            bail!("sceVideodecInitLibrary failed: {ret:#x}");
        }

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
    /// 0.5.16: pts tag of the next AU (starts at 1; 0 and 0xFFFFFFFF mean
    /// "not echoed"). The output picture carries its AU's tag, so the
    /// difference is the number of AUs parked inside the decoder.
    next_pts: u32,
}

impl HwVideoDecoder {
    pub fn new(config: DecoderConfig) -> Result<Self> {
        let (pixel_format, bytes_per_pixel) = match config.color_profile {
            ColorProfile::Rgb565 => (SCE_AVCDEC_PIXELFORMAT_RGBA565 as u32, RGB565_BYTES_PER_PIXEL),
            ColorProfile::Rgba8888 => (
                SCE_AVCDEC_PIXELFORMAT_RGBA8888 as u32,
                RGBA8888_BYTES_PER_PIXEL,
            ),
        };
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
                next_pts: 1,
            })
        }
    }

    /// Decodes one Access Unit. `Parked` if the hardware kept it without
    /// producing a picture; `Picture` carries the decoder lag read back from
    /// the pts tag (0.5.16). `slots` > 1 lets one call hand out several
    /// pictures; all go into the same buffer, oldest first, so the newest is
    /// written last and is what the buffer holds afterwards.
    pub fn decode(
        &mut self,
        access_unit: &[u8],
        direct_target: VideoTextureTarget,
        slots: usize,
    ) -> Result<DecodeStatus> {
        let slots = slots.clamp(1, MAX_OUTPUT_SLOTS);
        let pts = self.next_pts;
        self.next_pts = match self.next_pts.wrapping_add(1) {
            0 | 0xFFFF_FFFF => 1,
            next => next,
        };
        let tagged = super::drain::PTS_TAGS.load(std::sync::atomic::Ordering::Relaxed);
        let au = SceAvcdecAu {
            pts: if tagged {
                SceVideodecTimeStamp {
                    upper: 0,
                    lower: pts,
                }
            } else {
                SceVideodecTimeStamp {
                    upper: 0xFFFFFFFF,
                    lower: 0xFFFFFFFF,
                }
            },
            dts: SceVideodecTimeStamp {
                upper: 0xFFFFFFFF,
                lower: 0xFFFFFFFF,
            },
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

        let mut pictures: [SceAvcdecPicture; MAX_OUTPUT_SLOTS] =
            std::array::from_fn(|_| self.picture_template(output_ptr, output_pitch));
        let mut pointers: [*mut SceAvcdecPicture; MAX_OUTPUT_SLOTS] =
            [std::ptr::null_mut(); MAX_OUTPUT_SLOTS];
        for (slot, picture) in pointers.iter_mut().zip(pictures.iter_mut()) {
            *slot = std::ptr::from_mut(picture);
        }
        let mut array_picture = SceAvcdecArrayPicture {
            numOfOutput: 0,
            numOfElm: slots as u32,
            pPicture: pointers.as_mut_ptr(),
        };

        let ret = unsafe { sceAvcdecDecode(&self.decoder.ctrl, &au, &mut array_picture) };
        if ret < 0 {
            bail!("sceAvcdecDecode failed: {ret:#x}");
        }
        let out = array_picture.numOfOutput.min(slots as u32);
        if out == 0 {
            return Ok(DecodeStatus::Parked);
        }
        let picture = &pictures[out as usize - 1];
        let lag = if tagged {
            picture_lag(pts, picture.info.pts.upper, picture.info.pts.lower)
        } else {
            None
        };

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
        Ok(DecodeStatus::Picture {
            lag,
            extra: out - 1,
        })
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

/// 0.5.16: AUs fed after the one whose picture came out. `fed` is the tag of
/// the AU just decoded; `(upper, lower)` the tag on the output picture.
/// `None` when the decoder did not echo a tag we issued.
pub(crate) fn picture_lag(fed: u32, upper: u32, lower: u32) -> Option<u32> {
    if upper != 0 || lower == 0 || lower == 0xFFFF_FFFF {
        return None;
    }
    let lag = fed.wrapping_sub(lower);
    // Tags wrap after ~2.3 years at 60 fps; anything this large is garbage.
    (lag < 1_000_000).then_some(lag)
}

#[cfg(test)]
mod tests {
    use super::picture_lag;

    #[test]
    fn picture_lag_reads_parked_depth_and_rejects_untagged() {
        assert_eq!(picture_lag(10, 0, 10), Some(0));
        assert_eq!(picture_lag(10, 0, 3), Some(7));
        assert_eq!(picture_lag(10, 0, 0), None);
        assert_eq!(picture_lag(10, 0xFFFF_FFFF, 0xFFFF_FFFF), None);
        assert_eq!(picture_lag(10, 1, 3), None);
        assert_eq!(picture_lag(3, 0, 10), None);
    }
}

// SAFETY: the CDRAM blocks and decoder handle have no thread affinity in the underlying SCE API -
// this is only ever moved once (into `VideoDecodeWorker`'s thread), never accessed concurrently.
unsafe impl Send for HwVideoDecoder {}
