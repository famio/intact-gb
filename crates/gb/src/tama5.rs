//! Bandai's TAMA5 cartridge (Tamagotchi 3, type 0xFD): 4-bit registers behind 0xA000/0xA001,
//! 32 bytes of RAM, and a TC8521 clock the cartridge's TAMA6 microcontroller reaches for the game.
//!
//! Sources (no emulator code): the gbdev forum thread "TAMA5 (WIP)" (registers, commands, the
//! clock's pages and how invalid BCD digits count, measured on carts), and FlashGBX 3.37's
//! cart-reader code, which fixes the save file's layout (RAM, then the clock's pages and when
//! they were read).

use crate::CLOCK_HZ;
use crate::rtc::TICKS_PER_DOT;

pub(crate) const RAM_LEN: usize = 32;
/// The clock as FlashGBX saves it: 4 pages of 16 nibbles, then when, in Unix seconds.
pub(crate) const FOOTER_LEN: usize = 0x28;

const TICKS_PER_SECOND: u64 = CLOCK_HZ as u64 * TICKS_PER_DOT;
// A clock this far ahead of the host's was set by a host clock since put back.
const AHEAD_MS: u64 = 60_000;

// The registers 0xA001 picks.
const ROM_LOW: usize = 0x0;
const ROM_HIGH: usize = 0x1;
const IN_LOW: usize = 0x4;
const IN_HIGH: usize = 0x5;
const COMMAND_HIGH: usize = 0x6;
const COMMAND_LOW: usize = 0x7;
const STATUS: usize = 0xA;
const OUT_LOW: usize = 0xC;
const OUT_HIGH: usize = 0xD;

// The clock's registers in a page.
const SECOND: usize = 0;
const SECOND_TENS: usize = 1;
const MINUTE: usize = 2;
const MINUTE_TENS: usize = 3;
const HOUR: usize = 4;
const HOUR_TENS: usize = 5;
const WEEKDAY: usize = 6;
const DAY: usize = 7;
const DAY_TENS: usize = 8;
const MONTH: usize = 9;
const MONTH_TENS: usize = 10;
const YEAR: usize = 11;
const YEAR_TENS: usize = 12;
// Page 1's: the 24-hour flag and the years since a leap year.
const HOURS_24: usize = 10;
const LEAP: usize = 11;
const PAGE_REGS: usize = 13;

// The PAGE register, shared by all pages.
const ALARM_ON: u8 = 0x4;
const TIMER_ON: u8 = 0x8;

// The bits each page's registers keep; the rest read 0.
const WIDTHS: [[u8; PAGE_REGS]; 4] = [
    [0xF, 0x7, 0xF, 0x7, 0xF, 0x3, 0x7, 0xF, 0x3, 0xF, 0x1, 0xF, 0xF],
    [0x0, 0x0, 0xF, 0x7, 0xF, 0x3, 0x7, 0xF, 0x3, 0x0, 0x1, 0x3, 0x0],
    [0xF; PAGE_REGS],
    [0xF; PAGE_REGS],
];

/// The mapper's registers, the TAMA6's answers and the clock.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Tama5 {
    // Whether 0x0A went to 0xA001, which wakes the mapper up.
    awake: bool,
    select: u8,
    regs: [u8; 16],
    out: [u8; 2],
    // The clock's four pages and its PAGE register.
    pages: [[u8; PAGE_REGS]; 4],
    page: u8,
    // Into the second under way.
    ticks: u64,
    // When the clock was true, in Unix ms, and the ticks that ran since.
    at_ms: Option<u64>,
    since: u64,
}

impl Default for Tama5 {
    fn default() -> Self {
        let mut pages = [[0; PAGE_REGS]; 4];
        // What FlashGBX sets a cleared clock to: 1 January, 24-hour, running.
        pages[0][DAY] = 1;
        pages[0][MONTH] = 1;
        pages[1][HOURS_24] = 1;
        Self {
            awake: false,
            select: 0,
            regs: [0; 16],
            out: [0; 2],
            pages,
            page: TIMER_ON,
            ticks: 0,
            at_ms: None,
            since: 0,
        }
    }
}

/// What a write did, for the cartridge around the mapper to follow.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    None,
    RomBank(u16),
    // The RAM byte at the address took a value.
    Ram(usize, u8),
    // The game set the clock.
    Clock,
}

