//! Video encoders: the graphics card's through Media Foundation, or OpenH264 on the processor.
use anyhow::{Context, Result, bail};
use openh264::{
    OpenH264API,
    encoder::{BitRate, Encoder as Open264, EncoderConfig, FrameRate, FrameType, UsageType},
    formats::{BgraSliceU8, YUVBuffer, YUVSource},
};
use std::{mem::ManuallyDrop, time::{Duration, Instant}};
use twin_core::proto::Codec;
use windows::{
    Win32::{
        Foundation::VARIANT_BOOL,
        Media::MediaFoundation::*,
        System::{Com::*, Variant::*},
    },
    core::{GUID, Interface},
};

pub struct Encoder {
    yuv: YUVBuffer,
    kind: Kind,
    bps: u32,
}
enum Kind {
    Hardware(Hardware),
    Software(Box<Open264>),
}
pub struct Encoded {
    pub key: bool,
    pub data: Vec<u8>,
}

/// Codecs the graphics card encodes, each proven with a few test pictures.
pub fn hardware() -> Vec<Codec> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        if MFStartup(MF_VERSION, MFSTARTUP_LITE).is_err() {
            return vec![];
        }
    }
    [Codec::Av1, Codec::Hevc, Codec::H264].into_iter().filter(|c| works(*c).is_ok()).collect()
}

fn works(c: Codec) -> Result<()> {
    let (w, h) = (640, 368);
    let mut hw = Hardware::new(c, w, h, 1_000_000)?;
    let nv12 = vec![128; w * h * 3 / 2];
    for i in 0..10 {
        if hw.encode(&nv12, i == 0)?.first().is_some_and(|e| e.key) {
            return Ok(());
        }
    }
    bail!("no output")
}

impl Encoder {
    pub fn new(codec: Codec, hardware: &[Codec], w: usize, h: usize, bps: u32) -> Result<Self> {
        let kind = if hardware.contains(&codec) { Hardware::new(codec, w, h, bps).map(Kind::Hardware) } else { Err(anyhow::anyhow!("no hardware")) };
        let kind = match kind {
            Ok(k) => k,
            Err(e) if codec != Codec::H264 => return Err(e),
            Err(_) => {
                let c = EncoderConfig::new()
                    .usage_type(UsageType::ScreenContentRealTime)
                    .bitrate(BitRate::from_bps(bps))
                    .max_frame_rate(FrameRate::from_hz(30.0))
                    .adaptive_quantization(false) // not available for screen content
                    .background_detection(false)
                    .skip_frames(false);
                Kind::Software(Box::new(Open264::with_api_config(OpenH264API::from_source(), c)?))
            }
        };
        Ok(Self { yuv: YUVBuffer::new(w, h), kind, bps })
    }

    pub fn set_bitrate(&mut self, bps: u32) {
        if bps.abs_diff(self.bps) < self.bps / 20 {
            return;
        }
        self.bps = bps;
        match &mut self.kind {
            Kind::Hardware(h) => h.set_u32(&CODECAPI_AVEncCommonMeanBitRate, bps),
            Kind::Software(e) => unsafe {
                let mut b = openh264_sys2::SBitrateInfo { iLayer: openh264_sys2::SPATIAL_LAYER_ALL, iBitrate: bps as i32 };
                e.raw_api().set_option(openh264_sys2::ENCODER_OPTION_BITRATE, (&raw mut b).cast());
            },
        }
    }

    /// Usually returns one picture; hardware may hold the first few back.
    pub fn encode(&mut self, bgra: &[u8], key: bool) -> Result<Vec<Encoded>> {
        let (w, h) = self.yuv.dimensions();
        self.yuv.read_bgra8(BgraSliceU8::new(bgra, (w, h)));
        match &mut self.kind {
            Kind::Software(e) => {
                if key {
                    e.force_intra_frame();
                }
                let out = e.encode(&self.yuv)?;
                let (key, data) = (matches!(out.frame_type(), FrameType::IDR), out.to_vec());
                Ok(if data.is_empty() { vec![] } else { vec![Encoded { key, data }] })
            }
            Kind::Hardware(e) => {
                let mut nv12 = Vec::with_capacity(w * h * 3 / 2);
                nv12.extend_from_slice(self.yuv.y());
                nv12.extend(self.yuv.u().iter().zip(self.yuv.v()).flat_map(|(u, v)| [*u, *v]));
                e.encode(&nv12, key)
            }
        }
    }
}

