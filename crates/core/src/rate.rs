//! Decides when the next picture may be captured and how much it may cost.
//!
//! Old pictures are never sent late: while the link is behind, nothing is captured, so the next
//! picture that goes out is always the newest one. Quality follows the measured link speed.
use crate::proto::Codec;
use std::{collections::VecDeque, time::{Duration, Instant}};

const MIN_BPS: f64 = 120_000.0;
const START_BPS: f64 = 2_500_000.0;
const MAX_BPS: f64 = 14_000_000.0;
/// Extra delay, on top of the link's own, before capturing waits.
const SLACK: Duration = Duration::from_millis(70);
const MS: Duration = Duration::from_millis(1);

/// (H.264 bits per second needed, size in percent, frames per second)
const LEVELS: [(f64, u32, u32); 5] = [(2_000_000.0, 100, 30), (900_000.0, 75, 30), (450_000.0, 60, 24), (220_000.0, 50, 15), (0.0, 40, 8)];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Target {
    pub bps: u32,
    pub percent: u32,
    pub fps: u32,
}

pub struct Rate {
    bps: f64,
    level: usize,
    /// Bits needed relative to H.264 for the same picture.
    cost: f64,
    flight: VecDeque<(Instant, usize)>,
    recent: VecDeque<(Instant, usize)>,
    /// Lowest round trips of the current and previous 10 s; the link may change under us.
    base: [Option<Duration>; 2],
    base_since: Instant,
    last_ack: Option<Instant>,
    /// While answers are late: how many speed samples there are, and the best of them.
    late: (u32, f64),
    down: Instant,
    up: Instant,
    level_at: Instant,
}

impl Rate {
    pub fn new(now: Instant) -> Self {
        Self {
            bps: START_BPS, level: 0, cost: 1.0, flight: VecDeque::new(), recent: VecDeque::new(),
            base: [None; 2], base_since: now, last_ack: None, late: (0, 0.0), down: now, up: now, level_at: now,
        }
    }

    pub fn set_codec(&mut self, c: Codec) {
        self.cost = match c { Codec::H264 => 1.0, Codec::Hevc => 0.65, Codec::Av1 => 0.55 };
    }

    fn base(&self) -> Option<Duration> {
        // The very first picture may have spent most of its trip squeezing through a slow link.
        self.base.iter().flatten().min().map(|b| (*b).min(300 * MS))
    }

    /// May another picture be captured now?
    pub fn ready(&mut self, now: Instant) -> bool {
        let Some(&(oldest, _)) = self.flight.front() else { return true };
        let age = now - oldest;
        let Some(base) = self.base() else { return self.flight.len() < 2 && age < 300 * MS };
        // Nothing is coming back at all: the link just collapsed.
        if age > base + 700 * MS && now - self.down > 700 * MS {
            self.lower(now, self.bps * 0.6);
        }
        self.flight.len() < 16 && age < base + SLACK
    }

    pub fn sent(&mut self, now: Instant, bytes: usize) {
        self.flight.push_back((now, bytes));
        self.recent.push_back((now, bytes));
        while self.recent.front().is_some_and(|r| now - r.0 > 1000 * MS) {
            self.recent.pop_front();
        }
    }
    /// The last frame handed to `sent` was thrown away after all.
    pub fn unsent(&mut self) {
        self.flight.pop_back();
    }

    pub fn acked(&mut self, now: Instant) {
        let Some((sent, bytes)) = self.flight.pop_front() else { return };
        let rtt = now - sent;
        if now - self.base_since > Duration::from_secs(10) {
            self.base = [None, self.base[0]];
            self.base_since = now;
        }
        self.base[0] = Some(self.base[0].map_or(rtt, |b| b.min(rtt)));
        let base = self.base().unwrap_or(rtt);
        let queued = rtt - base;

        // How fast the link really is shows when pictures come through one behind another. Wi-Fi often
        // stalls for a moment and then delivers all at once: late, but no reason to lower the quality.
        let speed = match self.last_ack.replace(now) {
            Some(before) if sent < before => Some(now - before),
            _ if bytes > 15_000 => Some(queued),
            _ => None,
        }
        .map(|took| bytes as f64 * 8.0 / took.max(MS).as_secs_f64());
        if queued > 45 * MS {
            if let Some(v) = speed {
                self.late = (self.late.0 + 1, self.late.1.max(v));
            }
            if self.late.0 >= 3 {
                let fits = self.late.1 * 0.85;
                self.late = (0, 0.0);
                if fits < self.bps {
                    self.lower(now, fits.max(self.bps * 0.4));
                }
            }
            self.pick_level(now);
            return;
        }
        self.late = (0, 0.0);
        if queued < 35 * MS && now - self.down > 1000 * MS && now - self.up > 400 * MS {
            let used: usize = self.recent.iter().map(|r| r.1).sum();
            // Only a link that is really being used proves it can take more.
            if used as f64 * 8.0 > self.bps * 0.5 || self.bps < 3_000_000.0 * self.cost {
                self.bps = (self.bps * 1.12).min(MAX_BPS * self.cost);
                self.up = now;
            }
        }
        self.pick_level(now);
    }

