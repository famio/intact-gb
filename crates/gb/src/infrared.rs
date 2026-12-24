//! The infrared port's receiver: it takes a while to warm up, and a light held on fades from its
//! sight.
//!
//! Sources: Pan Docs, "Infrared Communication" (<https://gbdev.io/pandocs/IR.html>) and "CGB
//! Registers" (FF56). They give the warm-up only as a few hundred cycles, and the fade as around
//! 3 ms at 3 to 3.5 inches; how the receiver recovers, and how shorter lights add up, is this
//! library's own choice. Time is in dots.

use std::collections::VecDeque;

// How long the receiver has to be on before it sees: 500 machine cycles in double speed.
const WARM_UP: u64 = 500 * 2;
// How much light the receiver takes before it stops seeing it: 3 ms.
const FADE: u64 = crate::CLOCK_HZ as u64 * 3 / 1000;

/// Light from the other side as it reaches this one: the dot it changes on, and whether on.
pub type Edge = (u64, bool);

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Infrared {
    // What FF56 holds: bit 0 the LED, bits 6-7 the receiver.
    pub rp: u8,
    // The dot the receiver has been brought up to.
    now: u64,
    // How warm it is, up to WARM_UP: it sees only when wholly warm.
    warm: u64,
    // How used to light it is, up to FADE.
    used: u64,
    // Whether the light has faded: from wholly used until wholly unused.
    faded: bool,
    // Whether the other side's light is on at `now`.
    light: bool,
    // The other side's light changes still to come.
    pub incoming: VecDeque<Edge>,
    // Changes to the light this side sends, for the other side.
    pub outgoing: Vec<Edge>,
    // How far the emulation may run while the receiver is on, the other side's light being
    // known only so far.
    pub limit: Option<u64>,
    // Whether there is another side to send light to.
    pub linked: bool,
}

/// What the receiver is given over a stretch: whether it is on, and whether light falls on it
/// from this side's own LEDs.
#[derive(Clone, Copy)]
pub(crate) struct Input {
    pub on: bool,
    pub own: bool,
}

impl Infrared {
    /// Whether the receiver sees light at dot `now`, `input` having held since the last advance.
    pub fn sees(&self, now: u64, input: Input) -> bool {
        // The receiver alone, the queues left empty: nothing is allocated.
        let mut ahead = Infrared {
            now: self.now,
            warm: self.warm,
            used: self.used,
            faded: self.faded,
            light: self.light,
            ..Default::default()
        };
        for &(at, light) in self.incoming.iter().take_while(|edge| edge.0 <= now) {
            ahead.run(at, input);
            ahead.light = light;
        }
        ahead.run(now, input);
        input.on && ahead.warm >= WARM_UP && !ahead.faded && (input.own || ahead.light)
    }

    /// Brings the receiver up to dot `now`, `input` having held since the last advance.
    pub fn advance(&mut self, now: u64, input: Input) {
        while let Some(&(at, light)) = self.incoming.front().filter(|edge| edge.0 <= now) {
            self.run(at, input);
            self.light = light;
            self.incoming.pop_front();
        }
        self.run(now, input);
    }

    /// Queues a change of the other side's light at dot `at`, or as soon after as is still to come.
    pub fn receive(&mut self, at: u64, light: bool) {
        let earliest = self.incoming.back().map_or(self.now, |edge| edge.0.max(self.now));
        self.incoming.push_back((at.max(earliest), light));
    }

    /// Whether the other side's light is on, as last told.
    pub fn lit(&self) -> bool {
        self.incoming.back().map_or(self.light, |edge| edge.1)
    }

    // Runs to dot `to` with the light as it is.
    fn run(&mut self, to: u64, input: Input) {
        let time = to.saturating_sub(self.now);
        self.now += time;
        if !input.on {
            self.warm = self.warm.saturating_sub(time);
            return self.rest(time);
        }
        let warming = time.min(WARM_UP.saturating_sub(self.warm));
        self.warm += warming;
        self.rest(warming);
        let warm = time - warming;
        if input.own || self.light {
            self.used = FADE.min(self.used + warm);
            self.faded |= self.used == FADE;
        } else {
            self.rest(warm);
        }
    }

    // Takes `time` without light.
    fn rest(&mut self, time: u64) {
        self.used = self.used.saturating_sub(time);
        self.faded &= self.used > 0;
    }
}

crate::state::snapshot!(Infrared {
    rp: u8,
    now: u64,
    warm: u64,
    used: u64,
    faded: bool,
} skip { light, incoming, outgoing, limit, linked });

#[cfg(test)]
mod tests {
    use super::*;

    const ON: Input = Input { on: true, own: false };
    const OWN: Input = Input { on: true, own: true };
    const OFF: Input = Input { on: false, own: false };

