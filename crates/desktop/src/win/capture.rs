//! Captures the primary monitor.
use super::encode::Encoder;
use anyhow::{Result, bail};
use std::time::{Duration, Instant};
use twin_core::{host::Host, proto::{Codec, Frame}};
use windows::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};

const MAX_WIDTH: i32 = 1920;

struct Grabber {
    screen: HDC,
    mem: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    source: (i32, i32),
    size: (i32, i32),
}

fn screen_size() -> (i32, i32) {
    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
}

impl Grabber {
    fn new(percent: u32) -> Result<Self> {
        let source = screen_size();
        if source.0 < 16 || source.1 < 16 {
            bail!("no screen");
        }
        let w = (source.0.min(MAX_WIDTH) * percent as i32 / 100).max(160) & !1;
        let h = ((source.1 as i64 * w as i64 / source.0 as i64) as i32) & !1;
        unsafe {
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) => b,
                Err(e) => {
                    let _ = DeleteDC(mem);
                    ReleaseDC(None, screen);
                    return Err(e.into());
                }
            };
            let old = SelectObject(mem, bitmap.into());
            SetStretchBltMode(mem, HALFTONE);
            Ok(Self { screen, mem, bitmap, old, bits: bits.cast(), source, size: (w, h) })
        }
    }

    /// None when Windows refuses, e.g. on the lock screen or an administrator prompt.
    fn grab(&mut self) -> Option<&[u8]> {
        let ((sw, sh), (w, h)) = (self.source, self.size);
        unsafe {
            // Not CAPTUREBLT: Windows takes the cursor off the screen for each such copy, so it flickers.
            // Transparent windows are included without it since Windows 8.
            let ok = if (sw, sh) == (w, h) {
                BitBlt(self.mem, 0, 0, w, h, Some(self.screen), 0, 0, SRCCOPY).is_ok()
            } else {
                StretchBlt(self.mem, 0, 0, w, h, Some(self.screen), 0, 0, sw, sh, SRCCOPY).as_bool()
            };
            if !ok {
                return None;
            }
            self.cursor();
            let _ = GdiFlush();
            Some(std::slice::from_raw_parts(self.bits, w as usize * h as usize * 4))
        }
    }

    unsafe fn cursor(&self) {
        unsafe {
            let mut c = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
            if GetCursorInfo(&mut c).is_err() || c.flags != CURSOR_SHOWING {
                return;
            }
            let mut i = ICONINFO::default();
            if GetIconInfo(HICON(c.hCursor.0), &mut i).is_err() {
                return;
            }
            let x = (c.ptScreenPos.x) * self.size.0 / self.source.0 - i.xHotspot as i32;
            let y = (c.ptScreenPos.y) * self.size.1 / self.source.1 - i.yHotspot as i32;
            let _ = DrawIconEx(self.mem, x, y, HICON(c.hCursor.0), 0, 0, 0, None, DI_NORMAL);
            let _ = DeleteObject(i.hbmMask.into());
            let _ = DeleteObject(i.hbmColor.into());
        }
    }
}

impl Drop for Grabber {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.mem);
            ReleaseDC(None, self.screen);
        }
    }
}

/// Captures until the session ends. A picture is only taken when the link is ready for it, so a slow
/// link means fewer pictures, never older ones.
pub fn run(host: &Host, session: u64, hardware: &[Codec]) -> Result<()> {
    let mut state: Option<(Grabber, Encoder, Codec, u32)> = None;
    let mut last: Vec<u8> = Vec::new();
    let mut force = false;
    // Once the picture stands still, a few repeats let the encoder sharpen it.
    let mut again = 0;
    let mut taken = Instant::now();
    loop {
        let Some(plan) = host.plan(session, Duration::from_millis(50)) else { return Ok(()) };
        if plan.paused {
            last.clear(); // do not keep a copy of the screen around
            continue;
        }
        if !plan.ready {
            continue;
        }
        force |= plan.key;
        if state.as_ref().is_none_or(|(g, _, c, p)| g.source != screen_size() || *c != plan.codec || *p != plan.percent) {
            let g = Grabber::new(plan.percent)?;
            match Encoder::new(plan.codec, hardware, g.size.0 as usize, g.size.1 as usize, plan.bps) {
                Ok(e) => state = Some((g, e, plan.codec, plan.percent)),
                Err(_) if host.codec_failed(session, plan.codec) => continue,
                Err(e) => return Err(e),
            }
            force = true;
        }
        let Some((g, enc, codec, _)) = &mut state else { continue };
        enc.set_bitrate(plan.bps);
        let wait = Duration::from_millis(1000 / plan.fps as u64).saturating_sub(taken.elapsed());
        std::thread::sleep(wait);
        let idle = taken.elapsed();
        let (w, h) = (g.size.0 as u16, g.size.1 as u16);
        let Some(px) = g.grab() else {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        if last != px {
            last.clear();
            last.extend_from_slice(px);
            again = 6;
        } else if !force {
            if again == 0 || idle < Duration::from_millis(150) {
                std::thread::sleep(Duration::from_millis(15));
                continue;
            }
            again -= 1;
        }
        taken = Instant::now();
        let codec = *codec;
        match enc.encode(&last, std::mem::take(&mut force)) {
            Ok(out) => {
                for e in out {
                    if !host.push_frame(session, Frame { key: e.key, codec, width: w, height: h, data: e.data }) {
                        return Ok(());
                    }
                }
            }
            Err(_) if host.codec_failed(session, codec) => state = None,
            Err(e) => return Err(e),
        }
    }
}
