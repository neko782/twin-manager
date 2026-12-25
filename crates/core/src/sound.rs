//! Sound: Opus, 48 kHz stereo, in pieces of 20 ms.
use anyhow::Result;

pub const RATE: u32 = 48_000;
/// Samples in one piece, both channels together.
const PIECE: usize = 960 * 2;
/// This much silence is still sent, so that sounds fade out properly.
const TAIL: u32 = 10;

pub struct Encoder {
    opus: opus::Encoder,
    rest: Vec<i16>,
    quiet: u32,
}

impl Encoder {
    pub fn new() -> Result<Self> {
        Ok(Self { opus: opus::Encoder::new(RATE, opus::Channels::Stereo, opus::Application::Audio)?, rest: vec![], quiet: TAIL })
    }

    /// Takes any amount of interleaved samples and returns the finished pieces. Silence costs nothing.
    pub fn encode(&mut self, pcm: &[i16], bps: u32) -> Result<Vec<Vec<u8>>> {
        self.opus.set_bitrate(opus::Bitrate::Bits(bps as i32))?;
        self.rest.extend_from_slice(pcm);
        let mut out = vec![];
        let whole = self.rest.len() / PIECE * PIECE;
        for p in self.rest[..whole].chunks_exact(PIECE) {
            self.quiet = if p.iter().all(|s| *s == 0) { self.quiet.saturating_add(1) } else { 0 };
            if self.quiet <= TAIL {
                out.push(self.opus.encode_vec(p, 1500)?);
            }
        }
        self.rest.drain(..whole);
        Ok(out)
    }
}

pub struct Decoder(opus::Decoder);

impl Decoder {
    pub fn new() -> Result<Self> {
        Ok(Self(opus::Decoder::new(RATE, opus::Channels::Stereo)?))
    }
    /// Interleaved samples.
    pub fn decode(&mut self, piece: &[u8]) -> Result<Vec<i16>> {
        let mut out = vec![0; 5760 * 2]; // the longest that Opus allows
        let n = self.0.decode(piece, &mut out, false)?;
        out.truncate(n * 2);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_survives_and_silence_is_free() {
        let (mut e, mut d) = (Encoder::new().unwrap(), Decoder::new().unwrap());
        assert!(e.encode(&[0; PIECE * 3], 64_000).unwrap().is_empty());
        let tone: Vec<i16> = (0..48_000).flat_map(|i| [((i as f32 * 0.0576).sin() * 8000.0) as i16, 0]).collect();
        let mut heard = vec![];
        let mut bytes = 0;
        // Capture code hands over odd amounts.
        for c in tone.chunks(1234) {
            for p in e.encode(c, 64_000).unwrap() {
                bytes += p.len();
                heard.extend(d.decode(&p).unwrap());
            }
        }
        let power = |v: &[i16], ch| v.iter().skip(ch).step_by(2).map(|s| (*s as f64).powi(2)).sum::<f64>() / (v.len() / 2) as f64;
        assert_eq!(heard.len(), tone.len() / PIECE * PIECE);
        assert!((power(&heard, 0) / power(&tone, 0) - 1.0).abs() < 0.15);
        assert!(power(&heard, 1) < power(&heard, 0) / 100.0, "channels are mixed up");
        assert!(bytes < 12_000, "{bytes}");
        assert!(e.encode(&[0; PIECE * 50], 64_000).unwrap().len() <= TAIL as usize + 1);
    }
}
