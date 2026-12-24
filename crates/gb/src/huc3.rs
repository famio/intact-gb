//! HuC-3's clock (Pan Docs, "HuC-3"): a minute-of-day and a day counter the game reaches
//! through a mailbox of 4-bit commands. A save's footer holds the clock as FlashGBX 3.37, a
//! cartridge reader, backs it up, then the event time.

use crate::CLOCK_HZ;
use crate::huc3_tone::{self, Step};
use crate::rtc::TICKS_PER_DOT;

const TICKS_PER_MINUTE: u64 = CLOCK_HZ as u64 * TICKS_PER_DOT * 60;
const MINUTES_PER_DAY: u16 = 1440;
// A clock this far ahead of the host's was set by a host clock since put back.
const AHEAD_MS: u64 = 60_000;

// Where the mailbox's addresses lead: the time copied in or out, the counters themselves and
// the event time.
const IO: usize = 0x00;
const IO_LEN: usize = 7;
const MINUTES: usize = 0x10;
const DAYS: usize = 0x13;
const EVENT: usize = 0x58;
const EVENT_ON: usize = 0x5F;
// The tone extended command 0xE plays, low nibble then high.
const TONE: usize = 0x26;

/// The footer's length as written, and without the event time, as FlashGBX leaves it.
pub(crate) const FOOTER_LEN: usize = 16;
pub(crate) const FLASHGBX_FOOTER_LEN: usize = 12;

/// The clock's counters and its 256 4-bit cells, with the mailbox's address and answer.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Huc3Clock {
    minutes: u16,
    days: u16,
    // Into the minute under way.
    ticks: u64,
    // When the counters were true, in Unix ms, and the ticks that ran since.
    at_ms: Option<u64>,
    since: u64,
    cells: [u8; 0x100],
    address: u8,
    answer: u8,
    // Whether the last command was extended command 0xE, which a second one makes play.
    armed: bool,
    // The tone playing: the dot it started at and its 0x26/0x27 nibbles.
    tone: Option<u64>,
    tone_nibbles: [u8; 2],
}

impl Default for Huc3Clock {
    fn default() -> Self {
        Self {
            minutes: 0,
            days: 0,
            ticks: 0,
            at_ms: None,
            since: 0,
            cells: [0; 0x100],
            address: 0,
            answer: 0,
            armed: false,
            tone: None,
            tone_nibbles: [0; 2],
        }
    }
}

impl Huc3Clock {
    /// A command written to the mailbox at dot `now`: bits 6-4 the command, 3-0 its argument.
    /// Says whether it set the clock.
    pub fn command(&mut self, value: u8, now: u64) -> bool {
        let argument = value & 0x0F;
        let armed = std::mem::replace(&mut self.armed, false);
        match value >> 4 & 7 {
            1 => {
                self.answer = self.cell(self.address as usize);
                self.address = self.address.wrapping_add(1);
            }
            3 => {
                let set = self.set_cell(self.address as usize, argument);
                self.address = self.address.wrapping_add(1);
                return set;
            }
            4 => self.address = self.address & 0xF0 | argument,
            5 => self.address = self.address & 0x0F | argument << 4,
            6 => match argument {
                0 => {
                    for i in 0..IO_LEN {
                        self.cells[IO + i] = self.time_nibble(i);
                    }
                }
                1 => {
                    let nibbles = |from: usize, len: usize| {
                        (0..len).fold(0u16, |n, i| n | (self.cells[from + i] as u16) << (i * 4))
                    };
                    let (minutes, days) = (nibbles(IO, 3), nibbles(IO + 3, 4));
                    let changed = (minutes, days) != (self.minutes, self.days);
                    if changed {
                        self.move_event((self.minutes, self.days), (minutes, days));
                    }
                    (self.minutes, self.days, self.ticks) = (minutes, days, 0);
                    return changed;
                }
                // Status: games wait for 1 before they start.
                2 => self.answer = 1,
                0xE if armed => {
                    let nibbles = [self.cells[TONE], self.cells[TONE + 1]];
                    if !huc3_tone::steps(nibbles[0], nibbles[1]).is_empty() {
                        (self.tone, self.tone_nibbles) = (Some(now), nibbles);
                    }
                }
                0xE => self.armed = true,
                _ => {}
            },
            _ => {}
        }
        false
    }

