//! MBC3's real-time clock (Pan Docs, "MBC3"), and its footer in a save file (BGB's "MBC3 RTC save
//! format", <https://bgb.bircd.org/rtcsave.html>).

use crate::CLOCK_HZ;

// Ticks in a dot: each fast-forward speed up to 8 divides it, so a frame at any of them is whole.
pub(crate) const TICKS_PER_DOT: u64 = 840;
const TICKS_PER_SECOND: u64 = CLOCK_HZ as u64 * TICKS_PER_DOT;
// A clock this far ahead of the host's was set by a host clock since put back.
const AHEAD_MS: u64 = 60_000;

const SECONDS: usize = 0;
const MINUTES: usize = 1;
const HOURS: usize = 2;
const DAYS: usize = 3;
const DAYS_HIGH: usize = 4;
const HALT: u8 = 0x40;
const CARRY: u8 = 0x80;
const MASKS: [u8; 5] = [0x3F, 0x3F, 0x1F, 0xFF, 0xC1];

// The footer: the live and the latched registers in 4 bytes each, then the time, which the old
// short form has in 32 bits.
pub(crate) const FOOTER_LEN: usize = 48;
pub(crate) const SHORT_FOOTER_LEN: usize = 44;
const FOOTER_TIME: usize = 40;
const UNKNOWN_TIME: u64 = 0x7FFF_FFFF_7FFF_FFFF;

/// All but the counting registers, which the cartridge state keeps as `rtc`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Clock {
    latched: [u8; 5],
    latch_armed: bool,
    // Into the second under way.
    ticks: u64,
    // When the registers were true, in Unix ms, and the ticks that ran since.
    at_ms: Option<u64>,
    since: u64,
}

impl Clock {
    pub fn disarm_latch(&mut self) {
        self.latch_armed = false;
    }

    /// A write to 0x6000-0x7FFF: 0x00 then 0x01 latches the registers.
    pub fn write_latch(&mut self, regs: &[u8; 5], value: u8) {
        if self.latch_armed && value == 0x01 {
            self.latched = *regs;
        }
        self.latch_armed = value == 0x00;
    }

    pub fn read(&self, reg: usize) -> u8 {
        self.latched[reg]
    }

    /// Whether the write changed the register.
    pub fn write(&mut self, regs: &mut [u8; 5], reg: usize, value: u8) -> bool {
        let value = value & MASKS[reg];
        if reg == SECONDS {
            self.ticks = 0;
        }
        self.latched[reg] = value;
        std::mem::replace(&mut regs[reg], value) != value
    }

    pub fn run(&mut self, regs: &mut [u8; 5], ticks: u64) {
        self.since += ticks;
        if regs[DAYS_HIGH] & HALT != 0 {
            return;
        }
        let ticks = self.ticks as u128 + ticks as u128;
        self.ticks = (ticks % TICKS_PER_SECOND as u128) as u64;
        add_seconds(regs, (ticks / TICKS_PER_SECOND as u128) as u64);
    }

    /// Runs the clock up to `now_ms` when it is behind by `at_least_ms` or more, and says whether
    /// it did. A clock that never knew the time, or is far ahead, takes `now_ms` as it stands.
    pub fn catch_up(&mut self, regs: &mut [u8; 5], now_ms: u64, at_least_ms: u64) -> bool {
        let Some(at) = self.moment_ms() else {
            self.adopt(now_ms);
            return false;
        };
        if at > now_ms.saturating_add(AHEAD_MS) {
            self.adopt(now_ms);
            return false;
        }
        let behind = now_ms.saturating_sub(at);
        if behind == 0 || behind < at_least_ms {
            return false;
        }
        let ticks = behind as u128 * TICKS_PER_SECOND as u128 / 1000;
        self.run(regs, ticks.min(u64::MAX as u128) as u64);
        self.adopt(now_ms);
        true
    }

    fn moment_ms(&self) -> Option<u64> {
        let since = self.since as u128 * 1000 / TICKS_PER_SECOND as u128;
        self.at_ms?.checked_add(since.try_into().ok()?)
    }

    fn adopt(&mut self, now_ms: u64) {
        self.at_ms = Some(now_ms);
        self.since = 0;
    }

    /// Appends the clock to a save file.
    pub fn footer(&self, regs: &[u8; 5], out: &mut Vec<u8>) {
        for &value in regs.iter().chain(&self.latched) {
            out.extend(u32::from(value).to_le_bytes());
        }
        out.extend(self.second_began().unwrap_or(UNKNOWN_TIME).to_le_bytes());
    }