    // A receiver just warm at the dot returned.
    fn warm() -> (Infrared, u64) {
        let mut ir = Infrared::default();
        ir.advance(WARM_UP, ON);
        (ir, WARM_UP)
    }

    // A receiver whose light, still on, has just faded at the dot returned.
    fn faded() -> (Infrared, u64) {
        let (mut ir, t) = warm();
        ir.receive(t, true);
        ir.advance(t + FADE, ON);
        (ir, t + FADE)
    }

    // The first pulse, of `count`, not seen as it comes on.
    fn first_unseen(lit: u64, dark: u64, count: u64) -> Option<u64> {
        let (mut ir, mut t) = warm();
        (0..count).find(|_| {
            ir.receive(t, true);
            ir.receive(t + lit, false);
            let seen = ir.sees(t, ON);
            assert!(!ir.sees(t + lit, ON));
            t += lit + dark;
            ir.advance(t, ON);
            !seen
        })
    }

    #[test]
    fn the_times_are_as_documented() {
        assert_eq!((WARM_UP, FADE), (1000, 12582));
    }

    #[test]
    fn nothing_is_seen_until_warm() {
        let mut ir = Infrared::default();
        ir.receive(0, true);
        assert!(!ir.sees(WARM_UP - 1, ON));
        assert!(ir.sees(WARM_UP, ON));
        // The light during the warm-up does not count towards the fade.
        assert!(ir.sees(WARM_UP + FADE - 1, ON));
        assert!(!ir.sees(WARM_UP + FADE, ON));
    }

    #[test]
    fn time_off_cools_as_fast_as_time_on_warms() {
        let (mut ir, t) = warm();
        ir.receive(t, true);
        ir.advance(t + 300, OFF);
        assert!(!ir.sees(t + 599, ON));
        assert!(ir.sees(t + 600, ON));
        // It gets no colder than cold.
        ir.advance(t + 100_000, OFF);
        assert!(!ir.sees(t + 100_000 + WARM_UP - 1, ON));
        assert!(ir.sees(t + 100_000 + WARM_UP, ON));
    }

    #[test]
    fn a_light_is_seen_from_the_dot_it_comes_on_to_the_dot_it_goes_off() {
        let (mut ir, t) = warm();
        ir.receive(t + 10, true);
        ir.receive(t + 20, false);
        let seen = [9, 10, 19, 20].map(|d| ir.sees(t + d, ON));
        assert_eq!(seen, [false, true, true, false]);
    }

    #[test]
    fn looking_changes_nothing() {
        let (mut ir, t) = warm();
        ir.receive(t + 10, true);
        let before = ir.clone();
        assert!(ir.sees(t + 10, ON));
        assert_eq!(ir, before);
    }

    #[test]
    fn a_light_held_on_fades() {
        let (mut ir, t) = warm();
        ir.receive(t, true);
        assert!(ir.sees(t + FADE - 1, ON));
        assert!(!ir.sees(t + FADE, ON));
        assert!(!ir.sees(t + 100 * FADE, ON));
    }

    #[test]
    fn a_faded_light_is_seen_again_only_after_as_long_in_the_dark() {
        for (dark, seen) in [(FADE - 1, false), (FADE, true)] {
            let (mut ir, t) = faded();
            ir.receive(t, false);
            ir.receive(t + dark, true);
            assert_eq!(ir.sees(t + dark, ON), seen);
        }
    }

    #[test]
    fn a_light_long_faded_takes_no_longer_to_recover_from() {
        let (mut ir, t) = faded();
        ir.receive(t + 50 * FADE, false);
        ir.receive(t + 51 * FADE, true);
        assert!(ir.sees(t + 51 * FADE, ON));
    }

    #[test]
    fn light_slows_the_recovery() {
        for (dark, seen) in [(FADE - 1, false), (FADE, true)] {
            let (mut ir, t) = faded();
            ir.receive(t, false);
            ir.receive(t + 1000, true);
            ir.receive(t + 1400, false);
            ir.receive(t + 800 + dark, true);
            assert!(!ir.sees(t + 1000, ON));
            assert_eq!(ir.sees(t + 800 + dark, ON), seen);
        }
    }

    #[test]
    fn pulses_dark_as_long_as_lit_never_fade() {
        assert_eq!(first_unseen(500, 500, 1000), None);
        assert_eq!(first_unseen(FADE - 1, FADE - 1, 100), None);
        assert_eq!(first_unseen(300, 900, 1000), None);
    }

    #[test]
    fn pulses_lit_longer_than_dark_fade_in_the_end() {
        // Each pulse leaves 100 more: the one that starts from 12100 reaches FADE while lit.
        assert_eq!(first_unseen(500, 400, 1000), Some(122));
    }