    // Moves the event time as the clock is set from one time to another, both in minutes and days,
    // so that as long remains until the event (Pan Docs). Its days have 12 bits.
    fn move_event(&mut self, from: (u16, u16), to: (u16, u16)) {
        let total = |(minutes, days): (u16, u16)| {
            i64::from(days) * i64::from(MINUTES_PER_DAY) + i64::from(minutes)
        };
        let nibbles = |cells: &[u8]| cells.iter().rfold(0, |n, &cell| n << 4 | u16::from(cell));
        let event = (
            nibbles(&self.cells[EVENT..EVENT + 3]),
            nibbles(&self.cells[EVENT + 3..EVENT + 6]),
        );
        let moved = (total(event) + total(to) - total(from)).rem_euclid(total((0, 0x1000)));
        let minutes = moved % i64::from(MINUTES_PER_DAY);
        let days = moved / i64::from(MINUTES_PER_DAY);
        for i in 0..3 {
            self.cells[EVENT + i] = (minutes >> (i * 4) & 0x0F) as u8;
            self.cells[EVENT + 3 + i] = (days >> (i * 4) & 0x0F) as u8;
        }
    }

    fn tone_steps(&self) -> Vec<Step> {
        huc3_tone::steps(self.tone_nibbles[0], self.tone_nibbles[1])
    }

    /// Whether a tone is still playing at dot `now`, which keeps the semaphore busy.
    pub fn busy(&self, now: u64) -> bool {
        self.tone
            .is_some_and(|from| now < from + huc3_tone::length(&self.tone_steps()))
    }

    /// The speaker's level at dot `now`.
    pub fn speaker_level(&self, now: u64) -> i32 {
        match self.tone {
            Some(from) if now >= from => huc3_tone::level_at(&self.tone_steps(), now - from),
            _ => 0,
        }
    }

    /// The speaker's level changes in dots `from..to`, as (dot, level); a tone over by `to` is
    /// let go.
    pub fn speaker_changes(&mut self, from: u64, to: u64, out: &mut Vec<(u64, i32)>) {
        let Some(start) = self.tone else {
            return;
        };
        let steps = self.tone_steps();
        let at = out.len();
        let window = (from.saturating_sub(start), to.saturating_sub(start));
        huc3_tone::changes(&steps, window.0, window.1, out);
        for change in &mut out[at..] {
            change.0 += start;
        }
        if to >= start + huc3_tone::length(&steps) {
            self.tone = None;
        }
    }

    /// What the mailbox answers with.
    pub fn answer(&self) -> u8 {
        self.answer
    }

    // Minutes in three cells, then days in four.
    fn time_nibble(&self, i: usize) -> u8 {
        let value = if i < 3 {
            self.minutes >> (i * 4)
        } else {
            self.days >> ((i - 3) * 4)
        };
        (value & 0x0F) as u8
    }

    fn cell(&self, at: usize) -> u8 {
        match at {
            MINUTES..=0x12 => (self.minutes >> ((at - MINUTES) * 4) & 0x0F) as u8,
            DAYS..=0x15 => (self.days >> ((at - DAYS) * 4) & 0x0F) as u8,
            _ => self.cells[at],
        }
    }

    // Whether the write set the clock.
    fn set_cell(&mut self, at: usize, value: u8) -> bool {
        let field = match at {
            MINUTES..=0x12 => Some((&mut self.minutes, (at - MINUTES) * 4)),
            DAYS..=0x15 => Some((&mut self.days, (at - DAYS) * 4)),
            _ => None,
        };
        if let Some((counter, shift)) = field {
            let next = *counter & !(0x0F << shift) | (value as u16) << shift;
            return std::mem::replace(counter, next) != next;
        }
        let changed = self.cells[at] != value;
        self.cells[at] = value;
        changed && (EVENT..=EVENT_ON).contains(&at)
    }

    pub fn run(&mut self, ticks: u64) {
        self.since += ticks;
        let ticks = self.ticks as u128 + ticks as u128;
        self.ticks = (ticks % TICKS_PER_MINUTE as u128) as u64;
        self.add_minutes((ticks / TICKS_PER_MINUTE as u128) as u64);
    }

