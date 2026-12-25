//! Plays the other device's sound (Linux).
use anyhow::{Context, Result};
use cpal::{BufferSize, StreamConfig, traits::{DeviceTrait, HostTrait, StreamTrait}};
use std::{collections::VecDeque, sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}};
use twin_core::sound::RATE;

/// Samples of both channels in a millisecond.
const MS: usize = RATE as usize / 1000 * 2;
/// Collected before playing, against small gaps.
const START: usize = 60 * MS;
/// With more than this waiting, the oldest is dropped: sound must not fall behind the picture.
const MOST: usize = 220 * MS;

#[derive(Default)]
struct Queue {
    samples: VecDeque<i16>,
    playing: bool,
}

impl Queue {
    fn add(&mut self, pcm: &[i16]) {
        self.samples.extend(pcm);
        if self.samples.len() > MOST {
            // Whole pairs, or the channels would swap.
            let extra = (self.samples.len() - START) & !1;
            self.samples.drain(..extra);
        }
    }
    fn fill(&mut self, out: &mut [i16]) {
        self.playing = if self.playing { !self.samples.is_empty() } else { self.samples.len() >= START };
        for o in out {
            *o = if self.playing { self.samples.pop_front().unwrap_or(0) } else { 0 };
        }
    }
}

pub struct Player {
    queue: Arc<Mutex<Queue>>,
    failed: Arc<AtomicBool>,
    _stream: cpal::Stream,
}

impl Player {
    pub fn new(muted: Arc<AtomicBool>) -> Result<Self> {
        let device = cpal::default_host().default_output_device().context("no sound output")?;
        let queue = Arc::new(Mutex::new(Queue::default()));
        let failed = Arc::new(AtomicBool::new(false));
        let open = |buffer_size| {
            let (q, m, f) = (queue.clone(), muted.clone(), failed.clone());
            device.build_output_stream(
                StreamConfig { channels: 2, sample_rate: RATE, buffer_size },
                move |out: &mut [i16], _: &cpal::OutputCallbackInfo| {
                    q.lock().unwrap().fill(out);
                    if m.load(Ordering::Relaxed) {
                        out.fill(0);
                    }
                },
                move |e| {
                    use cpal::ErrorKind::*;
                    if !matches!(e.kind(), Xrun | RealtimeDenied | DeviceChanged) {
                        eprintln!("sound: {e}");
                        f.store(true, Ordering::Relaxed);
                    }
                },
                None,
            )
        };
        // Short, if the system allows it.
        let stream = open(BufferSize::Fixed(960)).or_else(|_| open(BufferSize::Default))?;
        stream.play()?;
        Ok(Self { queue, failed, _stream: stream })
    }
    /// The device went away; a new player may find another one.
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }
    pub fn play(&self, pcm: &[i16]) {
        self.queue.lock().unwrap().add(pcm);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a sound output, but makes no noise: `cargo test -p twin-manager -- --ignored`
    #[test]
    #[ignore]
    fn real_output() {
        let p = Player::new(Arc::new(AtomicBool::new(true))).unwrap();
        p.play(&[9000; 150 * MS]);
        std::thread::sleep(std::time::Duration::from_millis(700));
        assert!(p.queue.lock().unwrap().samples.is_empty() && !p.failed());
    }

    #[test]
    fn waits_a_little_and_never_falls_behind() {
        let mut q = Queue::default();
        let mut out = [0; 20 * MS];
        let piece = [7; 20 * MS];
        q.add(&piece);
        q.fill(&mut out);
        assert!(out.iter().all(|s| *s == 0) && q.samples.len() == piece.len(), "too early");
        q.add(&piece);
        q.add(&piece);
        q.fill(&mut out);
        assert!(out == piece);
        for _ in 0..100 {
            q.add(&piece);
            assert!(q.samples.len() <= MOST && q.samples.len() % 2 == 0);
        }
        // Ran dry: collects again first.
        while !q.samples.is_empty() {
            q.fill(&mut out);
        }
        q.fill(&mut out);
        q.add(&piece);
        q.fill(&mut out);
        assert!(out.iter().all(|s| *s == 0));
    }
}