    #[test]
    fn its_own_led_is_seen_and_fades_alike() {
        let (mut ir, t) = warm();
        assert!(ir.sees(t, OWN));
        assert!(ir.sees(t + FADE - 1, OWN));
        assert!(!ir.sees(t + FADE, OWN));
        // Both lights together count once, and one takes over from the other.
        ir.receive(t, true);
        ir.advance(t + 1000, OWN);
        assert!(ir.sees(t + FADE - 1, ON));
        assert!(!ir.sees(t + FADE, ON));
    }

    #[test]
    fn a_receiver_that_is_off_sees_nothing() {
        let (mut ir, t) = warm();
        ir.receive(t, true);
        assert!(!ir.sees(t, OFF));
        assert!(!ir.sees(t, Input { on: false, own: true }));
    }

    #[test]
    fn a_faded_light_stays_dark_after_turning_off_and_on() {
        let (mut ir, t) = faded();
        ir.advance(t + 100, OFF);
        for later in [0, 100, 200, WARM_UP, FADE, 10 * FADE] {
            assert!(!ir.sees(t + 100 + later, ON));
        }
    }

    #[test]
    fn being_off_as_long_as_the_fade_recovers() {
        let (mut ir, t) = faded();
        ir.advance(t + FADE, OFF);
        assert!(!ir.sees(t + FADE + WARM_UP - 1, ON));
        assert!(ir.sees(t + FADE + WARM_UP, ON));
    }

    #[test]
    fn warming_up_counts_towards_the_recovery() {
        for (off, seen) in [(FADE - WARM_UP - 1, false), (FADE - WARM_UP, true)] {
            let (mut ir, t) = faded();
            ir.advance(t + off, OFF);
            assert_eq!(ir.sees(t + off + WARM_UP, ON), seen);
        }
    }

    #[test]
    fn late_light_comes_on_at_once() {
        let (mut ir, t) = warm();
        ir.receive(t - 500, true);
        assert_eq!(ir.incoming, [(t, true)]);
        assert!(ir.sees(t + FADE - 1, ON));
        assert!(!ir.sees(t + FADE, ON));
        // One dated before the last queued waits for it.
        ir.receive(t + 50, false);
        ir.receive(t + 20, true);
        assert_eq!(ir.incoming, [(t, true), (t + 50, false), (t + 50, true)]);
    }

    #[test]
    fn lit_tells_the_light_as_last_told() {
        let mut ir = Infrared::default();
        assert!(!ir.lit());
        ir.receive(100, true);
        assert!(ir.lit());
        ir.advance(100, OFF);
        assert!(ir.incoming.is_empty() && ir.lit());
        ir.receive(200, false);
        assert!(!ir.lit());
        ir.incoming.clear();
        assert!(ir.lit());
    }

    #[test]
    fn advancing_to_the_same_dot_again_changes_nothing() {
        let (mut ir, t) = faded();
        for input in [ON, OWN, OFF] {
            let before = ir.clone();
            ir.advance(t, input);
            assert_eq!(ir, before);
        }
    }

    #[test]
    fn one_long_stretch_keeps_every_threshold() {
        // Warm-up, a fade gone well past, a recovery to the dot, and light again.
        let mut ir = Infrared::default();
        let (off, on) = (WARM_UP + 3 * FADE, WARM_UP + 4 * FADE);
        ir.receive(0, true);
        ir.receive(off, false);
        ir.receive(on, true);
        let turns = [WARM_UP, WARM_UP + FADE, on, on + FADE];
        for (i, t) in turns.into_iter().enumerate() {
            let seen = i % 2 == 0;
            assert_eq!((ir.sees(t - 1, ON), ir.sees(t, ON)), (!seen, seen), "at {t}");
        }
    }

    #[test]
    fn many_small_steps_are_as_one() {
        let mut seed = 1u64;
        let mut random = |below: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % below
        };
        let (mut seen, mut unseen) = (0, 0);
        for _ in 0..300 {
            let mut once = Infrared::default();
            let mut steps = once.clone();
            for _ in 0..12 {
                let input = Input { on: random(5) > 0, own: random(4) == 0 };
                let end = once.now + 1 + random(2 * FADE);
                let mut at = once.now;
                for _ in 0..random(6) {
                    at += random(FADE);
                    let light = random(2) == 0;
                    once.receive(at, light);
                    steps.receive(at, light);
                }
                while steps.now < end {
                    // Often right on the next change, or a dot to either side.
                    let next = steps.incoming.front().map_or(end, |edge| edge.0);
                    let to = match random(4) {
                        0 => next,
                        1 => (next + random(3)).saturating_sub(1),
                        2 => steps.now + random(4),
                        _ => steps.now + random(2000),
                    };
                    let to = to.clamp(steps.now, end);
                    steps.advance(to, input);
                    let sees = steps.sees(to, input);
                    assert_eq!(once.sees(to, input), sees);
                    if sees { seen += 1 } else { unseen += 1 }
                }
                once.advance(end, input);
                assert_eq!(once, steps);
            }
        }
        assert!(seen > 1000 && unseen > 1000);
    }
}