    fn add_minutes(&mut self, minutes: u64) {
        // A minute counter the game set past the day's end runs on to its 12 bits' end first.
        let total = self.minutes as u64 + minutes;
        if self.minutes >= MINUTES_PER_DAY {
            let wrapped = total.min(0x1000);
            self.minutes = (wrapped & 0xFFF) as u16;
            if wrapped < 0x1000 {
                return;
            }
            return self.add_minutes(total - 0x1000);
        }
        self.minutes = (total % MINUTES_PER_DAY as u64) as u16;
        let days = self.days as u64 + total / MINUTES_PER_DAY as u64;
        self.days = (days & 0xFFFF) as u16;
    }

    /// Runs the clock up to `now_ms` when it is behind by `at_least_ms` or more, and says whether
    /// it did. A clock that never knew the time, or is far ahead, takes `now_ms` as it stands.
    pub fn catch_up(&mut self, now_ms: u64, at_least_ms: u64) -> bool {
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
        let ticks = behind as u128 * (TICKS_PER_MINUTE / 60) as u128 / 1000;
        self.run(ticks.min(u64::MAX as u128) as u64);
        self.adopt(now_ms);
        true
    }

    fn moment_ms(&self) -> Option<u64> {
        let since = self.since as u128 * 60_000 / TICKS_PER_MINUTE as u128;
        self.at_ms?.checked_add(since.try_into().ok()?)
    }

    fn adopt(&mut self, now_ms: u64) {
        self.at_ms = Some(now_ms);
        self.since = 0;
    }

    // The Unix time in seconds the minute under way began at; 0 when the time is not known.
    fn minute_began(&self) -> u64 {
        let into = self.ticks as u128 * 60_000 / TICKS_PER_MINUTE as u128;
        self.moment_ms().map_or(0, |at| {
            at.saturating_sub(into as u64).saturating_add(500) / 1000
        })
    }

    /// Appends the clock as a save keeps it after the cartridge's RAM.
    pub fn footer(&self, out: &mut Vec<u8>) {
        let counters = self.minutes as u32 | (self.days as u32) << 12;
        let event = self.cells[EVENT..=EVENT_ON]
            .iter()
            .rfold(0u32, |n, &cell| n << 4 | cell as u32);
        out.extend(counters.to_le_bytes());
        out.extend(self.minute_began().to_le_bytes());
        out.extend(event.to_le_bytes());
    }

    /// Takes the clock from a save's footer and says whether its length was one it knows.
    pub fn load_footer(&mut self, footer: &[u8]) -> bool {
        if ![FOOTER_LEN, FLASHGBX_FOOTER_LEN].contains(&footer.len()) {
            return false;
        }
        let number = |bytes: &[u8]| bytes.iter().rfold(0u64, |n, &byte| n << 8 | byte as u64);
        let counters = number(&footer[..4]);
        self.minutes = (counters & 0xFFF) as u16;
        self.days = (counters >> 12 & 0xFFFF) as u16;
        self.ticks = 0;
        self.since = 0;
        self.at_ms = match number(&footer[4..12]) {
            0 => None,
            seconds => seconds.checked_mul(1000),
        };
        let event = number(&footer[12..]);
        for (i, cell) in self.cells[EVENT..=EVENT_ON].iter_mut().enumerate() {
            *cell = (event >> (i * 4) & 0x0F) as u8;
        }
        true
    }
}

crate::state::snapshot!(Huc3Clock {
    minutes: u16,
    days: u16,
    ticks: u64,
    at_ms: Option<u64>,
    since: u64,
    cells: [u8; 0x100],
    address: u8,
    answer: u8,
    armed: bool,
    tone: Option<u64>,
    tone_nibbles: [u8; 2],
});

#[cfg(test)]
mod tests {
    use super::*;

    fn read(clock: &mut Huc3Clock, address: u8, len: usize) -> Vec<u8> {
        clock.command(0x40 | address & 0x0F, 0);
        clock.command(0x50 | address >> 4, 0);
        (0..len)
            .map(|_| {
                clock.command(0x10, 0);
                clock.answer()
            })
            .collect()
    }

