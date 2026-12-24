//! HuC-3's speaker: the tones its microcontroller plays on a piezo when the game sends
//! extended command 0xE twice (Pan Docs, "HuC-3"; gbdev forum thread "HuC-3 research").
//!
//! The tone comes from locations 0x26 (low nibble) and 0x27 (high nibble): 0x1n is built-in tone
//! n, whose bits 0-1 pick the kind and bits 2-3 a variation. 0x0n plays nothing; 0x20 and up
//! point at a melody the game wrote into the cells, which no HuC-3 game here uses yet, so it is
//! silent too. The microcontroller keeps its semaphore busy until the tone is over.
//!
//! The sounds live in the chip's own ROM, which nobody has dumped. The shapes below are measured
//! from sfiera's recordings of a real Pocket Family GB cartridge (gbkiss.org, "Alarms"): square
//! waves at 32768 / N Hz from the chip's 32.768 kHz crystal, at one of eight levels (three pins
//! into a resistor ladder). Tones nobody recorded are guessed, marked as such.

use crate::apu::FULL_SCALE;

/// Dots in one tick of the chip's 32768 Hz crystal.
pub(crate) const DOTS_PER_TICK: u64 = crate::CLOCK_HZ as u64 / 32768;
// The loudest the speaker gets, against the console's own full scale.
const LOUDEST: i32 = FULL_SCALE / 3;

/// A stretch of a tone: `ticks` of a square at 32768 / `divider` Hz at `level` of 7, or of
/// silence where either is 0.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Step {
    pub ticks: u32,
    pub divider: u16,
    pub level: u8,
}

fn ms(ms: f64) -> u32 {
    (ms * 32.768).round() as u32
}

fn beep(steps: &mut Vec<Step>, divider: u16, on_ms: f64, level: u8) {
    steps.push(Step { ticks: ms(on_ms), divider, level });
}

fn rest(steps: &mut Vec<Step>, off_ms: f64) {
    steps.push(Step { ticks: ms(off_ms), divider: 0, level: 0 });
}

// About 2731 Hz, the pitch the beeping tones are heard at.
const BEEP: u16 = 12;

/// The steps of built-in tone `tone` (0-15).
pub(crate) fn built_in(tone: u8) -> Vec<Step> {
    let mut steps = Vec::new();
    let variation = tone >> 2 & 3;
    match tone & 3 {
        // Phone: 17 beeps of 31 ms, one every 60 ms, then 2.07 s from the last beep's start
        // to the next ring's. Phone 1 rings four times (recorded); phone 4 (0xC, Robopon's)
        // three times (described from a Robopon video). Phones 2-3 are guessed to be phone 1.
        0 => {
            let rings = if variation == 3 { 3 } else { 4 };
            for _ in 0..rings {
                for beat in 0..17 {
                    beep(&mut steps, BEEP, 31.0, 7);
                    rest(&mut steps, if beat == 16 { 2042.0 } else { 29.0 });
                }
            }
        }
        // Buzzer: no recording or description; a lower beep, guessed.
        1 => {
            for _ in 0..8 {
                beep(&mut steps, BEEP * 2, 250.0, 7);
                rest(&mut steps, 250.0);
            }
        }
        // Alarm: groups of four 81 ms beeps, one every 95.5 ms, groups 536.5 ms apart. Alarm 1
        // plays 60 groups; alarm 2 plays 42 growing louder, seven groups at each of levels
        // 2-7 (both recorded). Alarms 3-4 are guessed to be alarm 1.
        2 => {
            let groups = if variation == 1 { 42 } else { 60 };
            for group in 0..groups {
                let level = if variation == 1 { 2 + group / 7 } else { 7 };
                for beat in 0..4 {
                    beep(&mut steps, BEEP, 81.0, level as u8);
                    rest(&mut steps, if beat == 3 { 169.0 } else { 14.5 });
                }
            }
        }
        // Doorbell: a ding at 1311 Hz fading over six levels, a dong at 1024 Hz fading over
        // seven, a ring every 2075 ms. Rung once, twice, two sets of four with 16.35 s between
        // the sets' starts, or 15 times (all recorded; the fade steps are read off the
        // recordings' loudness).
        _ => {
            let ring = |steps: &mut Vec<Step>| {
                let ding = [115.0, 110.0, 55.0, 110.0, 55.0, 110.0];
                for (i, length) in ding.into_iter().enumerate() {
                    beep(steps, 25, length, 7 - i as u8);
                }
                let dong = [110.0, 160.0, 105.0, 210.0, 105.0, 205.0, 205.0];
                for (i, length) in dong.into_iter().enumerate() {
                    beep(steps, 32, length, 7 - i as u8);
                }
                rest(steps, 2075.0 - 555.0 - 1100.0);
            };
            match variation {
                0 => ring(&mut steps),
                1 => (0..2).for_each(|_| ring(&mut steps)),
                2 => {
                    for set in 0..2 {
                        (0..4).for_each(|_| ring(&mut steps));
                        if set == 0 {
                            rest(&mut steps, 16_350.0 - 4.0 * 2075.0);
                        }
                    }
                }
                _ => (0..15).for_each(|_| ring(&mut steps)),
            }
        }
    }
    steps
}

