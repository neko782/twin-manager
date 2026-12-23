//! Video decoding, on the graphics card when it can.
use std::ffi::{c_int, c_void};
use twin_core::proto::{Codec, Frame, Msg};

unsafe extern "C" {
    fn tm_open(codec: c_int, attempt: c_int) -> *mut c_void;
    fn tm_close(d: *mut c_void);
    fn tm_decode(d: *mut c_void, data: *const u8, len: c_int, w: *mut c_int, h: *mut c_int) -> c_int;
    fn tm_rgba(d: *mut c_void, out: *mut u8) -> c_int;
}

pub type Picture = (usize, usize, Vec<u8>);

pub struct Decoder {
    raw: *mut c_void,
    codec: Codec,
    pub hardware: bool,
    errors: u32,
}
// Used by one thread at a time; FFmpeg contexts are not tied to a thread.
unsafe impl Send for Decoder {}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { tm_close(self.raw) }
    }
}

fn sample(c: Codec) -> &'static [u8] {
    match c {
        Codec::H264 => include_bytes!("probe/h264.bin"),
        Codec::Hevc => include_bytes!("probe/hevc.bin"),
        Codec::Av1 => include_bytes!("probe/av1.bin"),
    }
}

impl Decoder {
    /// Finds hardware that really decodes a small sample, or uses the processor if allowed.
    fn new(codec: Codec, software: bool) -> Option<Self> {
        for attempt in 0..3 {
            let open = || {
                let raw = unsafe { tm_open(codec as c_int, attempt) };
                (!raw.is_null()).then_some(Self { raw, codec, hardware: true, errors: 0 })
            };
            if open().is_some_and(|mut d| matches!(d.decode(sample(codec)), Ok(Some(_)))) {
                return open();
            }
        }
        let raw = if software { unsafe { tm_open(codec as c_int, -1) } } else { std::ptr::null_mut() };
        (!raw.is_null()).then_some(Self { raw, codec, hardware: false, errors: 0 })
    }

    fn decode(&mut self, data: &[u8]) -> Result<Option<Picture>, c_int> {
        let (mut w, mut h) = (0, 0);
        match unsafe { tm_decode(self.raw, data.as_ptr(), data.len() as c_int, &mut w, &mut h) } {
            e if e < 0 => Err(e),
            0 => Ok(None),
            _ if !(1..=16384).contains(&w) || !(1..=16384).contains(&h) => Err(-1),
            _ => {
                let mut px = vec![0; w as usize * h as usize * 4];
                if unsafe { tm_rgba(self.raw, px.as_mut_ptr()) } < 0 { Err(-1) } else { Ok(Some((w as usize, h as usize, px))) }
            }
        }
    }
}

/// Codecs smaller than H.264 that this computer decodes in hardware.
pub fn hardware() -> Vec<Codec> {
    [Codec::Av1, Codec::Hevc].into_iter().filter(|c| Decoder::new(*c, false).is_some()).collect()
}

#[allow(dead_code)] // not used by the test tool
pub fn name(c: Codec) -> &'static str {
    match c {
        Codec::H264 => "H.264",
        Codec::Hevc => "HEVC",
        Codec::Av1 => "AV1",
    }
}

/// Decodes with whatever the frame needs. The error is what to tell the host.
pub fn frame(slot: &mut Option<Decoder>, f: &Frame) -> Result<Option<Picture>, Msg> {
    if slot.as_ref().is_none_or(|d| d.codec != f.codec) {
        *slot = Decoder::new(f.codec, true);
    }
    let failed = Msg::CodecFailed { codec: f.codec };
    let Some(d) = slot else { return Err(failed) };
    match d.decode(&f.data) {
        Ok(p) => {
            d.errors = 0;
            Ok(p)
        }
        Err(_) => {
            d.errors += 1;
            let hopeless = d.errors > 5;
            if hopeless {
                *slot = None;
            }
            Err(if hopeless && f.codec != Codec::H264 { failed } else { Msg::Keyframe })
        }
    }
}
