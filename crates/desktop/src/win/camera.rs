//! Shows the camera while that is allowed. It is opened for that only, so its light tells the truth.
use anyhow::{Context, Result, ensure};
use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
use std::time::Duration;
use twin_core::{host::Host, proto::Extra};
use windows::Win32::{Media::MediaFoundation::*, System::Com::*};

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// Never returns.
pub fn run(host: &Host) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_LITE);
    }
    loop {
        match host.status().live {
            Some(l) if host.wants(l.id, Extra::Camera) => {
                if let Err(e) = show(host, l.id) {
                    host.extra_failed(l.id, Extra::Camera, &format!("The camera does not work: {e:#}"));
                }
            }
            _ => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

struct Camera(IMFMediaSource);
impl Drop for Camera {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.Shutdown();
        }
    }
}

fn open() -> Result<Camera> {
    unsafe {
        let mut a = None;
        MFCreateAttributes(&mut a, 1)?;
        let a = a.context("no attributes")?;
        a.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
        let (mut list, mut n) = (std::ptr::null_mut(), 0);
        MFEnumDeviceSources(&a, &mut list, &mut n)?;
        // Taking them out of the list releases them.
        let all: Vec<_> = (0..n as usize).filter_map(|i| list.add(i).read()).collect();
        CoTaskMemFree(Some(list.cast()));
        Ok(Camera(all.first().context("none was found")?.ActivateObject()?))
    }
}

fn size(t: &IMFMediaType) -> Option<(u32, u32)> {
    let v = unsafe { t.GetUINT64(&MF_MT_FRAME_SIZE) }.ok()?;
    Some(((v >> 32) as u32, v as u32))
}

/// Runs until the camera is no longer wanted.
fn show(host: &Host, session: u64) -> Result<()> {
    unsafe {
        let camera = open()?;
        let mut a = None;
        MFCreateAttributes(&mut a, 1)?;
        let a = a.context("no attributes")?;
        // Windows converts whatever the camera sends.
        a.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        let reader = MFCreateSourceReaderFromMediaSource(&camera.0, &a)?;
        // The largest that is not needlessly large.
        let best = (0..).map_while(|i| reader.GetNativeMediaType(STREAM, i).ok()).filter_map(|t| Some((size(&t)?, t)))
            .max_by_key(|((w, h), _)| if *w <= 1280 { (*w * *h) as i64 } else { -((*w * *h) as i64) });
        if let Some((_, t)) = best {
            let _ = reader.SetCurrentMediaType(STREAM, None, &t);
        }
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        reader.SetCurrentMediaType(STREAM, None, &t)?;
        let mut errors = 0;
        while host.wants(session, Extra::Camera) {
            let (mut flags, mut sample) = (0, None);
            reader.ReadSample(STREAM, 0, None, Some(&mut flags), None, Some(&mut sample))?;
            ensure!(flags & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0) as u32 == 0, "it stopped");
            let Some(sample) = sample else {
                errors += 1;
                ensure!(errors < 200, "it sends nothing");
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            errors = 0;
            if !host.camera_ready(session) {
                continue;
            }
            let t = reader.GetCurrentMediaType(STREAM)?;
            let (w, h) = size(&t).context("no size")?;
            // Negative: the lowest line comes first.
            let stride = t.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(w as i32 * 4, |s| s as i32);
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut data, mut len) = (std::ptr::null_mut(), 0);
            buffer.Lock(&mut data, None, Some(&mut len))?;
            let jpeg = encode(std::slice::from_raw_parts(data, len as usize), w as usize, h as usize, stride);
            buffer.Unlock()?;
            host.push_camera(session, jpeg?);
        }
        let _ = reader.Flush(STREAM);
        Ok(())
    }
}

fn encode(bgrx: &[u8], w: usize, h: usize, stride: i32) -> Result<Vec<u8>> {
    let line = stride.unsigned_abs() as usize;
    ensure!(w > 0 && h > 0 && line >= w * 4 && bgrx.len() >= line * (h - 1) + w * 4, "odd picture");
    let mut rgb = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        let y = if stride < 0 { h - 1 - y } else { y };
        rgb.extend(bgrx[y * line..][..w * 4].chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]));
    }
    let mut out = vec![];
    JpegEncoder::new_with_quality(&mut out, 65).encode(&rgb, w as u32, h as u32, ExtendedColorType::Rgb8)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn pictures_are_the_right_way_up() {
        // Red above, blue below.
        let (w, h) = (32, 32);
        let px = |y| if y < h / 2 { [0, 0, 255, 0] } else { [255, 0, 0, 0] };
        let down: Vec<u8> = (0..h).flat_map(|y| px(y).repeat(w)).collect();
        let up: Vec<u8> = (0..h).rev().flat_map(|y| px(y).repeat(w)).collect();
        for (data, stride) in [(down, 128), (up, -128)] {
            let i = image::load_from_memory(&super::encode(&data, w, h, stride).unwrap()).unwrap().to_rgb8();
            let (a, b) = (i.get_pixel(5, 3).0, i.get_pixel(5, 28).0);
            assert!(a[0] > 200 && a[2] < 60 && b[2] > 200 && b[0] < 60, "{a:?} {b:?}");
        }
        assert!(super::encode(&[0; 100], w, h, 128).is_err());
    }
}
