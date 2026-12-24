//! Turns the APU's level changes into host-rate stereo samples.

use crate::CLOCK_HZ;
use crate::apu::FULL_SCALE;

// The high-pass filter can swing up to twice the input; keep that within ±1.
const GAIN: f32 = 0.5;

pub struct Output {
    rate: f64,
    ratio: f64,
    cycles_per_sample: f64,
    charge: f32,
    time: f64,
    next: f64,
    level: [i32; 2],
    area: [f64; 2],
    capacitor: [f32; 2],
    samples: Vec<f32>,
}

impl Output {
    pub fn new(rate: u32) -> Self {
        let mut output = Self {
            rate: rate as f64,
            ratio: 1.0,
            cycles_per_sample: 0.0,
            charge: 0.0,
            time: 0.0,
            next: 0.0,
            level: [0; 2],
            area: [0.0; 2],
            capacitor: [0.0; 2],
            samples: Vec::new(),
        };
        output.set_ratio(1.0);
        output.restart(0, [0; 2]);
        output
    }

    /// Scales the output rate; values outside 0.5..=2 are clamped.
    pub fn set_ratio(&mut self, ratio: f64) {
        self.ratio = if ratio.is_finite() {
            ratio.clamp(0.5, 2.0)
        } else {
            1.0
        };
        let rate = self.rate * self.ratio;
        self.cycles_per_sample = CLOCK_HZ as f64 / rate;
        // The DMG's output capacitor, as a high-pass filter applied per output sample.
        self.charge = 0.999958f64.powf(self.cycles_per_sample) as f32;
    }

    /// Starts over at `cycle` with the capacitor charged to `level`, so a new machine starts silent.
    pub fn restart(&mut self, cycle: u64, level: [i32; 2]) {
        self.time = cycle as f64;
        self.next = self.time + self.cycles_per_sample;
        self.level = level;
        self.area = [0.0; 2];
        self.capacitor = level.map(|l| l as f32 / FULL_SCALE as f32);
    }

    /// Integrates the level over time up to `until`, applying each change at its cycle.
    pub fn render(&mut self, changes: impl Iterator<Item = (u64, [i32; 2])>, until: u64) {
        // Short of the next sample this is `accumulate` on locals: keep the two the same to the bit.
        let (mut time, mut area, mut level) = (self.time, self.area, self.level);
        for (cycle, next_level) in changes {
            let to = cycle as f64;
            if self.next <= to {
                (self.time, self.area, self.level) = (time, area, level);
                self.advance(to);
                (time, area) = (self.time, self.area);
            } else {
                let span = to - time;
                if span > 0.0 {
                    area[0] += level[0] as f64 * span;
                    area[1] += level[1] as f64 * span;
                    time = to;
                }
            }
            level = next_level;
        }
        (self.time, self.area, self.level) = (time, area, level);
        self.advance(until as f64);
    }

    pub fn drain(&mut self, out: &mut Vec<f32>) {
        out.append(&mut self.samples);
    }

    fn advance(&mut self, to: f64) {
        while self.next <= to {
            self.accumulate(self.next);
            // The two sides are often the same, and one division then does for both.
            // Nothing over anything is itself, sign and all: silence needs no division.
            let side = |area: f64| {
                if area == 0.0 {
                    return area as f32;
                }
                (area / self.cycles_per_sample) as f32 / FULL_SCALE as f32
            };
            let left = side(self.area[0]);
            let same = self.area[0].to_bits() == self.area[1].to_bits();
            let input = [left, if same { left } else { side(self.area[1]) }];
            let mut pair = [0.0; 2];
            for side in 0..2 {
                let output = input[side] - self.capacitor[side];
                self.capacitor[side] = input[side] - output * self.charge;
                pair[side] = (output * GAIN).clamp(-1.0, 1.0);
            }
            self.samples.extend_from_slice(&pair);
            self.area = [0.0; 2];
            self.next += self.cycles_per_sample;
        }
        self.accumulate(to);
    }

    fn accumulate(&mut self, to: f64) {
        let span = to - self.time;
        if span > 0.0 {
            self.area[0] += self.level[0] as f64 * span;
            self.area[1] += self.level[1] as f64 * span;
            self.time = to;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_and_ratio_set_the_sample_count() {
        let mut output = Output::new(48_000);
        output.set_ratio(0.5);
        output.render(std::iter::empty(), CLOCK_HZ as u64);
        let mut samples = Vec::new();
        output.drain(&mut samples);
        assert_eq!(samples.len(), 2 * 24_000);
    }

    #[test]
    fn a_level_held_from_the_start_is_silent() {
        let mut output = Output::new(48_000);
        output.restart(100, [FULL_SCALE, -FULL_SCALE]);
        output.render(std::iter::empty(), 100 + CLOCK_HZ as u64 / 10);
        let mut samples = Vec::new();
        output.drain(&mut samples);
        assert!(samples.iter().all(|s| s.abs() < 1e-6));
    }

    #[test]
    fn a_step_is_filtered_back_to_zero() {
        let mut output = Output::new(48_000);
        output.render([(0, [FULL_SCALE, 0])].into_iter(), CLOCK_HZ as u64);
        let mut samples = Vec::new();
        output.drain(&mut samples);
        let left: Vec<f32> = samples.iter().step_by(2).copied().collect();
        assert!((left[1] - GAIN).abs() < 0.01, "{}", left[1]);
        assert!(left.last().unwrap().abs() < 0.01);
        assert!(samples.iter().skip(1).step_by(2).all(|&s| s == 0.0));
    }

    #[test]
    fn a_full_swing_stays_within_range() {
        let mut output = Output::new(48_000);
        let period = 4_000;
        let changes = (0..200).map(|i| {
            let level = if i % 2 == 0 { FULL_SCALE } else { -FULL_SCALE };
            (i * period, [level; 2])
        });
        output.render(changes, 200 * period);
        let mut samples = Vec::new();
        output.drain(&mut samples);
        let peak = samples.iter().fold(0f32, |m, s| m.max(s.abs()));
        assert!((0.45..=1.0).contains(&peak), "{peak}");
    }

    #[test]
    fn a_partial_sample_is_averaged() {
        let mut output = Output::new(48_000);
        let cycles = CLOCK_HZ as f64 / 48_000.0;
        output.restart(0, [0; 2]);
        let changes = [((cycles / 2.0) as u64, [FULL_SCALE; 2])];
        output.render(changes.into_iter(), cycles.ceil() as u64);
        let mut samples = Vec::new();
        output.drain(&mut samples);
        assert!((samples[0] - 0.5 * GAIN).abs() < 0.01, "{}", samples[0]);
    }
}
