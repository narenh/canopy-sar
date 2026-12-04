//! Port of AetherEngine's `PeakLimiter`: one gain for all channels, instant attack, exponential release.

use super::trace;

pub struct PeakLimiter {
    release_coefficient: f32,
    envelope: f32,
    limiting: bool,
    frames_seen: u64,
}

impl PeakLimiter {
    pub const THRESHOLD: f32 = 0.98;
    pub const RELEASE_SECONDS: f64 = 0.25;

    pub fn new(sample_rate: u32) -> Self {
        PeakLimiter {
            release_coefficient: (-1.0 / (Self::RELEASE_SECONDS * sample_rate as f64)).exp() as f32,
            envelope: 0.0, limiting: false, frames_seen: 0,
        }
    }

    pub fn process(&mut self, planes: &mut [Vec<f32>], frame_count: usize) {
        if planes.is_empty() || frame_count == 0 { return; }
        for i in 0..frame_count {
            let mut peak: f32 = 0.0;
            // Swift: peak = max(peak, abs(plane[i]))
            for plane in planes.iter() { peak = super::layout::swift_max_f32(peak, plane[i].abs()); }
            self.envelope = super::layout::swift_max_f32(peak, self.envelope * self.release_coefficient);
            let on = self.envelope > Self::THRESHOLD;
            if on != self.limiting {
                self.limiting = on;
                let f = self.frames_seen + i as u64;
                trace::log(|| format!("limiter {} at {}", if on { "on" } else { "off" }, f));
            }
            if !on { continue; }
            let gain = Self::THRESHOLD / self.envelope;
            for plane in planes.iter_mut() { plane[i] *= gain; }
        }
        self.frames_seen += frame_count as u64;
    }

    pub fn reset(&mut self) { self.envelope = 0.0; }
}