    /// Takes the clock from a save file's footer. One of another length changes nothing and
    /// returns false.
    pub fn load_footer(&mut self, regs: &mut [u8; 5], footer: &[u8]) -> bool {
        if footer.len() != FOOTER_LEN && footer.len() != SHORT_FOOTER_LEN {
            return false;
        }
        for reg in 0..5 {
            regs[reg] = footer[4 * reg] & MASKS[reg];
            self.latched[reg] = footer[4 * (5 + reg)] & MASKS[reg];
        }
        let mut time = [0; 8];
        time[..footer.len() - FOOTER_TIME].copy_from_slice(&footer[FOOTER_TIME..]);
        self.ticks = 0;
        self.at_ms = u64::from_le_bytes(time).checked_mul(1000);
        self.since = 0;
        true
    }

    // In Unix seconds, to the nearest: a load starts a second there, so the part of a second that
    // the registers leave out is not lost.
    fn second_began(&self) -> Option<u64> {
        let into_ms = self.ticks as u128 * 1000 / TICKS_PER_SECOND as u128;
        let began_ms = self.moment_ms()?.saturating_sub(into_ms as u64);
        Some(began_ms.saturating_add(500) / 1000)
    }
}

// One second as the counters take it: a register out of its range counts up to its mask and
// wraps to 0 without carrying.
fn tick(regs: &mut [u8; 5]) {
    for (reg, end) in [(SECONDS, 60), (MINUTES, 60), (HOURS, 24)] {
        let next = regs[reg].wrapping_add(1);
        if next != end {
            regs[reg] = next & MASKS[reg];
            return;
        }
        regs[reg] = 0;
    }
    let days = day_count(regs) + 1;
    set_days(regs, days);
}

fn add_seconds(regs: &mut [u8; 5], mut seconds: u64) {
    while seconds > 0 && (regs[SECONDS] >= 60 || regs[MINUTES] >= 60 || regs[HOURS] >= 24) {
        tick(regs);
        seconds -= 1;
    }
    if seconds == 0 {
        return;
    }
    let total = u64::from(regs[SECONDS])
        + 60 * u64::from(regs[MINUTES])
        + 3600 * u64::from(regs[HOURS])
        + seconds;
    regs[SECONDS] = (total % 60) as u8;
    regs[MINUTES] = (total / 60 % 60) as u8;
    regs[HOURS] = (total / 3600 % 24) as u8;
    set_days(regs, day_count(regs) + total / 86_400);
}

fn day_count(regs: &[u8; 5]) -> u64 {
    u64::from(regs[DAYS]) | u64::from(regs[DAYS_HIGH] & 1) << 8
}

fn set_days(regs: &mut [u8; 5], days: u64) {
    let carry = if days > 0x1FF { CARRY } else { 0 };
    let days = days & 0x1FF;
    regs[DAYS] = days as u8;
    regs[DAYS_HIGH] = regs[DAYS_HIGH] & (HALT | CARRY) | carry | (days >> 8) as u8;
}

