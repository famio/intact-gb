//! A cartridge outside a Game Boy: in something else that reads and writes it, as the Nintendo
//! 64's Transfer Pak does.

use crate::mbc::{Mbc, SaveError};
use crate::rtc::TICKS_PER_DOT;
use crate::state::snapshot;
use crate::{Cartridge, CartridgeError};

/// What a cartridge's mapper was told: which banks show, and whether its RAM does. The default is
/// how it is when power comes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MapperRegisters {
    pub(crate) ram_enabled: bool,
    pub(crate) rom_bank: u16,
    pub(crate) upper_bank: u8,
    pub(crate) banking_mode: bool,
}
snapshot!(MapperRegisters {
    ram_enabled: bool,
    rom_bank: u16,
    upper_bank: u8,
    banking_mode: bool,
});

impl Default for MapperRegisters {
    fn default() -> Self {
        Self { ram_enabled: false, rom_bank: 1, upper_bank: 0, banking_mode: false }
    }
}

/// A cartridge on its own, with what it saved. A clone shares the ROM.
#[derive(Clone)]
pub struct GamePak {
    mbc: Mbc,
}

impl GamePak {
    /// One without a mapper, or with an MBC1, MBC2, MBC3 or MBC5: what the others have besides
    /// memory needs a console's clock or sensors.
    pub fn new(cartridge: Cartridge) -> Result<Self, CartridgeError> {
        match cartridge.kind() {
            0x00..=0x03 | 0x05 | 0x06 | 0x08 | 0x09 | 0x0F..=0x13 | 0x19..=0x1E => {
                Ok(Self { mbc: Mbc::new(cartridge)? })
            }
            other => Err(CartridgeError::UnsupportedMapper(other)),
        }
    }

    /// The cartridge it was made of.
    pub fn cartridge(&self) -> &Cartridge {
        self.mbc.cartridge()
    }

    /// What the cartridge answers at `address`; 0xFF where a console has its own memory.
    pub fn read(&self, address: u16) -> u8 {
        match address {
            0x0000..=0x7FFF => self.mbc.read_rom(address),
            0xA000..=0xBFFF => self.mbc.read_ram_at(address, 0),
            _ => 0xFF,
        }
    }

    /// Writes to the mapper's registers or the RAM; elsewhere it does nothing.
    pub fn write(&mut self, address: u16, value: u8) {
        match address {
            0x0000..=0x7FFF => self.mbc.write_register(address, value),
            0xA000..=0xBFFF => self.mbc.write_ram(address, value),
            _ => {}
        }
    }

    /// Puts the mapper back as it is when power comes on. What the cartridge saved stays.
    pub fn reset(&mut self) {
        self.set_registers(MapperRegisters::default());
        self.mbc.disarm_clock_latch();
    }

    /// What the mapper was told last.
    pub fn registers(&self) -> MapperRegisters {
        self.mbc.registers()
    }

    /// Goes back to what [`Self::registers`] gave.
    pub fn set_registers(&mut self, registers: MapperRegisters) {
        self.mbc.set_registers(registers);
    }

    /// Runs the clock, if there is one, for this many of [`crate::CLOCK_HZ`] in a second.
    pub fn run_clock(&mut self, dots: u64) {
        self.mbc.run_clock(dots * TICKS_PER_DOT);
    }

    /// As [`crate::GameBoy::catch_up_clock`].
    pub fn catch_up_clock(&mut self, now_ms: u64, at_least_ms: u64) -> bool {
        self.mbc.catch_up_clock(now_ms, at_least_ms)
    }

    /// As [`crate::GameBoy::save_generation`].
    pub fn save_generation(&self) -> u64 {
        self.mbc.ram_generation()
    }

    /// As [`crate::GameBoy::battery_save`].
    pub fn battery_save(&self) -> Option<Vec<u8>> {
        self.mbc.battery_save()
    }

    /// As [`crate::GameBoy::load_battery_save`].
    pub fn load_battery_save(&mut self, save: &[u8]) -> Result<(), SaveError> {
        self.mbc.load_battery_ram(save)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Four banks that start with their number, after a header of this kind with 32 KB of RAM.
    fn rom(kind: u8) -> Cartridge {
        let mut rom = vec![0; 0x1_0000];
        for bank in 0..4 {
            rom[bank * 0x4000] = bank as u8;
        }
        (rom[0x147], rom[0x148], rom[0x149]) = (kind, 1, 3);
        rom[0x14D] = rom[0x134..0x14D].iter().fold(0, |sum: u8, b| sum.wrapping_sub(*b).wrapping_sub(1));
        Cartridge::new(rom).unwrap()
    }

    #[test]
    fn a_reset_forgets_the_banks_and_not_the_save() {
        let mut pak = GamePak::new(rom(0x1B)).unwrap();
        let started = pak.registers();
        assert_eq!(started, MapperRegisters::default());
        pak.write(0x2000, 3);
        pak.write(0x4000, 2);
        pak.write(0x0000, 0x0A);
        let before = pak.save_generation();
        pak.write(0xA001, 7);
        assert_ne!(pak.save_generation(), before);
        assert_eq!((pak.read(0x4000), pak.read(0xA001), pak.read(0x8000)), (3, 7, 0xFF));
        assert_eq!(pak.battery_save().unwrap()[0x4001], 7);

        let banks = pak.registers();
        pak.reset();
        assert_eq!(pak.registers(), started);
        assert_eq!((pak.read(0x4000), pak.read(0xA001)), (1, 0xFF));
        pak.set_registers(banks);
        assert_eq!((pak.read(0x4000), pak.read(0xA001)), (3, 7));
    }

    #[test]
    fn a_clock_runs_outside_a_console_too() {
        let mut pak = GamePak::new(rom(0x10)).unwrap();
        for _ in 0..60 {
            pak.run_clock(crate::CLOCK_HZ as u64);
        }
        pak.write(0x0000, 0x0A);
        pak.write(0x6000, 0);
        pak.write(0x6000, 1);
        pak.write(0x4000, 9);
        assert_eq!(pak.read(0xA000), 1);

        // Half a latch before a reset isn't finished after it.
        for _ in 0..60 {
            pak.run_clock(crate::CLOCK_HZ as u64);
        }
        pak.write(0x6000, 0);
        pak.reset();
        pak.write(0x0000, 0x0A);
        pak.write(0x4000, 9);
        pak.write(0x6000, 1);
        assert_eq!(pak.read(0xA000), 1);
        pak.write(0x6000, 0);
        pak.write(0x6000, 1);
        assert_eq!(pak.read(0xA000), 2);
    }

    #[test]
    fn only_plain_mappers_go_in() {
        for kind in [0x0B, 0x22, 0xFC, 0xFD, 0xFE, 0xFF] {
            assert!(GamePak::new(rom(kind)).is_err(), "{kind:#x}");
        }
    }
}
