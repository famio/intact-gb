//! MBC7's two-axis accelerometer and its 93LC56 serial EEPROM, which sit behind the registers in
//! 0xA000-0xAFFF (Pan Docs, "MBC7"; Microchip 93LC56 data sheet, 16-bit organisation).
//!
//! A save holds the EEPROM's words each high byte first, the order the chip shifts them out in and
//! the one Kirby's own save header, "TAMA", reads right in. A Kirby save the other way round is
//! turned as it loads.

/// What the accelerometer reads level, and the counts one g moves it by.
const LEVEL: f32 = 0x81D0 as f32;
const PER_G: f32 = 0x70 as f32;
/// The ADXL202E's range.
const MOST_G: f32 = 2.0;
/// What an erased latch reads.
const ERASED: u16 = 0x8000;

/// The EEPROM's bytes: Command Master's 2 MiB cartridge has a 93LC66, Kirby's a 93LC56
/// (gbdev forum, thread 448, from the boards).
pub(crate) fn eeprom_len(rom_size_code: u8) -> usize {
    if rom_size_code >= 6 { 512 } else { 256 }
}

/// Turns round the words of a save kept low byte first, which Kirby's own header shows.
pub(crate) fn take_save(save: &mut [u8]) {
    if save.starts_with(b"ATAM") {
        save.as_chunks_mut::<2>().0.iter_mut().for_each(|word| word.swap(0, 1));
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Step {
    /// Waiting for the start bit.
    #[default]
    Idle,
    /// Taking the 10 bits of a command after the start bit.
    Command,
    /// Shifting a word out to DO, a dummy 0 first.
    Reading,
    /// Taking the 16 bits a WRITE brings for `address`, or a WRAL for every word.
    Writing,
    WritingAll,
    /// Done with a command until CS drops.
    Done,
}

crate::state::snapshot_enum!(Step { Idle, Command, Reading, Writing, WritingAll, Done });

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Mbc7 {
    /// The accelerometer's latched X and Y, and whether it was erased since it last latched.
    sample: [u16; 2],
    erased: bool,
    /// The EEPROM's pins as last written (CS bit 7, CLK bit 6, DI bit 1) and its DO.
    pins: u8,
    out: bool,
    step: Step,
    /// The bits shifted in (or, reading, still to shift out) and how many.
    shift: u32,
    bits: u8,
    address: u8,
    writable: bool,
    /// What the host reads: the acceleration along the screen's x (right) and y (up), in g,
    /// gravity included, as `Sensors::gravity` gives it.
    pub(crate) gravity: [f32; 2],
}

crate::state::snapshot!(Mbc7 {
    sample: [u16; 2],
    erased: bool,
    pins: u8,
    out: bool,
    step: Step,
    shift: u32,
    bits: u8,
    address: u8,
    writable: bool,
} skip { gravity });

const CS: u8 = 0x80;
const CLK: u8 = 0x40;
const DI: u8 = 0x02;

impl Mbc7 {
    pub(crate) fn new() -> Self {
        Self {
            sample: [ERASED; 2],
            out: true,
            ..Self::default()
        }
    }

    /// A read of register `addr` (bits 4-7 pick it).
    pub(crate) fn read(&self, addr: u16) -> u8 {
        let [x, y] = self.sample;
        match addr >> 4 & 0xF {
            2 => x as u8,
            3 => (x >> 8) as u8,
            4 => y as u8,
            5 => (y >> 8) as u8,
            6 => 0x00,
            8 => self.pins & (CS | CLK | DI) | self.out as u8,
            _ => 0xFF,
        }
    }

    /// A write to register `addr`; true when it changed `eeprom`.
    pub(crate) fn write(&mut self, addr: u16, value: u8, eeprom: &mut [u8]) -> bool {
        match (addr >> 4 & 0xF, value) {
            (0, 0x55) => {
                self.sample = [ERASED; 2];
                self.erased = true;
            }
            (1, 0xAA) if self.erased => {
                self.erased = false;
                self.sample = self.latch();
            }
            (8, _) => return self.pins(value, eeprom),
            _ => {}
        }
        false
    }

    fn latch(&self) -> [u16; 2] {
        // Tipping the right side down lowers X, and tipping the bottom down lowers Y.
        let [x, y] = self.gravity.map(|g| g.clamp(-MOST_G, MOST_G) * PER_G);
        [LEVEL - x, LEVEL + y].map(|counts| counts.round() as u16)
    }

    fn pins(&mut self, value: u8, eeprom: &mut [u8]) -> bool {
        let before = self.pins;
        self.pins = value;
        if value & CS == 0 {
            // Dropping CS ends a command; DO then shows the chip ready.
            self.step = Step::Idle;
            self.out = true;
            return false;
        }
        if before & CS == 0 {
            self.step = Step::Idle;
        }
        if before & CLK != 0 || value & CLK == 0 {
            return false;
        }
        let bit = value & DI != 0;
        match self.step {
            Step::Idle if bit => {
                self.step = Step::Command;
                self.shift = 0;
                self.bits = 0;
            }
            Step::Idle | Step::Done => {}
            Step::Command => {
                self.take(bit);
                if self.bits == 10 {
                    return self.command(eeprom);
                }
            }
            Step::Reading => {
                if self.bits == 0 {
                    // The 93LC56 reads on through the next words for as long as it is clocked.
                    self.address = ((self.address as usize + 1) & last(eeprom)) as u8;
                    self.load_word(eeprom);
                }
                self.out = self.shift & 0x8000 != 0;
                self.shift <<= 1;
                self.bits -= 1;
            }
            Step::Writing | Step::WritingAll => {
                let all = self.step == Step::WritingAll;
                self.take(bit);
                if self.bits == 16 {
                    self.step = Step::Done;
                    let word = self.shift as u16;
                    return match all {
                        true => (0..=last(eeprom)).fold(false, |c, a| self.put(eeprom, a as u8, word) | c),
                        false => self.put(eeprom, self.address, word),
                    };
                }
            }
        }
        false
    }

    fn take(&mut self, bit: bool) {
        self.shift = self.shift << 1 | bit as u32;
        self.bits += 1;
    }

    fn load_word(&mut self, eeprom: &[u8]) {
        let at = self.address as usize * 2;
        self.shift = u32::from(eeprom[at]) << 8 | u32::from(eeprom[at + 1]);
        self.bits = 16;
    }

    fn command(&mut self, eeprom: &mut [u8]) -> bool {
        let command = self.shift as u16;
        self.address = (command as usize & last(eeprom)) as u8;
        self.shift = 0;
        self.bits = 0;
        self.step = Step::Done;
        match command >> 8 {
            0b10 => {
                self.load_word(eeprom);
                self.out = false;
                self.step = Step::Reading;
            }
            0b01 => self.step = Step::Writing,
            0b11 => return self.put(eeprom, self.address, 0xFFFF),
            _ => match command >> 6 & 3 {
                0b11 => self.writable = true,
                0b00 => self.writable = false,
                0b10 => return (0..=last(eeprom)).fold(false, |c, a| self.put(eeprom, a as u8, 0xFFFF) | c),
                _ => self.step = Step::WritingAll,
            },
        }
        false
    }

    fn put(&self, eeprom: &mut [u8], address: u8, word: u16) -> bool {
        if !self.writable {
            return false;
        }
        let at = address as usize * 2;
        let bytes = word.to_be_bytes();
        let changed = eeprom[at..at + 2] != bytes;
        eeprom[at..at + 2].copy_from_slice(&bytes);
        changed
    }
}

// The EEPROM's last word.
fn last(eeprom: &[u8]) -> usize {
    eeprom.len() / 2 - 1
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Chip {
        mbc7: Mbc7,
        eeprom: Vec<u8>,
    }

    impl Chip {
        fn new() -> Self {
            Self {
                mbc7: Mbc7::new(),
                eeprom: vec![0xFF; 256],
            }
        }

        fn pins(&mut self, value: u8) {
            self.mbc7.write(0xA080, value, &mut self.eeprom);
        }

        fn clock(&mut self, bit: bool) -> bool {
            let di = if bit { DI } else { 0 };
            self.pins(CS | di);
            self.pins(CS | CLK | di);
            self.mbc7.read(0xA080) & 1 != 0
        }

        // As the games do: a 0, the start bit, then the command's bits.
        fn send(&mut self, bits: u32, count: u32) {
            self.pins(0);
            self.pins(CS);
            self.clock(false);
            self.clock(true);
            for i in (0..count).rev() {
                self.clock(bits >> i & 1 != 0);
            }
        }

        fn read(&mut self, address: u32) -> u16 {
            self.send(0b10 << 8 | address, 10);
            assert!(!self.mbc7.out, "a dummy 0 comes first");
            let word = (0..16).fold(0, |w, _| w << 1 | self.clock(false) as u16);
            self.pins(0);
            word
        }

        fn write(&mut self, address: u32, word: u16) {
            self.send((0b01 << 8 | address) << 16 | word as u32, 26);
            self.pins(0);
            self.pins(CS);
            assert!(self.clock(false), "the chip is ready again");
            self.pins(0);
        }

        fn ewen(&mut self) {
            self.send(0b0011 << 6, 10);
            self.pins(0);
        }
    }

    #[test]
    fn a_word_written_after_ewen_reads_back_high_byte_first() {
        let mut chip = Chip::new();
        chip.write(5, 0x1234);
        assert_eq!(chip.read(5), 0xFFFF, "writes need EWEN first");
        chip.ewen();
        chip.write(5, 0x1234);
        assert_eq!(chip.read(5), 0x1234);
        assert_eq!(&chip.eeprom[10..12], &[0x12, 0x34]);
        chip.send(0b11 << 8 | 5, 10);
        chip.pins(0);
        assert_eq!(chip.read(5), 0xFFFF, "ERASE");
    }

    #[test]
    fn wral_and_eral_fill_every_word() {
        let mut chip = Chip::new();
        chip.ewen();
        chip.send((0b0001 << 6) << 16 | 0xBEEF, 26);
        chip.pins(0);
        assert!(chip.eeprom.chunks(2).all(|w| w == [0xBE, 0xEF]));
        chip.send(0b0010 << 6, 10);
        chip.pins(0);
        assert!(chip.eeprom.iter().all(|&b| b == 0xFF));
        chip.send(0b0000 << 6, 10);
        chip.pins(0);
        chip.write(0, 0);
        assert_eq!(chip.read(0), 0xFFFF, "EWDS");
    }

    #[test]
    fn a_93lc66_takes_all_eight_address_bits() {
        let mut chip = Chip::new();
        chip.eeprom = vec![0xFF; 512];
        chip.ewen();
        chip.write(0x85, 0xABCD);
        assert_eq!(chip.read(0x85), 0xABCD);
        assert_eq!(chip.read(0x05), 0xFFFF);
        assert_eq!(&chip.eeprom[0x10A..0x10C], &[0xAB, 0xCD]);
    }

    #[test]
    fn a_read_runs_on_into_the_next_word() {
        let mut chip = Chip::new();
        chip.eeprom[0..4].copy_from_slice(&[1, 2, 3, 4]);
        chip.send(0b10 << 8, 10);
        let word = |chip: &mut Chip| (0..16).fold(0u16, |w, _| w << 1 | chip.clock(false) as u16);
        assert_eq!(word(&mut chip), 0x0102);
        assert_eq!(word(&mut chip), 0x0304);
    }

    #[test]
    fn the_accelerometer_latches_only_after_an_erase() {
        let mut chip = Chip::new();
        let read = |m: &Mbc7| {
            let axis = |low: u16| m.read(low) as u16 | (m.read(low + 0x10) as u16) << 8;
            [axis(0xA020), axis(0xA040)]
        };
        assert_eq!(read(&chip.mbc7), [0x8000, 0x8000]);
        chip.mbc7.write(0xA010, 0xAA, &mut chip.eeprom);
        assert_eq!(read(&chip.mbc7), [0x8000, 0x8000], "nothing to latch over");
        chip.mbc7.write(0xA000, 0x55, &mut chip.eeprom);
        chip.mbc7.write(0xA010, 0xAA, &mut chip.eeprom);
        assert_eq!(read(&chip.mbc7), [0x81D0, 0x81D0], "level");
        chip.mbc7.gravity = [1.0, -0.5];
        chip.mbc7.write(0xA010, 0xAA, &mut chip.eeprom);
        assert_eq!(read(&chip.mbc7), [0x81D0, 0x81D0], "a second latch needs an erase");
        chip.mbc7.write(0xA000, 0x55, &mut chip.eeprom);
        assert_eq!(read(&chip.mbc7), [0x8000, 0x8000], "the erase clears it");
        chip.mbc7.write(0xA010, 0xAA, &mut chip.eeprom);
        assert_eq!(read(&chip.mbc7), [0x81D0 - 0x70, 0x81D0 - 0x38]);
        assert_eq!(chip.mbc7.read(0xA060), 0x00);
        assert_eq!(chip.mbc7.read(0xA070), 0xFF);
    }
}