/// The tone a pair of 0x26/0x27 nibbles asks for, as steps; empty when it plays nothing.
pub(crate) fn steps(low: u8, high: u8) -> Vec<Step> {
    match high & 0x0F {
        1 => built_in(low & 0x0F),
        _ => Vec::new(),
    }
}

/// How long `steps` play, in dots.
pub(crate) fn length(steps: &[Step]) -> u64 {
    steps.iter().map(|s| s.ticks as u64).sum::<u64>() * DOTS_PER_TICK
}

/// The speaker's level `dots` into `steps`.
pub(crate) fn level_at(steps: &[Step], dots: u64) -> i32 {
    let mut start = 0;
    for step in steps {
        let end = start + step.ticks as u64 * DOTS_PER_TICK;
        if dots < end {
            return level(step, dots);
        }
        start = end;
    }
    0
}

// A step's level at `dots` from the tone's start: the square keeps its phase from there, so a
// fade or a held pitch has no seam.
fn level(step: &Step, dots: u64) -> i32 {
    if step.divider == 0 || step.level == 0 {
        return 0;
    }
    let half = step.divider as u64 * DOTS_PER_TICK / 2;
    let size = LOUDEST * step.level as i32 / 7;
    if (dots / half).is_multiple_of(2) { size } else { -size }
}

/// The speaker's level changes in `from..to`, dots from the tone's start, as (dots, level).
pub(crate) fn changes(steps: &[Step], from: u64, to: u64, out: &mut Vec<(u64, i32)>) {
    let mut start = 0;
    for step in steps {
        let end = start + step.ticks as u64 * DOTS_PER_TICK;
        if end > from && start < to {
            // Where the step begins, and each half-wave inside the window.
            if start >= from {
                out.push((start, level(step, start)));
            }
            if step.divider != 0 && step.level != 0 {
                let half = step.divider as u64 * DOTS_PER_TICK / 2;
                let lowest = if start >= from { start + 1 } else { from };
                let mut at = lowest.div_ceil(half) * half;
                while at < end.min(to) {
                    out.push((at, level(step, at)));
                    at += half;
                }
            }
        }
        start = end;
        if start >= to {
            return;
        }
    }
    if start >= from && start < to {
        out.push((start, 0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_built_in_tones_play() {
        assert!(steps(0xC, 0).is_empty(), "0x0n is off");
        assert!(steps(0x8, 7).is_empty(), "a melody in the cells is not played");
        assert!(!steps(0xC, 1).is_empty());
    }

    #[test]
    fn robopon_s_ring_is_17_beeps_three_times() {
        let steps = built_in(0xC);
        let beeps = steps.iter().filter(|s| s.level > 0).count();
        assert_eq!(beeps, 51);
        let seconds = length(&steps) as f64 / crate::CLOCK_HZ as f64;
        assert!((seconds - 3.0 * (16.0 * 0.06 + 2.073)).abs() < 0.01, "{seconds}");
    }

    #[test]
    fn a_beep_is_a_square_at_the_crystal_over_its_divider() {
        let steps = built_in(0x2);
        let mut out = Vec::new();
        changes(&steps, 0, crate::CLOCK_HZ as u64 / 100, &mut out);
        // 10 ms of a 2731 Hz square: about 55 half-waves.
        let flips = out.windows(2).filter(|w| w[0].1 != w[1].1).count();
        assert!((53..=56).contains(&flips), "{flips}");
        assert!(out.iter().all(|&(_, l)| l.abs() == LOUDEST));
    }

    #[test]
    fn changes_agree_with_levels_and_end_silent() {
        let steps = built_in(0x3);
        let total = length(&steps);
        let mut out = Vec::new();
        // In uneven windows, as frames cut it.
        let mut from = 0;
        while from < total + 70_224 {
            let to = from + 70_224 + 13;
            changes(&steps, from, to, &mut out);
            from = to;
        }
        assert!(out.windows(2).all(|w| w[0].0 < w[1].0), "in order, once each");
        for &(at, l) in out.iter().step_by(97) {
            assert_eq!(level_at(&steps, at), l, "at {at}");
        }
        assert_eq!(out.last(), Some(&(total, 0)));
    }
}