struct Hardware {
    codec: Codec,
    transform: IMFTransform,
    events: IMFMediaEventGenerator,
    api: Option<ICodecAPI>,
    wanted: u32,
    waiting: u32,
    started: Instant,
    last_output: Instant,
}

fn pair(a: u32, b: u32) -> u64 {
    (a as u64) << 32 | b as u64
}

impl Hardware {
    fn new(codec: Codec, w: usize, h: usize, bps: u32) -> Result<Self> {
        let subtype = match codec {
            Codec::H264 => MFVideoFormat_H264,
            Codec::Hevc => MFVideoFormat_HEVC,
            Codec::Av1 => MFVideoFormat_AV1,
        };
        unsafe {
            let want = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype };
            let (mut list, mut n) = (std::ptr::null_mut(), 0);
            MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER, None, Some(&want), &mut list, &mut n)?;
            let found: Vec<IMFActivate> = (0..n as usize).filter_map(|i| (*list.add(i)).take()).collect();
            CoTaskMemFree(Some(list as *const _));
            let mut last = anyhow::anyhow!("no hardware encoder");
            for a in found {
                match Self::open(&a, codec, subtype, w as u32, h as u32, bps) {
                    Ok(e) => return Ok(e),
                    Err(e) => last = e,
                }
            }
            Err(last)
        }
    }

    unsafe fn open(a: &IMFActivate, codec: Codec, subtype: GUID, w: u32, h: u32, bps: u32) -> Result<Self> {
        unsafe {
            let transform: IMFTransform = a.ActivateObject()?;
            let attributes = transform.GetAttributes()?;
            attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
            let events = transform.cast()?;
            let mut e = Self { codec, api: transform.cast().ok(), transform, events, wanted: 0, waiting: 0, started: Instant::now(), last_output: Instant::now() };
            // Best effort: not every driver knows every setting.
            e.set_u32(&CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_CBR.0 as u32);
            e.set_u32(&CODECAPI_AVEncCommonMeanBitRate, bps);
            e.set_u32(&CODECAPI_AVEncMPVGOPSize, 100_000);
            e.set_u32(&CODECAPI_AVEncMPVDefaultBPictureCount, 0);
            e.set(&CODECAPI_AVLowLatencyMode, VT_BOOL, VARIANT_0_0_0 { boolVal: VARIANT_BOOL(-1) });

            let common = |sub: GUID| -> windows::core::Result<IMFMediaType> {
                let t = MFCreateMediaType()?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                t.SetGUID(&MF_MT_SUBTYPE, &sub)?;
                t.SetUINT64(&MF_MT_FRAME_SIZE, pair(w, h))?;
                t.SetUINT64(&MF_MT_FRAME_RATE, pair(30, 1))?;
                t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
                t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                Ok(t)
            };
            let out = common(subtype)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, bps)?;
            e.transform.SetOutputType(0, &out, 0).context("output type")?;
            e.transform.SetInputType(0, &common(MFVideoFormat_NV12)?, 0).context("input type")?;
            e.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            e.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(e)
        }
    }

    fn set(&mut self, key: &GUID, vt: VARENUM, value: VARIANT_0_0_0) {
        let v = VARIANT { Anonymous: VARIANT_0 { Anonymous: ManuallyDrop::new(VARIANT_0_0 { vt, wReserved1: 0, wReserved2: 0, wReserved3: 0, Anonymous: value }) } };
        if let Some(a) = &self.api {
            unsafe {
                let _ = a.SetValue(key, &v);
            }
        }
    }
    fn set_u32(&mut self, key: &GUID, value: u32) {
        self.set(key, VT_UI4, VARIANT_0_0_0 { ulVal: value });
    }

    /// Handles everything the encoder has reported so far, without waiting.
    fn poll(&mut self, out: &mut Vec<Encoded>) -> Result<()> {
        loop {
            let e = match unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(e) => e,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                Err(e) => return Err(e.into()),
            };
            unsafe {
                e.GetStatus()?.ok()?;
                match MF_EVENT_TYPE(e.GetType()? as i32) {
                    t if t == METransformNeedInput => self.wanted += 1,
                    t if t == METransformHaveOutput => out.extend(self.output()?),
                    _ => {}
                }
            }
        }
    }

    unsafe fn output(&mut self) -> Result<Option<Encoded>> {
        unsafe {
            let info = self.transform.GetOutputStreamInfo(0)?;
            let own = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
            let sample = if info.dwFlags & own == 0 {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(1 << 20))?)?;
                Some(s)
            } else {
                None
            };
            let mut b = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(sample), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
            let mut status = 0;
            let r = self.transform.ProcessOutput(0, &mut b, &mut status);
            let sample = ManuallyDrop::take(&mut b[0].pSample);
            drop(ManuallyDrop::take(&mut b[0].pEvents));
            if let Err(e) = r {
                if e.code() == MF_E_TRANSFORM_STREAM_CHANGE {
                    let t = self.transform.GetOutputAvailableType(0, 0)?;
                    self.transform.SetOutputType(0, &t, 0)?;
                    return Ok(None);
                }
                return Err(e.into());
            }
            let sample = sample.context("empty output")?;
            let key = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut p, mut len) = (std::ptr::null_mut(), 0);
            buffer.Lock(&mut p, None, Some(&mut len))?;
            let mut data = std::slice::from_raw_parts(p, len as usize).to_vec();
            buffer.Unlock()?;
            if key && self.codec != Codec::Av1 && !starts_with_header(self.codec, &data) {
                let t = self.transform.GetOutputCurrentType(0)?;
                let n = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER)?;
                let mut head = vec![0; n as usize];
                t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut head, None)?;
                head.extend(data);
                data = head;
            }
            self.waiting = self.waiting.saturating_sub(1);
            self.last_output = Instant::now();
            Ok(Some(Encoded { key, data }))
        }
    }

    fn encode(&mut self, nv12: &[u8], key: bool) -> Result<Vec<Encoded>> {
        let mut out = vec![];
        let begun = Instant::now();
        while self.wanted == 0 {
            self.poll(&mut out)?;
            if begun.elapsed() > Duration::from_secs(2) {
                bail!("the encoder stopped accepting pictures");
            }
            if self.wanted == 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        unsafe {
            if key {
                self.set_u32(&CODECAPI_AVEncVideoForceKeyFrame, 1);
            }
            let buffer = MFCreateMemoryBuffer(nv12.len() as u32)?;
            let mut p = std::ptr::null_mut();
            buffer.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), p, nv12.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(nv12.len() as u32)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buffer)?;
            s.SetSampleTime(self.started.elapsed().as_nanos() as i64 / 100)?;
            s.SetSampleDuration(333_333)?;
            self.transform.ProcessInput(0, &s, 0)?;
        }
        if self.waiting == 0 {
            self.last_output = Instant::now();
        }
        self.wanted -= 1;
        self.waiting += 1;
        let begun = Instant::now();
        while out.is_empty() && begun.elapsed() < Duration::from_millis(60) {
            self.poll(&mut out)?;
            if out.is_empty() {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        if self.waiting > 8 && self.last_output.elapsed() > Duration::from_secs(2) {
            bail!("the encoder stopped producing pictures");
        }
        Ok(out)
    }
}

impl Drop for Hardware {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            if let Ok(s) = self.transform.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
        }
    }
}

/// Whether the first few NAL units include the parameters a decoder needs to begin.
fn starts_with_header(c: Codec, d: &[u8]) -> bool {
    d.windows(4).take(256).any(|w| {
        w[..3] == [0, 0, 1] && if c == Codec::H264 { w[3] & 0x1f == 7 } else { w[3] >> 1 & 0x3f == 33 }
    })
}
