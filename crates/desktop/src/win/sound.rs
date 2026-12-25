//! Captures what the PC plays, and the microphone while that is allowed.
use std::time::{Duration, Instant};
use twin_core::{host::Host, proto::Extra, sound::RATE};
use windows::{Win32::{Media::Audio::*, System::Com::*}, core::Result};

const FRAME: usize = 4; // two channels of 16 bits

/// Never returns. Not having sound, or losing it, does not affect the picture.
pub fn run(host: &Host, microphone: bool) {
    let wanted = |id| if microphone { host.wants(id, Extra::Microphone) } else { host.wants_sound(id) };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    loop {
        match host.status().live {
            Some(l) if wanted(l.id) => {
                if capture(host, l.id, microphone, &wanted).is_err() {
                    // No sound device, or it was just unplugged.
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
            _ => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

unsafe fn device(all: &IMMDeviceEnumerator, microphone: bool) -> Result<(IMMDevice, Vec<u16>)> {
    unsafe {
        let d = all.GetDefaultAudioEndpoint(if microphone { eCapture } else { eRender }, eConsole)?;
        let id = d.GetId()?;
        let name = id.as_wide().to_vec();
        CoTaskMemFree(Some(id.0.cast()));
        Ok((d, name))
    }
}

/// Runs until sound is no longer wanted or goes to another device.
fn capture(host: &Host, session: u64, microphone: bool, wanted: &dyn Fn(u64) -> bool) -> Result<()> {
    unsafe {
        let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let (from, name) = device(&all, microphone)?;
        let client: IAudioClient = from.Activate(CLSCTX_ALL, None)?;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * FRAME as u32,
            nBlockAlign: FRAME as u16,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        // Windows converts from whatever the device uses.
        let flags = if microphone { 0 } else { AUDCLNT_STREAMFLAGS_LOOPBACK } | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &format, None)?; // 0.2 s
        let sound: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        let mut checked = Instant::now();
        let mut pcm: Vec<i16> = vec![];
        loop {
            pcm.clear();
            while sound.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                sound.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let n = frames as usize * 2;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    pcm.resize(pcm.len() + n, 0);
                } else {
                    pcm.extend(std::slice::from_raw_parts(data, n * 2).chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
                }
                sound.ReleaseBuffer(frames)?;
            }
            let go_on = match (pcm.is_empty(), microphone) {
                (true, _) => wanted(session),
                (_, true) => host.push_microphone(session, &pcm),
                (_, false) => host.push_sound(session, &pcm),
            };
            if !go_on {
                return Ok(());
            }
            if checked.elapsed() > Duration::from_secs(1) {
                checked = Instant::now();
                if device(&all, microphone)?.1 != name {
                    return Ok(());
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
