// Parts of this file are adapted from niri (https://github.com/YaLTeR/niri),
// src/screencasting/pw_utils.rs at commit 0e0d706c, Copyright (C) the niri authors, GPL-3.0-or-later.
// Modified for VictiDE by The VictiDE authors, 2026-11-30.

//! When a captured frame may go to the consumer: no more than the stream's
//! frame rate (the configured `max_framerate`, or less if the consumer
//! asked for less), judged on the frames' presentation times.
//!
//! The rule is niri's: a frame may go when its time is at least one
//! interval after the last frame that went, and the last frame's time is
//! kept on the ideal grid (last + interval) while frames come within an
//! interval of it, so small differences between the source's refresh and
//! the cast's rate (59.95 Hz against 60) neither shift the grid forward at
//! every frame nor let frames through in bursts. After a gap the grid
//! starts again from the frame that came.
//!
//! Unlike niri, which decides on the predicted vblank of a frame it is about
//! to draw, the portal decides on frames already made: limen's presentation
//! time is when it made the frame, which wanders by the compositor's timer
//! and loop latency. So the allowance is an eighth of the interval (2 ms at
//! 60 fps) instead of niri's 0.1 ms; the grid still holds the long-run rate
//! to the interval.

use std::time::Duration;

#[derive(Debug, Clone)]
pub struct Pacer {
    interval: u64,
    allowance: u64,
    /// The last frame that went, on the grid (nanoseconds, the frames'
    /// clock), and the interval it went with.
    last: Option<u64>,
    last_interval: u64,
}

impl Pacer {
    /// At most `fps` frames a second.
    pub fn new(fps: f64) -> Self {
        let mut pacer = Self {
            interval: 0,
            allowance: 0,
            last: None,
            last_interval: 0,
        };
        pacer.set_rate(fps);
        pacer
    }

    /// A new rate (the consumer picked a format with another maximum).
    pub fn set_rate(&mut self, fps: f64) {
        let fps = if fps.is_finite() && fps > 0.0 {
            fps
        } else {
            60.0
        };
        self.interval = (1e9 / fps).round() as u64;
        self.allowance = self.interval / 8;
    }

    pub fn interval(&self) -> Duration {
        Duration::from_nanos(self.interval)
    }

    /// How much too soon a frame made at `time` would go (0: not too soon).
    pub fn early_by(&self, time: u64) -> u64 {
        match self.last {
            // A time before the last one (a new session's clock, or a
            // frame the grid ran ahead of): it goes, and restarts the grid.
            Some(last) if time >= last => (last + self.interval).saturating_sub(time),
            _ => 0,
        }
    }

    /// Whether a frame made at `time` may go now.
    pub fn due(&self, time: u64) -> bool {
        self.early_by(time) <= self.allowance
    }

    /// The earliest time of a frame that may go.
    pub fn next_due(&self) -> Option<u64> {
        self.last
            .map(|last| (last + self.interval).saturating_sub(self.allowance))
    }

    /// A frame made at `time` went.
    pub fn record(&mut self, time: u64) {
        let interval = self.interval;
        self.last = Some(match self.last {
            Some(last)
                if self.last_interval == interval && time >= last && time < last + 2 * interval =>
            {
                last + interval
            }
            _ => time,
        });
        self.last_interval = interval;
    }

    /// Forget the grid (a new consumer).
    pub fn reset(&mut self) {
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    /// Feeds frames made at `times` (ms, fractional) and returns those that
    /// went.
    fn run(pacer: &mut Pacer, times: &[f64]) -> Vec<f64> {
        let mut sent = Vec::new();
        for &t in times {
            let ns = (t * MS as f64) as u64;
            if pacer.due(ns) {
                pacer.record(ns);
                sent.push(t);
            }
        }
        sent
    }

    fn frames(period_ms: f64, n: usize, jitter: impl Fn(usize) -> f64) -> Vec<f64> {
        (0..n)
            .map(|i| 1000.0 + i as f64 * period_ms + jitter(i))
            .collect()
    }

    #[test]
    fn every_frame_of_a_60_hz_source_goes_at_60() {
        let mut p = Pacer::new(60.0);
        let times = frames(1000.0 / 60.0, 600, |_| 0.0);
        assert_eq!(run(&mut p, &times).len(), 600);
    }

    #[test]
    fn a_source_a_little_faster_than_the_rate_loses_only_the_odd_frame() {
        // 60.05 Hz against 60 fps: the grid absorbs the difference; once
        // it adds up to the allowance, one frame stays out and the grid
        // starts again.
        let mut p = Pacer::new(60.0);
        let times = frames(1000.0 / 60.05, 1201, |_| 0.0);
        let sent = run(&mut p, &times);
        assert!(sent.len() >= 1199, "{} of 1201 went", sent.len());
        let span = (sent[sent.len() - 1] - sent[0]) / 1000.0;
        assert!((sent.len() - 1) as f64 / span <= 60.05);
    }

    #[test]
    fn jitter_of_a_millisecond_loses_nothing() {
        let mut p = Pacer::new(60.0);
        let times = frames(1000.0 / 60.0, 600, |i| if i % 2 == 0 { 0.9 } else { -0.9 });
        assert_eq!(run(&mut p, &times).len(), 600);
    }

    #[test]
    fn a_144_hz_source_goes_at_60_on_average() {
        let mut p = Pacer::new(60.0);
        let times = frames(1000.0 / 144.0, 1440, |_| 0.0);
        let sent = run(&mut p, &times);
        let span = (sent[sent.len() - 1] - sent[0]) / 1000.0;
        let rate = (sent.len() - 1) as f64 / span;
        assert!((59.0..=60.1).contains(&rate), "{rate} fps");
        // Never two frames closer than one output frame.
        assert!(sent.windows(2).all(|w| w[1] - w[0] > 6.9));
    }

    #[test]
    fn half_the_frames_of_a_60_hz_source_at_30() {
        let mut p = Pacer::new(30.0);
        let times = frames(1000.0 / 60.0, 600, |_| 0.0);
        assert_eq!(run(&mut p, &times).len(), 300);
    }

    #[test]
    fn after_a_pause_the_grid_starts_from_the_frame_that_came() {
        let mut p = Pacer::new(60.0);
        run(&mut p, &[1000.0, 1016.7]);
        // Nothing for a second, then a frame: it goes, and the next one
        // an interval after it too.
        assert_eq!(run(&mut p, &[2000.0, 2016.7, 2020.0]), vec![2000.0, 2016.7]);
    }

    #[test]
    fn the_next_due_time() {
        let mut p = Pacer::new(50.0);
        assert_eq!(p.next_due(), None);
        p.record(1000 * MS);
        assert_eq!(p.next_due(), Some(1000 * MS + 20 * MS - 20 * MS / 8));
        assert!(!p.due(1010 * MS));
        assert_eq!(p.early_by(1010 * MS), 10 * MS);
    }
}