    #[test]
    fn the_time_is_copied_out_and_back_through_the_mailbox() {
        let mut clock = Huc3Clock::default();
        assert!(
            !clock.command(0x62, 0) && clock.answer() == 1,
            "status says ready"
        );
        clock.command(0x40, 0);
        clock.command(0x50, 0);
        // 0x123 minutes, 0x0456 days.
        for nibble in [3, 2, 1, 6, 5, 4, 0] {
            clock.command(0x30 | nibble, 0);
        }
        assert_eq!(
            (clock.minutes, clock.days),
            (0, 0),
            "not until it is copied in"
        );
        assert!(clock.command(0x61, 0));
        assert_eq!((clock.minutes, clock.days), (0x123, 0x456));
        clock.run(TICKS_PER_MINUTE * (MINUTES_PER_DAY as u64 - 0x123 + 2));
        assert_eq!((clock.minutes, clock.days), (2, 0x457));
        clock.command(0x60, 0);
        assert_eq!(read(&mut clock, 0x00, 7), [2, 0, 0, 7, 5, 4, 0]);
        assert_eq!(read(&mut clock, 0x10, 6), [2, 0, 0, 7, 5, 4]);
    }

    #[test]
    fn setting_the_clock_moves_the_event_time_along() {
        // The clock before, the time it is set to, the event before and after: minutes, days.
        let cases = [
            ((100, 5), (110, 5), (700, 5), (710, 5)),
            ((110, 5), (100, 5), (5, 6), (1435, 5)),
            ((0, 0), (1439, 9), (2, 1), (1, 11)),
            ((0, 5), (0, 2), (30, 1), (30, 4094)),
            ((0, 2), (0, 5), (30, 4094), (30, 1)),
            ((100, 5), (100, 5), (700, 5), (700, 5)),
        ];
        let write = |clock: &mut Huc3Clock, address: u8, (minutes, days): (u16, u16)| {
            clock.command(0x40 | address & 0x0F, 0);
            clock.command(0x50 | address >> 4, 0);
            for value in [minutes, days] {
                for i in 0..3 {
                    clock.command(0x30 | (value >> (i * 4) & 0x0F) as u8, 0);
                }
            }
        };
        for (before, set, event, moved) in cases {
            let mut clock = Huc3Clock {
                minutes: before.0,
                days: before.1,
                ..Default::default()
            };
            write(&mut clock, 0x58, event);
            clock.command(0x31, 0);
            clock.command(0x32, 0);
            write(&mut clock, 0x00, set);
            assert_eq!(clock.command(0x61, 0), before != set);
            assert_eq!((clock.minutes, clock.days), set);
            let cells = read(&mut clock, 0x58, 8);
            let number = |cells: &[u8]| cells.iter().rfold(0, |n, &cell| n << 4 | cell as u16);
            assert_eq!((number(&cells[..3]), number(&cells[3..6])), moved, "{before:?} to {set:?}");
            assert_eq!(cells[6..], [1, 2], "the cells after it stay");
        }
    }

    // 0x123 minutes, 0x4567 days, the minute begun at 0x6543_2100 s, event cells 1 to 8.
    const FOOTER: [u8; 16] = [
        0x23, 0x71, 0x56, 0x04, // counters
        0x00, 0x21, 0x43, 0x65, 0x00, 0x00, 0x00, 0x00, // time
        0x21, 0x43, 0x65, 0x87, // event
    ];

    fn footer(clock: &Huc3Clock) -> Vec<u8> {
        let mut out = Vec::new();
        clock.footer(&mut out);
        out
    }

    fn footer_time(clock: &Huc3Clock) -> u64 {
        u64::from_le_bytes(footer(clock)[4..12].try_into().unwrap())
    }

    // The clock FOOTER holds, with everything a footer does not hold set too.
    fn busy_clock() -> Huc3Clock {
        let mut clock = Huc3Clock {
            minutes: 0x123,
            days: 0x4567,
            at_ms: Some(0x6543_2100 * 1000),
            cells: [9; 0x100],
            address: 0x34,
            answer: 5,
            armed: true,
            tone: Some(77),
            tone_nibbles: [1, 2],
            ..Default::default()
        };
        clock.cells[EVENT..=EVENT_ON].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        clock
    }