impl Tama5 {
    /// A read of 0xA000-0xBFFF: 0xA000 shows the register 0xA001 picked.
    pub fn read(&self, addr: u16) -> u8 {
        if !self.awake || addr & 1 != 0 {
            return 0xFF;
        }
        // The upper four lines float high.
        match self.select as usize {
            STATUS => 0xF1,
            OUT_LOW => 0xF0 | self.out[0],
            OUT_HIGH => 0xF0 | self.out[1],
            _ => 0xFF,
        }
    }

    /// A write to 0xA000-0xBFFF, `ram` the cartridge's 32 bytes. A write of the command's low
    /// nibble runs it.
    pub fn write(&mut self, addr: u16, value: u8, ram: &[u8]) -> Effect {
        if addr & 1 != 0 {
            self.select = value & 0x0F;
            self.awake |= self.select as usize == STATUS;
            return Effect::None;
        }
        if !self.awake {
            return Effect::None;
        }
        let reg = self.select as usize;
        self.regs[reg] = value & 0x0F;
        match reg {
            ROM_LOW | ROM_HIGH => {
                let bank = self.regs[ROM_LOW] as u16 | (self.regs[ROM_HIGH] as u16 & 1) << 4;
                Effect::RomBank(bank)
            }
            COMMAND_LOW => self.run(ram),
            _ => Effect::None,
        }
    }

    fn run(&mut self, ram: &[u8]) -> Effect {
        let low = self.regs[COMMAND_LOW];
        let input = self.regs[IN_LOW] | self.regs[IN_HIGH] << 4;
        match self.regs[COMMAND_HIGH] {
            // RAM: bit 0 of the high nibble is the address's bit 4, bit 1 reads.
            high @ 0..=1 => Effect::Ram((high as usize) << 4 | low as usize, input),
            high @ 2..=3 => {
                let byte = ram[((high as usize & 1) << 4 | low as usize) % ram.len()];
                self.out = [byte & 0x0F, byte >> 4];
                Effect::None
            }
            high @ 4..=5 => self.tama6(high << 4 | low),
            // The clock as it is: register `IN_LOW` of page bits 1-2, read when bit 0 is set.
            8 => {
                let reg = self.regs[IN_LOW] as usize;
                let page = (low >> 1 & 3) as usize;
                if low & 1 != 0 {
                    self.out = [self.clock_reg(page, reg), 0];
                    return Effect::None;
                }
                // The TAMA6 keeps the shared registers from direct writes.
                let Some(&width) = WIDTHS[page].get(reg) else {
                    return Effect::None;
                };
                let value = self.regs[IN_HIGH] & width;
                match std::mem::replace(&mut self.pages[page][reg], value) == value {
                    true => Effect::None,
                    false => Effect::Clock,
                }
            }
            _ => Effect::None,
        }
    }

    fn clock_reg(&self, page: usize, reg: usize) -> u8 {
        match reg {
            0..PAGE_REGS => self.pages[page][reg],
            0xD => self.page,
            // TEST and RESET read 0.
            _ => 0,
        }
    }

    // The TAMA6's commands: values in and out are two BCD digits, the tens in the high nibble.
    fn tama6(&mut self, command: u8) -> Effect {
        let (ones, tens) = (self.regs[IN_LOW], self.regs[IN_HIGH]);
        let timer = &mut self.pages[0];
        let before = (*timer, self.page);
        match command {
            0x40 => self.page &= !TIMER_ON,
            0x41 => {
                self.page |= TIMER_ON;
                timer[SECOND] = 0;
                timer[SECOND_TENS] = 0;
                self.ticks = 0;
            }
            0x44 => {
                timer[MINUTE] = ones & WIDTHS[0][MINUTE];
                timer[MINUTE_TENS] = tens & WIDTHS[0][MINUTE_TENS];
            }
            0x45 => {
                timer[HOUR] = ones & WIDTHS[0][HOUR];
                timer[HOUR_TENS] = tens & WIDTHS[0][HOUR_TENS];
            }
            0x46 => self.out = [timer[MINUTE], timer[MINUTE_TENS]],
            0x47 => self.out = [timer[HOUR], timer[HOUR_TENS]],
            0x50 => self.page &= !ALARM_ON,
            0x51 => self.page |= ALARM_ON,
            // Tamagotchi 3 also sends 0x42, 0x43 (before each get), 0x52, 0x53 and 0x60-0x6F
            // (with 0xFF in), which no notes explain; it runs on without answers to them.
            _ => {}
        }
        match (self.pages[0], self.page) == before {
            true => Effect::None,
            false => Effect::Clock,
        }
    }

