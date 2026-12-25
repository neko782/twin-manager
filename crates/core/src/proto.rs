//! Wire format inside the encrypted session: `u32 length | u8 kind | body`.
use crate::{secure::Intro, store::Device, tunnel::Relay};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const VERSION: u32 = 2;
/// Largest message a host accepts; viewers only ever send small JSON.
pub const HOST_LIMIT: usize = 16 * 1024;
/// For [`Msg::Introduced`], which grows with the number of devices.
pub const INTRODUCED_LIMIT: usize = 1024 * 1024;
pub const VIEWER_LIMIT: usize = 16 * 1024 * 1024;

/// Ordered by how small they make the same picture.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum Codec {
    H264 = 0,
    Hevc = 1,
    Av1 = 2,
}

impl Codec {
    pub fn from_u8(n: u8) -> Option<Self> {
        [Codec::H264, Codec::Hevc, Codec::Av1].into_iter().find(|c| *c as u8 == n)
    }
}

/// What can be asked for during a session besides control. All of it follows the same rules as control.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Extra {
    Microphone,
    Camera,
    Shell,
}
impl Extra {
    pub const ALL: [Extra; 3] = [Extra::Microphone, Extra::Camera, Extra::Shell];
    /// As in "is using ...".
    pub fn name(self) -> &'static str {
        match self {
            Extra::Microphone => "microphone",
            Extra::Camera => "camera",
            Extra::Shell => "commands",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Msg {
    // viewer -> host
    Hello { version: u32, name: String },
    /// Pair using the one-time code; `proof` shows knowledge of its secret.
    Pair { proof: String },
    /// `codecs` lists what the viewer decodes in hardware. H.264 always works.
    /// `relay` asks the host to continue there instead; older hosts ignore it.
    Connect {
        codecs: Vec<Codec>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relay: Option<Relay>,
        /// Shown in the prompt instead of the usual sentence; older hosts ignore it.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        message: String,
        /// The viewer can play sound. It is never sent otherwise: older viewers would not understand it.
        #[serde(default)]
        audio: bool,
        /// Only until this viewer is known there; older hosts ignore it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        intro: Option<Intro>,
        /// The viewer knows [`Extra`]. The messages about it are not sent otherwise.
        #[serde(default)]
        extras: bool,
    },
    /// The viewer could not decode this after all.
    CodecFailed { codec: Codec },
    /// One video frame was consumed; lets the host send another.
    Ack,
    Keyframe,
    RequestControl {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        message: String,
    },
    ReleaseControl,
    /// Only for what the host offers; older hosts offer nothing.
    Request {
        what: Extra,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        message: String,
    },
    Release { what: Extra },
    /// The last camera picture was consumed; the next one may come.
    CameraAck,
    /// One command at a time. The answer is any number of `Output`, then `Exit`.
    Run { id: u64, command: String },
    /// Ends the running command.
    StopRun,
    Input { e: InputEvent },
    // both ways, only through a tunnel: keeps it open and notices when it is dead
    Ping,
    // host -> viewer
    /// Everything after this goes through the tunnel the viewer asked for.
    Switch,
    PairProof { proof: String },
    Paired { name: String },
    /// Instead of `Paired`, if the code came from another viewer: its devices, and its word for this one.
    Introduced { devices: Vec<Device>, intro: Intro },
    Accepted {
        name: String,
        android: bool,
        #[serde(default)]
        offers: Vec<Extra>,
    },
    /// What can be asked for now.
    Offers { what: Vec<Extra> },
    /// It was allowed, or ended.
    Extra { what: Extra, on: bool },
    ExtraDenied { what: Extra },
    Output { id: u64, text: String },
    /// `code` is missing if the command was ended or could not start. `dir` is where the next one starts.
    Exit { id: u64, code: Option<i32>, dir: String },
    Control { on: bool },
    ControlDenied,
    Paused { on: bool },
    Ended { reason: String },
}

/// Coordinates are 0..=65535 across the shared screen.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "k", rename_all = "snake_case")]
pub enum InputEvent {
    Move { x: u16, y: u16 },
    Button { x: u16, y: u16, button: u8, down: bool },
    Wheel { x: u16, y: u16, dx: i16, dy: i16 },
    /// A full key tap with modifiers, so a dropped connection cannot leave a key held.
    Key { key: String, ctrl: bool, alt: bool, shift: bool, win: bool },
    Text { s: String },
    /// Generated on the host when control ends.
    ReleaseAll,
}

/// One encoded picture: Annex B for H.264 and HEVC, OBUs for AV1.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub key: bool,
    pub codec: Codec,
    pub width: u16,
    pub height: u16,
    pub data: Vec<u8>,
}

#[derive(Debug)]
pub enum Packet {
    Msg(Msg),
    Video(Frame),
    /// See [`crate::sound`].
    Audio(Vec<u8>),
    /// The microphone, encoded like `Audio`.
    Microphone(Vec<u8>),
    /// A JPEG picture.
    Camera(Vec<u8>),
}

pub async fn write_msg<W: AsyncWrite + Unpin>(w: &mut W, m: &Msg) -> Result<()> {
    let body = serde_json::to_vec(m)?;
    w.write_u32(body.len() as u32 + 1).await?;
    w.write_u8(0).await?;
    w.write_all(&body).await?;
    w.flush().await?;
    Ok(())
}

pub async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, f: &Frame) -> Result<()> {
    w.write_u32(f.data.len() as u32 + 7).await?;
    w.write_u8(1).await?;
    w.write_u8(f.key as u8).await?;
    w.write_u8(f.codec as u8).await?;
    w.write_u16(f.width).await?;
    w.write_u16(f.height).await?;
    w.write_all(&f.data).await?;
    w.flush().await?;
    Ok(())
}

pub const AUDIO: u8 = 2;
pub const MICROPHONE: u8 = 3;
pub const CAMERA: u8 = 4;

pub async fn write_data<W: AsyncWrite + Unpin>(w: &mut W, kind: u8, d: &[u8]) -> Result<()> {
    w.write_u32(d.len() as u32 + 1).await?;
    w.write_u8(kind).await?;
    w.write_all(d).await?;
    w.flush().await?;
    Ok(())
}

pub async fn read<R: AsyncRead + Unpin>(r: &mut R, limit: usize) -> Result<Packet> {
    let len = r.read_u32().await? as usize;
    if len == 0 || len > limit {
        bail!("invalid message length");
    }
    let mut buf = vec![0; len];
    r.read_exact(&mut buf).await?;
    match buf[0] {
        0 => Ok(Packet::Msg(serde_json::from_slice(&buf[1..])?)),
        1 if len >= 7 => Ok(Packet::Video(Frame {
            key: buf[1] != 0,
            codec: Codec::from_u8(buf[2]).ok_or_else(|| anyhow::anyhow!("unknown codec"))?,
            width: u16::from_be_bytes([buf[3], buf[4]]),
            height: u16::from_be_bytes([buf[5], buf[6]]),
            data: buf.split_off(7),
        })),
        AUDIO => Ok(Packet::Audio(buf.split_off(1))),
        MICROPHONE => Ok(Packet::Microphone(buf.split_off(1))),
        CAMERA => Ok(Packet::Camera(buf.split_off(1))),
        _ => bail!("invalid message"),
    }
}

pub async fn read_msg<R: AsyncRead + Unpin>(r: &mut R) -> Result<Msg> {
    match read(r, HOST_LIMIT).await? {
        Packet::Msg(m) => Ok(m),
        _ => bail!("unexpected data"),
    }
}