    #[test]
    fn the_footer_is_appended_byte_for_byte() {
        let mut out = vec![0xAA];
        busy_clock().footer(&mut out);
        assert_eq!(out[0], 0xAA);
        assert_eq!(out[1..], FOOTER);
        assert_eq!(FOOTER.len(), FOOTER_LEN);
    }

    #[test]
    fn a_loaded_footer_sets_the_clock_and_leaves_the_rest() {
        let mut clock = Huc3Clock {
            minutes: 1,
            days: 2,
            ticks: 3,
            at_ms: Some(4),
            since: 5,
            ..busy_clock()
        };
        clock.cells[EVENT..=EVENT_ON].fill(0xF);
        assert!(clock.load_footer(&FOOTER));
        assert_eq!(clock, busy_clock());
    }

    #[test]
    fn a_flashgbx_footer_clears_the_event_time() {
        let mut clock = busy_clock();
        clock.minutes = 0;
        clock.at_ms = None;
        assert!(clock.load_footer(&FOOTER[..FLASHGBX_FOOTER_LEN]));
        let mut expected = busy_clock();
        expected.cells[EVENT..=EVENT_ON].fill(0);
        assert_eq!(clock, expected);
    }

    #[test]
    fn a_footer_of_another_length_changes_nothing() {
        let mut clock = busy_clock();
        clock.run(1234);
        let before = clock.clone();
        for len in (0..40).filter(|len| ![12, 16].contains(len)) {
            assert!(!clock.load_footer(&vec![0x11; len]), "{len}");
            assert_eq!(clock, before, "{len}");
        }
    }

    #[test]
    fn the_footer_has_the_nearest_second_the_minute_began_at() {
        let second = TICKS_PER_MINUTE / 60;
        let time = |at_ms, ticks, since| {
            footer_time(&Huc3Clock {
                at_ms: Some(at_ms),
                ticks,
                since,
                ..Default::default()
            })
        };
        assert_eq!(time(100_499, 0, 0), 100);
        assert_eq!(time(100_500, 0, 0), 101);
        assert_eq!(time(100_000, 20 * second, 0), 80);
        assert_eq!(time(100_000, 20 * second, 5 * second), 85);
        assert_eq!(time(10_000, 20 * second, 0), 0, "not below zero");
    }

    #[test]
    fn many_saves_and_loads_do_not_drift() {
        let (start, minute) = (1_700_000_000_000, 60_000);
        let mut clock = Huc3Clock::default();
        clock.catch_up(start, 0);
        let mut now = start;
        for _ in 0..10_000 {
            now += 37_123;
            clock.catch_up(now, 0);
            let saved = footer(&clock);
            clock = Huc3Clock::default();
            assert!(clock.load_footer(&saved));
            clock.catch_up(now, 0);
            let ran = (now - start) / minute;
            let shown = clock.days as u64 * MINUTES_PER_DAY as u64 + clock.minutes as u64;
            assert_eq!(shown, ran);
            assert_eq!(footer_time(&clock), (start + ran * minute) / 1000);
        }
    }

    #[test]
    fn a_time_not_known_is_zero_in_the_footer() {
        let mut clock = busy_clock();
        clock.at_ms = None;
        clock.run(TICKS_PER_MINUTE / 2);
        assert_eq!(footer_time(&clock), 0);
        for (seconds, at_ms) in [
            (0, None),
            (u64::MAX / 1000, Some(u64::MAX / 1000 * 1000)),
            (u64::MAX / 1000 + 1, None),
            (u64::MAX, None),
        ] {
            let mut saved = FOOTER;
            saved[4..12].copy_from_slice(&u64::to_le_bytes(seconds));
            let mut clock = busy_clock();
            assert!(clock.load_footer(&saved));
            assert_eq!(clock.at_ms, at_ms, "{seconds}");
            assert_eq!((clock.minutes, clock.days), (0x123, 0x4567));
        }
    }

    #[test]
    fn a_minute_counter_past_the_day_runs_to_its_end_before_it_wraps() {
        let mut clock = Huc3Clock {
            minutes: 0xFFE,
            ..Default::default()
        };
        clock.run(TICKS_PER_MINUTE);
        assert_eq!((clock.minutes, clock.days), (0xFFF, 0));
        clock.run(TICKS_PER_MINUTE * 3);
        assert_eq!((clock.minutes, clock.days), (2, 0));
    }
}