    pub fn run_clock(&mut self, ticks: u64) {
        self.since += ticks;
        if self.page & TIMER_ON == 0 {
            return;
        }
        let ticks = self.ticks as u128 + ticks as u128;
        self.ticks = (ticks % TICKS_PER_SECOND as u128) as u64;
        self.add_seconds((ticks / TICKS_PER_SECOND as u128) as u64);
    }

    fn add_seconds(&mut self, mut seconds: u64) {
        while seconds > 0 {
            let Some(of_day) = self.second_of_day() else {
                self.tick();
                seconds -= 1;
                continue;
            };
            let total = of_day + seconds;
            if total < 86_400 {
                return self.set_second_of_day(total);
            }
            seconds = total - 86_400;
            self.set_second_of_day(0);
            self.next_day();
            while seconds >= 86_400 {
                self.next_day();
                seconds -= 86_400;
            }
        }
    }

    fn hours_24(&self) -> bool {
        self.pages[1][HOURS_24] & 1 != 0
    }

    // The time as seconds into the day, when every digit holds a time.
    fn second_of_day(&self) -> Option<u64> {
        let t = &self.pages[0];
        let bcd = |tens: u8, ones: u8, end: u8| {
            (ones <= 9 && tens * 10 + ones < end).then_some((tens * 10 + ones) as u64)
        };
        let seconds = bcd(t[SECOND_TENS], t[SECOND], 60)?;
        let minutes = bcd(t[MINUTE_TENS], t[MINUTE], 60)?;
        let hours = if self.hours_24() {
            bcd(t[HOUR_TENS], t[HOUR], 24)?
        } else {
            bcd(t[HOUR_TENS] & 1, t[HOUR], 12)? + 12 * (t[HOUR_TENS] >> 1) as u64
        };
        Some(hours * 3600 + minutes * 60 + seconds)
    }

    fn set_second_of_day(&mut self, of_day: u64) {
        let hours = (of_day / 3600) as u8;
        let (hour_tens, hour) = if self.hours_24() {
            (hours / 10, hours % 10)
        } else {
            let pm = u8::from(hours >= 12) << 1;
            ((hours % 12 / 10) | pm, hours % 12 % 10)
        };
        let minutes = (of_day / 60 % 60) as u8;
        let seconds = (of_day % 60) as u8;
        let t = &mut self.pages[0];
        (t[HOUR_TENS], t[HOUR]) = (hour_tens, hour);
        (t[MINUTE_TENS], t[MINUTE]) = (minutes / 10, minutes % 10);
        (t[SECOND_TENS], t[SECOND]) = (seconds / 10, seconds % 10);
    }

    // One second as the TC8521 counts it, invalid digits included.
    fn tick(&mut self) {
        let t = &mut self.pages[0];
        if !ones(&mut t[SECOND]) || !sixes(&mut t[SECOND_TENS]) {
            return;
        }
        if !ones(&mut t[MINUTE]) || !sixes(&mut t[MINUTE_TENS]) {
            return;
        }
        let hours_24 = self.hours_24();
        let t = &mut self.pages[0];
        if hours_24 {
            if (t[HOUR_TENS], t[HOUR]) == (2, 3) {
                (t[HOUR_TENS], t[HOUR]) = (0, 0);
                return self.next_day();
            }
            if ones(&mut t[HOUR]) {
                t[HOUR_TENS] = (t[HOUR_TENS] + 1) & WIDTHS[0][HOUR_TENS];
            }
            return;
        }
        // 12-hour: 0-11 with bit 1 of the tens for PM.
        if (t[HOUR_TENS] & 1, t[HOUR]) == (1, 1) {
            let pm = t[HOUR_TENS] & 2;
            (t[HOUR_TENS], t[HOUR]) = (pm ^ 2, 0);
            if pm != 0 {
                self.next_day();
            }
            return;
        }
        if ones(&mut t[HOUR]) {
            t[HOUR_TENS] ^= 1;
        }
    }