    fn lower(&mut self, now: Instant, bps: f64) {
        self.bps = bps.max(MIN_BPS);
        self.down = now;
        self.pick_level(now);
    }

    fn pick_level(&mut self, now: Instant) {
        let have = self.bps / self.cost;
        let l = LEVELS.iter().position(|l| have >= l.0).unwrap_or(LEVELS.len() - 1);
        if l > self.level {
            (self.level, self.level_at) = (l, now);
        } else if l < self.level && have > LEVELS[self.level - 1].0 * 1.25 && now - self.level_at > 2000 * MS {
            // One step at a time and not right after a drop, or the size would keep flapping.
            (self.level, self.level_at) = (self.level - 1, now);
        }
    }

    pub fn target(&self) -> Target {
        let (_, percent, fps) = LEVELS[self.level];
        Target { bps: self.bps as u32, percent, fps }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A link of changing speed carrying frames of a busy screen. Returns, per second, the worst
    /// picture age and the bits delivered.
    fn run(seconds: u64, one_way: Duration, speed: impl Fn(u64) -> f64) -> Vec<(Duration, f64, Target)> {
        run_with_stalls(seconds, one_way, speed, |_| 0, 1.0)
    }

    /// `stall`: for how many ms nothing gets through from this moment on. `busy`: share of the
    /// allowed bitrate the pictures really need.
    fn run_with_stalls(seconds: u64, one_way: Duration, speed: impl Fn(u64) -> f64, stall: impl Fn(u64) -> u64, busy: f64) -> Vec<(Duration, f64, Target)> {
        let t0 = Instant::now();
        let mut r = Rate::new(t0);
        let (mut free, mut acks, mut last) = (t0, VecDeque::<(Instant, Instant, usize)>::new(), t0);
        let mut out = vec![];
        for sec in 0..seconds {
            let (mut worst, mut bits) = (Duration::ZERO, 0.0);
            for ms in 0..1000 {
                let now = t0 + Duration::from_millis(sec * 1000 + ms);
                let hold = now + Duration::from_millis(stall(sec * 1000 + ms));
                free = if hold > now { free.max(hold) } else { free };
                for a in &mut acks {
                    a.0 = a.0.max(hold);
                }
                while acks.front().is_some_and(|a| a.0 <= now) {
                    let (_, sent, bytes) = acks.pop_front().unwrap();
                    worst = worst.max(now - sent - one_way);
                    bits += bytes as f64 * 8.0;
                    r.acked(now);
                }
                let t = r.target();
                if now - last >= Duration::from_secs(1) / t.fps && r.ready(now) {
                    last = now;
                    // Every 4 s something big changes on screen.
                    let big = if sec % 4 == 0 && ms < 40 { 5.0 } else { 1.0 };
                    let bytes = (t.bps as f64 / t.fps as f64 / 8.0 * big * busy) as usize;
                    free = free.max(now) + Duration::from_secs_f64(bytes as f64 * 8.0 / speed(sec));
                    acks.push_back((free + one_way * 2, now, bytes));
                    r.sent(now, bytes);
                }
            }
            out.push((worst, bits, r.target()));
        }
        out
    }

    #[test]
    fn fast_link_reaches_full_quality() {
        let o = run(25, 15 * MS, |_| 50e6);
        assert_eq!((o[24].2.percent, o[24].2.fps), (100, 30));
        assert!(o[24].2.bps > 8_000_000, "{:?}", o[24]);
    }

    #[test]
    fn wifi_hiccups_do_not_cost_quality() {
        // 60 to 140 ms of silence about every 600 ms.
        let o = run_with_stalls(40, 5 * MS, |_| 40e6, |t| if t % 610 == 0 { 60 + t % 80 } else { 0 }, 1.0);
        for x in &o[10..] {
            assert!(x.2.percent == 100 && x.2.bps > 4_000_000, "{x:?}");
        }
    }

    #[test]
    fn long_stalls_with_small_pictures_do_not_cost_quality() {
        // Measured on real Wi-Fi: 35 ms each way, up to 360 ms of silence, 2 KB pictures.
        let o = run_with_stalls(40, 35 * MS, |_| 30e6, |t| if t % 1430 == 0 { 100 + t % 260 } else { 0 }, 0.2);
        for x in &o[5..] {
            assert!(x.2.percent == 100, "{x:?}");
        }
    }

    #[test]
    fn slow_link_stays_live() {
        for speed in [300e3, 1e6, 4e6] {
            let o = run(30, 40 * MS, |_| speed);
            for (s, x) in o.iter().enumerate().skip(6) {
                assert!(x.0 < 700 * MS, "{speed} at {s}s: {x:?}");
            }
            let used = o[10..].iter().map(|x| x.1).sum::<f64>() / 20.0 / speed;
            assert!(used > 0.45, "{speed}: only {used:.2} used");
        }
    }

    #[test]
    fn sudden_drop_does_not_build_a_backlog() {
        let o = run(40, 25 * MS, |s| if (15..28).contains(&s) { 700e3 } else { 20e6 });
        assert!(o[14].2.bps > 4_000_000);
        for x in &o[18..28] {
            assert!(x.0 < 500 * MS, "still behind: {x:?}");
        }
        assert!(o[39].2.percent == 100, "did not recover: {:?}", o[39]);
    }
}