crate::state::snapshot!(Clock {
    latched: [u8; 5],
    latch_armed: bool,
    ticks: u64,
    at_ms: Option<u64>,
    since: u64,
});

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: u64 = TICKS_PER_SECOND;

    fn stepped(mut regs: [u8; 5], seconds: u64) -> [u8; 5] {
        for _ in 0..seconds {
            tick(&mut regs);
        }
        regs
    }

    #[test]
    fn adding_seconds_at_once_counts_as_one_by_one() {
        let starts = [
            [0, 0, 0, 0, 0],
            [59, 59, 23, 0xFF, 0],
            [59, 59, 23, 0xFF, 1],
            [62, 61, 30, 3, 0x80],
            [30, 63, 23, 0xFF, 1],
        ];
        for start in starts {
            for seconds in [1, 2, 59, 61, 3599, 3601, 86_399, 86_401, 200_000] {
                let mut regs = start;
                add_seconds(&mut regs, seconds);
                assert_eq!(regs, stepped(start, seconds), "{start:?} + {seconds}");
            }
        }
    }

    #[test]
    fn a_register_out_of_range_wraps_without_carrying() {
        assert_eq!(stepped([63, 0, 0, 0, 0], 1), [0, 0, 0, 0, 0]);
        assert_eq!(stepped([59, 63, 0, 0, 0], 1), [0, 0, 0, 0, 0]);
        assert_eq!(stepped([59, 59, 31, 0, 0], 1), [0, 0, 0, 0, 0]);
    }

    #[test]
    fn the_day_counter_overflows_into_the_carry_which_stays() {
        let mut regs = [59, 59, 23, 0xFF, 1];
        add_seconds(&mut regs, 1);
        assert_eq!(regs, [0, 0, 0, 0, CARRY]);
        add_seconds(&mut regs, 86_400);
        assert_eq!(regs, [0, 0, 0, 1, CARRY]);
    }

    #[test]
    fn a_halted_clock_stands_and_a_written_second_starts_whole() {
        let mut clock = Clock::default();
        let mut regs = [0; 5];
        clock.run(&mut regs, SECOND / 2);
        clock.write(&mut regs, DAYS_HIGH, HALT);
        clock.run(&mut regs, 10 * SECOND);
        assert_eq!(regs[SECONDS], 0);
        clock.write(&mut regs, DAYS_HIGH, 0);
        clock.write(&mut regs, SECONDS, 5);
        clock.run(&mut regs, SECOND - 1);
        assert_eq!(regs[SECONDS], 5);
        clock.run(&mut regs, 1);
        assert_eq!(regs[SECONDS], 6);
    }

    #[test]
    fn the_game_reads_what_it_latched() {
        let mut clock = Clock::default();
        let mut regs = [0; 5];
        clock.run(&mut regs, 3 * SECOND);
        assert_eq!(clock.read(SECONDS), 0);
        clock.write_latch(&regs, 1);
        assert_eq!(clock.read(SECONDS), 0, "a latch takes 0x00 first");
        clock.write_latch(&regs, 0);
        clock.write_latch(&regs, 1);
        clock.run(&mut regs, SECOND);
        assert_eq!((clock.read(SECONDS), regs[SECONDS]), (3, 4));
    }

    #[test]
    fn writes_are_masked_and_report_a_change() {
        let mut clock = Clock::default();
        let mut regs = [0; 5];
        assert!(clock.write(&mut regs, DAYS_HIGH, 0xFF));
        assert_eq!(regs[DAYS_HIGH], 0xC1);
        assert!(!clock.write(&mut regs, DAYS_HIGH, 0xC1));
        assert_eq!(clock.read(DAYS_HIGH), 0xC1);
    }

    #[test]
    fn catching_up_runs_to_the_host_time_and_never_back() {
        let mut clock = Clock::default();
        let mut regs = [0; 5];
        assert!(
            !clock.catch_up(&mut regs, 1_000_000, 0),
            "the first time is taken"
        );
        assert_eq!(regs, [0; 5]);
        assert!(clock.catch_up(&mut regs, 1_000_000 + 90_061_000, 1000));
        assert_eq!(regs, [1, 1, 1, 1, 0]);
        clock.run(&mut regs, 30 * SECOND);
        assert!(
            !clock.catch_up(&mut regs, 1_000_000 + 90_061_000, 0),
            "ahead"
        );
        assert_eq!(regs[SECONDS], 31);
        assert!(!clock.catch_up(&mut regs, 1_000_000 + 90_061_000 + 30_500, 1000));
        assert!(clock.catch_up(&mut regs, 1_000_000 + 90_061_000 + 31_000, 1000));
        assert_eq!(regs[SECONDS], 32);
    }

    #[test]
    fn a_clock_far_ahead_takes_the_host_time() {
        let mut clock = Clock::default();
        let mut regs = [0; 5];
        clock.catch_up(&mut regs, 10_000_000, 0);
        assert!(!clock.catch_up(&mut regs, 10_000_000 - AHEAD_MS - 1, 0));
        assert!(clock.catch_up(&mut regs, 10_000_000 - AHEAD_MS + 2000, 1000));
        assert_eq!(regs[SECONDS], 2);
    }

    fn footer_of(clock: &Clock, regs: &[u8; 5]) -> Vec<u8> {
        let mut out = Vec::new();
        clock.footer(regs, &mut out);
        out
    }

    fn time_in(footer: &[u8]) -> u64 {
        u64::from_le_bytes(footer[40..].try_into().unwrap())
    }

    #[rustfmt::skip]
    const FOOTER: [u8; 48] = [
        1, 0, 0, 0,
        2, 0, 0, 0,
        3, 0, 0, 0,
        4, 0, 0, 0,
        0x81, 0, 0, 0,
        5, 0, 0, 0,
        6, 0, 0, 0,
        7, 0, 0, 0,
        8, 0, 0, 0,
        0x40, 0, 0, 0,
        0x44, 0x33, 0x22, 0x11, 1, 0, 0, 0,
    ];

    #[test]
    fn the_footer_has_the_published_layout() {
        let clock = Clock {
            latched: [5, 6, 7, 8, 0x40],
            at_ms: Some(0x1_1122_3344 * 1000),
            ..Clock::default()
        };
        let mut out = vec![0xAA];
        clock.footer(&[1, 2, 3, 4, 0x81], &mut out);
        assert_eq!(out[0], 0xAA, "it goes after what is there");
        assert_eq!(out[1..], FOOTER);
    }

    #[test]
    fn a_footer_of_either_length_loads() {
        for (len, time) in [(48, 0x1_1122_3344), (44, 0x1122_3344)] {
            let mut clock = Clock {
                ticks: 7,
                since: 9,
                ..Clock::default()
            };
            let mut regs = [0; 5];
            assert!(clock.load_footer(&mut regs, &FOOTER[..len]));
            assert_eq!(regs, [1, 2, 3, 4, 0x81]);
            let loaded = Clock {
                latched: [5, 6, 7, 8, 0x40],
                at_ms: Some(time * 1000),
                ..Clock::default()
            };
            assert_eq!(clock, loaded, "{len} bytes");
        }
    }

    #[test]
    fn a_footer_of_another_length_changes_nothing() {
        let before = Clock {
            latched: [9; 5],
            latch_armed: true,
            ticks: 7,
            at_ms: Some(8),
            since: 9,
        };
        for len in [0, 1, 40, 43, 45, 47, 49, 96] {
            let mut clock = before.clone();
            let mut regs = [10; 5];
            assert!(!clock.load_footer(&mut regs, &vec![1; len]), "{len} bytes");
            assert_eq!((clock, regs), (before.clone(), [10; 5]), "{len} bytes");
        }
    }

    #[test]
    fn loaded_registers_are_masked() {
        let mut clock = Clock::default();
        let mut regs = [0; 5];
        assert!(clock.load_footer(&mut regs, &[0xFF; 48]));
        assert_eq!(regs, [0x3F, 0x3F, 0x1F, 0xFF, 0xC1]);
        assert_eq!(clock.latched, [0x3F, 0x3F, 0x1F, 0xFF, 0xC1]);
    }

    #[test]
    fn the_saved_time_is_when_the_second_began_to_the_nearest() {
        // The host's time in ms, the ms run since, the time saved.
        let cases = [
            (10_000, 0, 10),
            (10_499, 0, 10),
            (10_500, 0, 11),
            (10_000, 900, 10),
            (10_000, 2900, 12),
            (10_600, 900, 11),
            (0, 900, 0),
        ];
        for (at_ms, run_ms, time) in cases {
            let mut clock = Clock::default();
            let mut regs = [0; 5];
            clock.catch_up(&mut regs, at_ms, 0);
            clock.run(&mut regs, run_ms * SECOND / 1000);
            assert_eq!(time_in(&footer_of(&clock, &regs)), time, "{at_ms} + {run_ms}");
        }
        let early = Clock {
            ticks: SECOND * 9 / 10,
            at_ms: Some(100),
            ..Clock::default()
        };
        assert_eq!(time_in(&footer_of(&early, &[0; 5])), 0, "not below zero");
    }

    #[test]
    fn many_saves_and_loads_do_not_make_the_clock_drift() {
        let mut clock = Clock::default();
        let mut regs = [0; 5];
        let start = 10_400;
        clock.catch_up(&mut regs, start, 0);
        for round in 1..=1000 {
            let footer = footer_of(&clock, &regs);
            clock = Clock::default();
            assert!(clock.load_footer(&mut regs, &footer));
            clock.catch_up(&mut regs, start + round * 1234, 0);
        }
        assert_eq!(regs, [34, 20, 0, 0, 0], "1234 seconds");
    }

    #[test]
    fn a_time_that_is_not_known_is_saved_and_loaded_as_such() {
        let unknown = [0xFF, 0xFF, 0xFF, 0x7F, 0xFF, 0xFF, 0xFF, 0x7F];
        let mut clock = Clock::default();
        let mut regs = [0; 5];
        clock.run(&mut regs, 3 * SECOND);
        let footer = footer_of(&clock, &regs);
        assert_eq!(footer[40..], unknown);

        clock.catch_up(&mut regs, 10_000, 0);
        assert!(clock.load_footer(&mut regs, &footer));
        assert_eq!(clock.at_ms, None);
        assert!(!clock.catch_up(&mut regs, 50_000, 0), "the first time is taken");
        assert_eq!(regs, [3, 0, 0, 0, 0]);
    }
}