    fn next_day(&mut self) {
        let leap = self.pages[1][LEAP] == 0;
        let t = &mut self.pages[0];
        t[WEEKDAY] = if t[WEEKDAY] >= 6 { 0 } else { t[WEEKDAY] + 1 };
        let month = t[MONTH_TENS] * 10 + t[MONTH];
        let day = t[DAY_TENS] * 10 + t[DAY];
        if day < month_days(month, leap) {
            if ones(&mut t[DAY]) {
                t[DAY_TENS] = (t[DAY_TENS] + 1) & WIDTHS[0][DAY_TENS];
            }
            return;
        }
        (t[DAY_TENS], t[DAY]) = (0, 1);
        if month < 12 {
            if ones(&mut t[MONTH]) {
                t[MONTH_TENS] = (t[MONTH_TENS] + 1) & WIDTHS[0][MONTH_TENS];
            }
            return;
        }
        (t[MONTH_TENS], t[MONTH]) = (0, 1);
        if ones(&mut t[YEAR]) {
            ones(&mut t[YEAR_TENS]);
        }
        self.pages[1][LEAP] = (self.pages[1][LEAP] + 1) & WIDTHS[1][LEAP];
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
        let ticks = behind as u128 * TICKS_PER_SECOND as u128 / 1000;
        self.run_clock(ticks.min(u64::MAX as u128) as u64);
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

    /// FlashGBX's footer: each page's 16 registers, two to a byte with the even one low (the
    /// PAGE register showing that page), then when they were true in Unix seconds.
    pub fn footer(&self, out: &mut Vec<u8>) {
        for page in 0..4 {
            let reg = |reg: usize| match reg {
                0xD => self.page & !3 | page as u8,
                _ => self.clock_reg(page, reg),
            };
            out.extend((0..8).map(|i| reg(2 * i) | reg(2 * i + 1) << 4));
        }
        let turned = |ms: u64| ms.saturating_sub(self.ticks * 1000 / TICKS_PER_SECOND);
        let seconds = self.moment_ms().map_or(0, |ms| turned(ms) / 1000);
        out.extend_from_slice(&seconds.to_le_bytes());
    }

    /// Takes the clock from a save's footer; false when `footer` is none.
    pub fn load_footer(&mut self, footer: &[u8]) -> bool {
        let Some(footer) = footer.get(..FOOTER_LEN) else {
            return false;
        };
        let nibble = |page: usize, reg: usize| footer[page * 8 + reg / 2] >> (reg % 2 * 4) & 0xF;
        self.pages = std::array::from_fn(|page| {
            std::array::from_fn(|reg| nibble(page, reg) & WIDTHS[page][reg])
        });
        self.page = nibble(0, 0xD) & (TIMER_ON | ALARM_ON);
        let seconds = u64::from_le_bytes(footer[0x20..0x28].try_into().unwrap());
        self.ticks = 0;
        self.at_ms = (seconds > 0).then(|| seconds.saturating_mul(1000));
        self.since = 0;
        true
    }
}

// Counts a 4-bit digit up a second's way and says whether it carried: 9 (and the invalid
// values that share its bits 0 and 3) carry, landing on 0, 6, 4 or 2, as carts count.
fn ones(digit: &mut u8) -> bool {
    if *digit & 0x9 != 0x9 {
        *digit = (*digit + 1) & 0xF;
        return false;
    }
    *digit = match *digit {
        0x9 => 0,
        0xB => 6,
        0xD => 4,
        _ => 2,
    };
    true
}

// A 3-bit tens digit of seconds or minutes: 5 carries to 0, the invalid 7 to 2.
fn sixes(digit: &mut u8) -> bool {
    if *digit & 0x5 != 0x5 {
        *digit = (*digit + 1) & 0x7;
        return false;
    }
    *digit &= 0x2;
    true
}

fn month_days(month: u8, leap: bool) -> u8 {
    match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

crate::state::snapshot!(Tama5 {
    awake: bool,
    select: u8,
    regs: [u8; 16],
    out: [u8; 2],
    pages: [[u8; PAGE_REGS]; 4],
    page: u8,
    ticks: u64,
    at_ms: Option<u64>,
    since: u64,
});

#[cfg(test)]
mod tests {
    use super::*;

    // Writes register `reg` through the two addresses, as the game does.
    fn set(tama: &mut Tama5, ram: &mut [u8; RAM_LEN], reg: u8, value: u8) {
        tama.write(0xA001, reg, ram);
        if let Effect::Ram(at, byte) = tama.write(0xA000, value, ram) {
            ram[at] = byte;
        }
    }

    fn get(tama: &mut Tama5, ram: &[u8; RAM_LEN], reg: u8) -> u8 {
        tama.write(0xA001, reg, ram);
        tama.read(0xA000)
    }

    fn woken() -> (Tama5, [u8; RAM_LEN]) {
        let mut tama = Tama5::default();
        let ram = [0; RAM_LEN];
        tama.write(0xA001, 0x0A, &ram);
        (tama, ram)
    }

    // A game that wakes the mapper, picks bank 3 and calls code there, which leaves 0x33 at
    // $C000, then $C001 = 1.
    #[test]
    fn a_game_runs_the_bank_it_picks() {
        let source = "
    org $100
    nop
    jp main
    org $150
main:
    ld sp, $FFFE
    ld a, $0A
    ld [$A001], a
    xor a
    ld [$A001], a
    ld a, 3
    ld [$A000], a
    call $4000
    ld a, 1
    ld [$C001], a
done:
    jr done
";
        let mut rom = sm83_asm::assemble(source).unwrap();
        rom.resize(0x20000, 0);
        rom[3 * 0x4000..3 * 0x4000 + 6].copy_from_slice(&[0x3E, 0x33, 0xEA, 0x00, 0xC0, 0xC9]);
        rom[0x147] = 0xFD;
        rom[0x148] = 0x02;
        rom[0x14D] = rom[0x134..0x14D]
            .iter()
            .fold(0u8, |x, &b| x.wrapping_sub(b).wrapping_sub(1));
        let mut gb = crate::GameBoy::new(48_000);
        gb.insert(crate::Cartridge::new(rom).unwrap(), crate::Model::Dmg).unwrap();
        for _ in 0..10 {
            gb.run_frame();
        }
        assert_eq!(gb.machine.load(0xC001), 1, "the game came back");
        assert_eq!(gb.machine.load(0xC000), 0x33, "bank 3's code ran");
    }

    #[test]
    fn the_mapper_answers_once_woken() {
        let mut tama = Tama5::default();
        let ram = [0; RAM_LEN];
        assert_ne!(tama.read(0xA000) & 3, 1);
        tama.write(0xA001, 0x0A, &ram);
        assert_eq!(tama.read(0xA000), 0xF1);
    }

    #[test]
    fn rom_banks_take_four_bits_and_one() {
        let (mut tama, ram) = woken();
        tama.write(0xA001, 0x00, &ram);
        assert_eq!(tama.write(0xA000, 0x0B, &ram), Effect::RomBank(0x0B));
        tama.write(0xA001, 0x01, &ram);
        assert_eq!(tama.write(0xA000, 0x01, &ram), Effect::RomBank(0x1B));
    }

    // The sequences FlashGBX uses on a cart.
    #[test]
    fn ram_writes_and_reads_a_nibble_at_a_time() {
        let (mut tama, mut ram) = woken();
        for at in [0x00u8, 0x13, 0x1F] {
            let byte = 0xA5 ^ at;
            set(&mut tama, &mut ram, 0x05, byte >> 4);
            set(&mut tama, &mut ram, 0x04, byte & 0xF);
            set(&mut tama, &mut ram, 0x06, at >> 4);
            set(&mut tama, &mut ram, 0x07, at & 0xF);
            assert_eq!(ram[at as usize], byte);
        }
        for at in [0x00u8, 0x13, 0x1F] {
            set(&mut tama, &mut ram, 0x06, at >> 4 | 2);
            set(&mut tama, &mut ram, 0x07, at & 0xF);
            let high = get(&mut tama, &ram, 0x0D) & 0xF;
            let low = get(&mut tama, &ram, 0x0C) & 0xF;
            assert_eq!(high << 4 | low, 0xA5 ^ at);
        }
    }

    fn rtc_read(tama: &mut Tama5, ram: &mut [u8; RAM_LEN], page: u8, reg: u8) -> u8 {
        set(tama, ram, 0x06, 0x08);
        set(tama, ram, 0x04, reg);
        set(tama, ram, 0x07, page << 1 | 1);
        get(tama, ram, 0x0C) & 0xF
    }

    #[test]
    fn the_clock_reads_and_writes_by_page_and_keeps_only_wired_bits() {
        let (mut tama, mut ram) = woken();
        set(&mut tama, &mut ram, 0x06, 0x08);
        set(&mut tama, &mut ram, 0x04, MINUTE_TENS as u8);
        set(&mut tama, &mut ram, 0x05, 0xF);
        set(&mut tama, &mut ram, 0x07, 0);
        assert_eq!(rtc_read(&mut tama, &mut ram, 0, MINUTE_TENS as u8), 0x7);
        assert_eq!(rtc_read(&mut tama, &mut ram, 1, SECOND as u8), 0, "unwired in the alarm page");
        assert_eq!(rtc_read(&mut tama, &mut ram, 0, 0xD), TIMER_ON, "PAGE");
        // A direct PAGE write is filtered out.
        set(&mut tama, &mut ram, 0x04, 0xD);
        set(&mut tama, &mut ram, 0x05, 0x0);
        set(&mut tama, &mut ram, 0x07, 0);
        assert_eq!(rtc_read(&mut tama, &mut ram, 0, 0xD), TIMER_ON);
    }

    #[test]
    fn the_tama6_sets_and_gets_minutes_and_hours() {
        let (mut tama, mut ram) = woken();
        for (command, tens, ones) in [(0x44, 4, 2), (0x45, 1, 9)] {
            set(&mut tama, &mut ram, 0x05, tens);
            set(&mut tama, &mut ram, 0x04, ones);
            set(&mut tama, &mut ram, 0x06, 4);
            set(&mut tama, &mut ram, 0x07, command & 0xF);
        }
        for (command, tens, ones) in [(0x46, 4, 2), (0x47, 1, 9)] {
            set(&mut tama, &mut ram, 0x06, 4);
            set(&mut tama, &mut ram, 0x07, command & 0xF);
            assert_eq!(get(&mut tama, &ram, 0x0C) & 0xF, ones);
            assert_eq!(get(&mut tama, &ram, 0x0D) & 0xF, tens);
        }
        // Stopping the timer holds the clock.
        set(&mut tama, &mut ram, 0x07, 0x0);
        tama.run_clock(TICKS_PER_SECOND * 5);
        assert_eq!(tama.pages[0][SECOND], 0);
        set(&mut tama, &mut ram, 0x07, 0x1);
        tama.run_clock(TICKS_PER_SECOND * 5);
        assert_eq!(tama.pages[0][SECOND], 5);
    }

    fn digits(tama: &Tama5) -> [u8; PAGE_REGS] {
        tama.pages[0]
    }

    #[test]
    fn invalid_digits_count_as_measured_on_carts() {
        for (from, to) in [(0x09, 0x10), (0x0A, 0x0B), (0x0B, 0x16), (0x0C, 0x0D), (0x0D, 0x14), (0x0E, 0x0F), (0x0F, 0x12)] {
            let mut tama = Tama5::default();
            let t = &mut tama.pages[0];
            (t[SECOND_TENS], t[SECOND]) = (5, 9);
            (t[MINUTE_TENS], t[MINUTE]) = (from >> 4, from & 0xF);
            tama.tick();
            let t = digits(&tama);
            assert_eq!(t[MINUTE_TENS] << 4 | t[MINUTE], to, "{from:02X}");
        }
        for (tens, hour, minute_tens) in [(5, 1, 0), (6, 0, 7), (7, 1, 2)] {
            let mut tama = Tama5::default();
            let t = &mut tama.pages[0];
            (t[SECOND_TENS], t[SECOND]) = (5, 9);
            (t[MINUTE_TENS], t[MINUTE]) = (tens, 9);
            tama.tick();
            let t = digits(&tama);
            assert_eq!((t[HOUR], t[MINUTE_TENS], t[MINUTE]), (hour, minute_tens, 0), "{tens}9");
        }
    }

    #[test]
    fn a_year_from_f9_rolls_to_20_as_carts_do() {
        let mut tama = Tama5::default();
        let t = &mut tama.pages[0];
        (t[MONTH_TENS], t[MONTH], t[DAY_TENS], t[DAY]) = (1, 2, 3, 1);
        (t[YEAR_TENS], t[YEAR]) = (0xF, 9);
        tama.next_day();
        let t = digits(&tama);
        assert_eq!((t[YEAR_TENS], t[YEAR], t[MONTH], t[DAY]), (2, 0, 1, 1));
        assert_eq!(tama.pages[1][LEAP], 1);
    }

    #[test]
    fn february_has_29_days_only_in_a_leap_year() {
        for (leap, day) in [(0, (2, 9)), (1, (0, 1))] {
            let mut tama = Tama5::default();
            tama.pages[1][LEAP] = leap;
            let t = &mut tama.pages[0];
            (t[MONTH_TENS], t[MONTH], t[DAY_TENS], t[DAY]) = (0, 2, 2, 8);
            tama.next_day();
            let t = digits(&tama);
            assert_eq!((t[DAY_TENS], t[DAY]), day);
        }
    }

    #[test]
    fn twelve_hour_mode_turns_pm_and_then_the_day() {
        let mut tama = Tama5::default();
        tama.pages[1][HOURS_24] = 0;
        let t = &mut tama.pages[0];
        (t[HOUR_TENS], t[HOUR], t[MINUTE_TENS], t[MINUTE], t[SECOND_TENS], t[SECOND]) =
            (1, 1, 5, 9, 5, 9);
        tama.tick();
        assert_eq!((tama.pages[0][HOUR_TENS], tama.pages[0][HOUR]), (2, 0), "12 PM is 0 PM");
        assert_eq!(tama.pages[0][DAY], 1);
        tama.pages[0][HOUR_TENS] = 3;
        tama.pages[0][HOUR] = 1;
        (tama.pages[0][MINUTE_TENS], tama.pages[0][MINUTE]) = (5, 9);
        (tama.pages[0][SECOND_TENS], tama.pages[0][SECOND]) = (5, 9);
        tama.tick();
        assert_eq!((tama.pages[0][HOUR_TENS], tama.pages[0][HOUR], tama.pages[0][DAY]), (0, 0, 2));
    }

    #[test]
    fn adding_seconds_at_once_counts_as_one_by_one() {
        for hours_24 in [1, 0] {
            for seconds in [1, 59, 3600, 86_399, 86_400, 86_401, 40 * 86_400 + 1234, 400 * 86_400 + 7] {
                let mut at_once = Tama5::default();
                at_once.pages[1][HOURS_24] = hours_24;
                let t = &mut at_once.pages[0];
                (t[MONTH_TENS], t[MONTH], t[DAY_TENS], t[DAY]) = (1, 2, 3, 0);
                (t[HOUR_TENS], t[HOUR], t[MINUTE_TENS], t[MINUTE]) = (1, 1, 5, 8);
                at_once.pages[1][LEAP] = 3;
                let mut stepped = at_once.clone();
                at_once.add_seconds(seconds);
                for _ in 0..seconds {
                    stepped.tick();
                }
                assert_eq!(at_once.pages, stepped.pages, "{seconds} s, 24h {hours_24}");
            }
        }
    }

    #[test]
    fn the_footer_comes_back_as_it_went() {
        let (mut tama, mut ram) = woken();
        set(&mut tama, &mut ram, 0x05, 2);
        set(&mut tama, &mut ram, 0x04, 3);
        set(&mut tama, &mut ram, 0x06, 4);
        set(&mut tama, &mut ram, 0x07, 5);
        tama.pages[2][7] = 0xC;
        tama.adopt(1_700_000_000_000);
        let mut footer = Vec::new();
        tama.footer(&mut footer);
        assert_eq!(footer.len(), FOOTER_LEN);
        assert_eq!(footer[2], 0x23, "hours: ones low, tens high");
        assert_eq!(footer[6] >> 4, TIMER_ON, "page 0's PAGE register");
        assert_eq!(footer[8 + 6] >> 4, TIMER_ON | 1, "page 1's");
        let mut back = Tama5::default();
        assert!(back.load_footer(&footer));
        assert_eq!(back.pages, tama.pages);
        assert_eq!(back.page, tama.page);
        assert_eq!(back.at_ms, Some(1_700_000_000_000));
        assert!(back.catch_up(1_700_000_000_000 + 61_000, 1000));
        assert_eq!((back.pages[0][MINUTE], back.pages[0][SECOND]), (1, 1));
    }
}
