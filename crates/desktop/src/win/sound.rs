//! Captures what the PC plays.
use std::time::{Duration, Instant};
use twin_core::{host::Host, sound::RATE};
use windows::{Win32::{Media::Audio::*, System::Com::*}, core::Result};

const FRAME: usize = 4; // two channels of 16 bits

/// Never returns. Not having sound, or losing it, does not affect the picture.
pub fn run(host: &Host) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    loop {
        match host.status().live {
            Some(l) if host.wants_sound(l.id) => {
                if capture(host, l.id).is_err() {
                    // No sound device, or it was just unplugged.
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
            _ => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

unsafe fn speakers(all: &IMMDeviceEnumerator) -> Result<(IMMDevice, Vec<u16>)> {
    unsafe {
        let d = all.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let id = d.GetId()?;
        let name = id.as_wide().to_vec();
        CoTaskMemFree(Some(id.0.cast()));
        Ok((d, name))
    }
}

/// Runs until sound is no longer wanted or goes to another device.
fn capture(host: &Host, session: u64) -> Result<()> {
    unsafe {
        let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let (device, name) = speakers(&all)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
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
        let flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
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
            let go_on = if pcm.is_empty() { host.wants_sound(session) } else { host.push_sound(session, &pcm) };
            if !go_on {
                return Ok(());
            }
            if checked.elapsed() > Duration::from_secs(1) {
                checked = Instant::now();
                if speakers(&all)?.1 != name {
                    return Ok(());
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
