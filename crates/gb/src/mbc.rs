use std::fmt;
use std::sync::Arc;

use crate::camera::Camera;
use crate::cartridge::{self, Cartridge, CartridgeError};
use crate::game_pak::MapperRegisters;
use crate::huc3::{self, Huc3Clock};
use crate::mbc7::{self, Mbc7};
use crate::tama5::{self, Tama5};
use crate::rtc::{Clock, FOOTER_LEN, SHORT_FOOTER_LEN};

/// Why a save does not go into a cartridge.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SaveError {
    /// The cartridge keeps none, or there is no cartridge.
    NoBattery,
    /// The save is smaller than the cartridge's RAM.
    TooShort {
        /// The RAM's bytes.
        expected: usize,
        /// The save's.
        actual: usize,
    },
}

impl fmt::Display for SaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoBattery => write!(f, "the cartridge keeps no save"),
            Self::TooShort { expected, actual } => {
                write!(f, "the save has {actual} bytes, the cartridge {expected}")
            }
        }
    }
}

impl std::error::Error for SaveError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    None,
    Mbc1,
    Mbc2,
    Mbc3,
    Mbc5,
    Mbc7,
    Mmm01,
    Camera,
    Huc1,
    Huc3,
    Tama5,
}

impl Kind {
    fn of(kind: u8) -> Option<Kind> {
        Some(match kind {
            0x00 | 0x08 | 0x09 => Kind::None,
            0x01..=0x03 => Kind::Mbc1,
            0x05 | 0x06 => Kind::Mbc2,
            0x0B..=0x0D => Kind::Mmm01,
            0x0F..=0x13 => Kind::Mbc3,
            0x19..=0x1E => Kind::Mbc5,
            0x22 => Kind::Mbc7,
            0xFC => Kind::Camera,
            0xFD => Kind::Tama5,
            0xFE => Kind::Huc3,
            0xFF => Kind::Huc1,
            _ => return None,
        })
    }

    fn ram_size(self, header: &[u8]) -> Option<usize> {
        let (_, code) = cartridge::header_codes(header)?;
        match self {
            Kind::Mbc2 => Some(512),
            Kind::Mbc7 => Some(mbc7::eeprom_len(*header.get(0x148)?)),
            Kind::Tama5 => Some(tama5::RAM_LEN),
            _ => cartridge::ram_size(code),
        }
    }
}

fn has_timer(kind: u8) -> bool {
    matches!(kind, 0x0F | 0x10)
}

/// Whether a save file of `len` bytes is one the cartridge whose ROM starts with `header` keeps:
/// its RAM, and for a clock, the RAM and a footer. Must stay within what loading takes.
/// `header` may be a whole ROM file, which an MMM01's must be: its header is at the end.
pub fn save_fits(header: &[u8], len: usize) -> bool {
    let header = cartridge::header_of(header);
    let Some((code, _)) = cartridge::header_codes(header) else {
        return false;
    };
    let Some(ram) = Kind::of(code).and_then(|kind| kind.ram_size(header)) else {
        return false;
    };
    if !cartridge::has_battery(code) {
        return false;
    }
    if code == 0xFE {
        let footers = [0, huc3::FLASHGBX_FOOTER_LEN, huc3::FOOTER_LEN];
        return ram > 0 && footers.iter().any(|footer| len == ram + footer);
    }
    if code == 0xFD {
        return len == ram || len == ram + tama5::FOOTER_LEN;
    }
    let timer = has_timer(code);
    if ram == 0 && !timer {
        return false;
    }
    len == ram || timer && (len == ram + FOOTER_LEN || len == ram + SHORT_FOOTER_LEN)
}

pub(crate) const LOGO_LEN: usize = 48;

// The FNV-1a hash of the Nintendo logo, which every licensed cartridge holds at 0x104 for the
// boot ROM to check: the logo itself is not kept here.
const LOGO_HASH: u64 = 0x0E13_F858_5A99_F41F;

/// What the tests' own ROMs hold for the logo.
#[cfg(test)]
pub(crate) const TEST_LOGO: [u8; LOGO_LEN] = [0x5A; LOGO_LEN];

/// Whether `bytes` are the Nintendo logo, as a header holds it.
pub(crate) fn is_logo(bytes: &[u8]) -> bool {
    #[cfg(test)]
    if bytes == TEST_LOGO {
        return true;
    }
    bytes.len() == LOGO_LEN
        && LOGO_HASH
            == bytes.iter().fold(0xCBF2_9CE4_8422_2325, |hash, &byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01B3)
            })
}

/// Whether a ROM is a multi-game MBC1M collection: 1 MiB, with a second game's header (the
/// Nintendo logo) at the start of bank 0x10, where its menu hands over.
fn multicart(rom: &[u8]) -> bool {
    const GAME: usize = 0x10 * 0x4000 + 0x104;
    rom.len() == 0x10_0000 && is_logo(&rom[GAME..GAME + LOGO_LEN])
}

#[derive(Clone)]
pub struct Mbc {
    kind: Kind,
    cartridge: Cartridge,
    // The cartridge's ROM, or a copy cheat codes have patched.
    rom: Arc<[u8]>,
    rom_banks: usize,
    rom_starts: [usize; 2],
    // An MBC1 wired for a multi-game cartridge (MBC1M): the upper bits pick among 16-bank games.
    multicart: bool,
    rumble: bool,
    // The motor of a rumble cartridge, which runs while bit 3 of `upper_bank` is set: the dot
    // it was last counted to, and the dots it ran since the host last asked.
    motor_from: u64,
    motor_dots: u64,
    ram: Vec<u8>,
    ram_enabled: bool,
    rom_bank: u16,
    upper_bank: u8,
    banking_mode: bool,
    // The clock's counting registers; on an MBC3 without a timer, registers that only hold.
    rtc: [u8; 5],
    timer: bool,
    clock: Clock,
    // HuC-1 and HuC-3: what 0x0000-0x1FFF last took, which picks what 0xA000-0xBFFF reaches,
    // and the cartridge's infrared LED.
    huc_mode: u8,
    ir_led: bool,
    huc3: Huc3Clock,
    // MBC7's accelerometer and the EEPROM's pins; the EEPROM's words are `ram`.
    mbc7: Mbc7,
    // The Game Boy Camera's registers and sensor.
    camera: Camera,
    // TAMA5's registers and the clock behind its microcontroller; its 32 bytes are `ram`.
    tama5: Tama5,
    // An MMM01's registers past an MBC1's: 0x0000's bits 4-6 (RAM bank mask, mapped) and
    // 0x6000's bits 1-6 (ROM bank mask, multiplex). `rom_bank` keeps 0x2000's 7 bits,
    // `upper_bank` 0x4000's, `banking_mode` 0x6000's bit 0.
    mmm01: [u8; 2],
    ram_generation: u64,
}

impl Mbc {
    pub fn new(cartridge: Cartridge) -> Result<Self, CartridgeError> {
        let kind = Kind::of(cartridge.kind())
            .ok_or(CartridgeError::UnsupportedMapper(cartridge.kind()))?;
        let ram_size = kind
            .ram_size(cartridge.rom())
            .ok_or(CartridgeError::UnknownRamSize(cartridge.rom()[0x149]))?;
        let mut mbc = Self {
            kind,
            rom_starts: [0; 2],
            multicart: kind == Kind::Mbc1 && multicart(cartridge.rom()),
            rom_banks: (cartridge.rom().len() / 0x4000).max(1),
            rumble: (0x1C..=0x1E).contains(&cartridge.kind()),
            motor_from: 0,
            motor_dots: 0,
            timer: has_timer(cartridge.kind()),
            rom: cartridge.shared_rom(),
            cartridge,
            ram: vec![0xFF; ram_size],
            ram_enabled: false,
            rom_bank: if kind == Kind::Mmm01 { 0 } else { 1 },
            upper_bank: 0,
            banking_mode: false,
            rtc: [0; 5],
            clock: Clock::default(),
            huc_mode: 0,
            ir_led: false,
            huc3: Huc3Clock::default(),
            mbc7: Mbc7::new(),
            camera: Camera::new(),
            tama5: Tama5::default(),
            mmm01: [0; 2],
            ram_generation: 0,
        };
        mbc.map_rom();
        Ok(mbc)
    }

    pub fn cartridge(&self) -> &Cartridge {
        &self.cartridge
    }

    /// The RAM a battery keeps, `None` when the cartridge has no battery or no RAM.
    pub fn battery_ram(&self) -> Option<&[u8]> {
        (self.cartridge.has_battery() && !self.ram.is_empty()).then_some(&self.ram[..])
    }

    /// What a battery keeps, as a save file holds it: the RAM, then the clock's footer.
    pub fn battery_save(&self) -> Option<Vec<u8>> {
        if !self.cartridge.has_battery() || (self.ram.is_empty() && !self.timer) {
            return None;
        }
        let mut out = Vec::with_capacity(self.ram.len() + FOOTER_LEN);
        out.extend_from_slice(&self.ram);
        if self.timer {
            self.clock.footer(&self.rtc, &mut out);
        }
        if self.kind == Kind::Huc3 {
            self.huc3.footer(&mut out);
        }
        if self.kind == Kind::Tama5 {
            self.tama5.footer(&mut out);
        }
        Some(out)
    }

    /// Runs the clock, if there is one, for `ticks` of [`crate::rtc::TICKS_PER_DOT`] a dot.
    pub(crate) fn run_clock(&mut self, ticks: u64) {
        if self.timer {
            self.clock.run(&mut self.rtc, ticks);
        }
        if self.kind == Kind::Huc3 {
            self.huc3.run(ticks);
        }
        if self.kind == Kind::Tama5 {
            self.tama5.run_clock(ticks);
        }
    }

    pub(crate) fn catch_up_clock(&mut self, now_ms: u64, at_least_ms: u64) -> bool {
        match self.kind {
            Kind::Huc3 => self.huc3.catch_up(now_ms, at_least_ms),
            Kind::Tama5 => self.tama5.catch_up(now_ms, at_least_ms),
            _ => self.timer && self.clock.catch_up(&mut self.rtc, now_ms, at_least_ms),
        }
    }

    /// A HuC-3's speaker level at dot `now`, within ±[`crate::apu::FULL_SCALE`].
    pub(crate) fn speaker_level(&self, now: u64) -> i32 {
        match self.kind {
            Kind::Huc3 => self.huc3.speaker_level(now),
            _ => 0,
        }
    }

    /// A HuC-3's speaker level changes in dots `from..to`, as (dot, level).
    pub(crate) fn speaker_changes(&mut self, from: u64, to: u64, out: &mut Vec<(u64, i32)>) {
        if self.kind == Kind::Huc3 {
            self.huc3.speaker_changes(from, to, out);
        }
    }

    /// Whether 0xA000-0xBFFF reaches a HuC cartridge's infrared port.
    pub(crate) fn ir_selected(&self) -> bool {
        match self.kind {
            Kind::Huc1 => self.huc_mode & 0x0F == 0x0E,
            Kind::Huc3 => self.huc_mode == 0x0E,
            _ => false,
        }
    }

    /// Whether the cartridge's infrared LED is on.
    pub(crate) fn ir_led(&self) -> bool {
        self.ir_led
    }

    /// Whether the cartridge has an infrared port, whose writes the machine must see at once.
    pub(crate) fn has_ir(&self) -> bool {
        matches!(self.kind, Kind::Huc1 | Kind::Huc3)
    }

    /// Whether the cartridge has an accelerometer.
    pub(crate) fn has_accelerometer(&self) -> bool {
        self.kind == Kind::Mbc7
    }

    /// Whether writes to 0xA000-0xBFFF can switch ROM banks.
    pub(crate) fn banks_from_ram(&self) -> bool {
        self.kind == Kind::Tama5
    }

    /// Whether the cartridge has a camera.
    pub(crate) fn has_camera(&self) -> bool {
        self.kind == Kind::Camera
    }

    /// What the camera's sensor sees: [`crate::CAMERA_WIDTH`] by [`crate::CAMERA_HEIGHT`] grey
    /// bytes, row by row; `None` for nothing (mid grey).
    pub(crate) fn set_camera_picture(&mut self, picture: Option<std::sync::Arc<[u8]>>) {
        self.camera.picture = picture;
    }

    /// The acceleration along the screen's x (right) and y (up), in g, gravity included.
    pub(crate) fn set_acceleration(&mut self, g: [f32; 2]) {
        self.mbc7.gravity = g;
    }

    /// Counts changes to what the battery keeps (the RAM, and a clock the game set), so a caller
    /// can tell when to save it.
    pub fn ram_generation(&self) -> u64 {
        self.ram_generation
    }

    /// Takes the count on from the cartridge this one replaces, as a change if the RAM differs,
    /// and the ROM as its cheats patched it.
    pub(crate) fn follow(&mut self, replaced: &Mbc) {
        self.ram_generation = replaced.ram_generation + u64::from(self.ram != replaced.ram);
        self.rom = replaced.rom.clone();
        self.mbc7.gravity = replaced.mbc7.gravity;
        self.camera.picture = replaced.camera.picture.clone();
    }

    pub(crate) fn rom(&self) -> &Arc<[u8]> {
        &self.rom
    }

    /// Reads from `rom` from now on, or from the cartridge's own ROM again.
    pub(crate) fn patch_rom(&mut self, rom: Option<Arc<[u8]>>) {
        self.rom = rom.unwrap_or_else(|| self.cartridge.shared_rom());
    }

    /// The banks whose byte can show at `addr` in ROM, by the half it is in.
    pub(crate) fn banks_at(&self, addr: u16) -> Vec<usize> {
        // An MMM01 shows a game's first bank, and the menu's, at 0x0000: those that start with
        // a header's Nintendo logo.
        if self.kind == Kind::Mmm01 {
            let first = |bank: &usize| {
                let at = bank * 0x4000 + 0x104;
                self.rom.get(at..at + LOGO_LEN).is_some_and(is_logo)
            };
            return (0..self.rom_banks).filter(|bank| first(bank) == (addr < 0x4000)).collect();
        }
        let mut low = vec![0];
        if self.kind == Kind::Mbc1 {
            // An MBC1M's bank register can also pick its games' first banks for 0x4000 (0x10 | 0
            // reads as bank 0x10), so those show in both halves.
            let step = if self.multicart { 0x10 } else { 0x20 };
            low.extend((1..4).map(|n| n * step).filter(|&bank| bank < self.rom_banks));
        }
        if addr < 0x4000 {
            low
        } else if self.multicart {
            (1..self.rom_banks).collect()
        } else {
            (0..self.rom_banks).filter(|bank| !low.contains(bank)).collect()
        }
    }

    /// Writes RAM bank `bank` whatever the registers say, as a cheat does.
    pub(crate) fn poke_ram(&mut self, bank: usize, addr: u16, value: u8) {
        // MBC7's and TAMA5's 0xA000-0xBFFF hold registers, not their memory.
        if self.ram.is_empty() || matches!(self.kind, Kind::Mbc7 | Kind::Tama5) {
            return;
        }
        let (offset, value) = match self.kind {
            Kind::Mbc2 => (addr as usize & 0x1FF, value & 0x0F),
            _ => ((bank * 0x2000 + (addr as usize & 0x1FFF)) % self.ram.len(), value),
        };
        if self.ram[offset] != value {
            self.ram[offset] = value;
            self.ram_generation += 1;
        }
    }

    /// Restores a save, with the clock's footer when it has one; other bytes past the RAM's
    /// size are ignored.
    pub fn load_battery_ram(&mut self, save: &[u8]) -> Result<(), SaveError> {
        if self.battery_save().is_none() {
            return Err(SaveError::NoBattery);
        }
        let len = self.ram.len();
        let bytes = save.get(..len).ok_or(SaveError::TooShort {
            expected: len,
            actual: save.len(),
        })?;
        self.ram.copy_from_slice(bytes);
        if self.kind == Kind::Mbc7 {
            mbc7::take_save(&mut self.ram);
        }
        if self.timer {
            self.clock.load_footer(&mut self.rtc, &save[len..]);
        }
        if self.kind == Kind::Huc3 {
            self.huc3.load_footer(&save[len..]);
        }
        if self.kind == Kind::Tama5 {
            self.tama5.load_footer(&save[len..]);
        }
        Ok(())
    }

    // Where each half of the ROM's address space starts in the ROM, by the registers as they
    // are. A bank past the ROM's wraps round to one in it.
    fn rom_starts(&self) -> [usize; 2] {
        let banks = match self.kind {
            Kind::None => [0, 1],
            Kind::Mbc1 if self.multicart => {
                // The bank register's top line is not wired: its zero check still sees all 5 bits.
                let upper = (self.upper_bank as usize) << 4;
                let low = if self.banking_mode { upper } else { 0 };
                [low, upper | (self.rom_bank as usize & 0x0F)]
            }
            Kind::Mbc1 => {
                let upper = (self.upper_bank as usize) << 5;
                let low = if self.banking_mode { upper } else { 0 };
                [low, upper | self.rom_bank as usize]
            }
            Kind::Mmm01 => return self.mmm01_rom_starts(),
            _ => [0, self.rom_bank as usize],
        };
        banks.map(|bank| bank % self.rom_banks * 0x4000)
    }

    // An MMM01's registers (Pan Docs, "MMM01"): whether a game is mapped, the bits of RAM Bank
    // Low and ROM Bank Low that writes leave alone, and whether multiplex swaps RAM Bank Low
    // with ROM Bank Mid.
    fn mmm01_mapped(&self) -> bool {
        self.mmm01[0] & 0x40 != 0
    }

    fn mmm01_ram_mask(&self) -> u8 {
        self.mmm01[0] >> 4 & 0x03
    }

    // The mask's own lowest bit is never taken: ROM Bank Low's bit 0 stays writable.
    fn mmm01_rom_mask(&self) -> u8 {
        self.mmm01[1] >> 1 & 0x1E
    }

    fn mmm01_multiplex(&self) -> bool {
        self.mmm01[1] & 0x40 != 0
    }

    fn mmm01_rom_starts(&self) -> [usize; 2] {
        // The ROM is kept with the chip's last 32 KiB, the menu, first.
        let len = self.rom_banks * 0x4000;
        let at = |bank: usize| (bank * 0x4000 % len + 0x8000) % len;
        if !self.mmm01_mapped() {
            return [self.rom_banks - 2, self.rom_banks - 1].map(at);
        }
        let low = self.rom_bank as u8 & 0x1F;
        let mask = self.mmm01_rom_mask();
        // Mapping a game's bank 0 at 0x4000 maps its bank 1, by the bits the game can change.
        let low_high = if low & !mask & 0x1F == 0 { low | 1 } else { low };
        let ram_low = self.upper_bank & 0x03;
        let (mid_low, mid_high) = if self.mmm01_multiplex() {
            let ram_mask = self.mmm01_ram_mask();
            let first = if self.banking_mode { ram_low } else { ram_low & ram_mask };
            (first, ram_low)
        } else {
            let mid = self.rom_bank as u8 >> 5 & 0x03;
            (mid, mid)
        };
        let high = (self.upper_bank as usize >> 4 & 0x03) << 7;
        [
            high | (mid_low as usize) << 5 | (low & mask) as usize,
            high | (mid_high as usize) << 5 | low_high as usize,
        ]
        .map(at)
    }

    pub(crate) fn registers(&self) -> MapperRegisters {
        MapperRegisters {
            ram_enabled: self.ram_enabled,
            rom_bank: self.rom_bank,
            upper_bank: self.upper_bank,
            banking_mode: self.banking_mode,
        }
    }

    pub(crate) fn set_registers(&mut self, registers: MapperRegisters) {
        MapperRegisters {
            ram_enabled: self.ram_enabled,
            rom_bank: self.rom_bank,
            upper_bank: self.upper_bank,
            banking_mode: self.banking_mode,
        } = registers;
        self.map_rom();
    }

    /// Forgets the first of the two writes that latch an MBC3's clock.
    pub(crate) fn disarm_clock_latch(&mut self) {
        self.clock.disarm_latch();
    }

    /// Where each half of the ROM's address space starts in the ROM.
    pub(crate) fn mapped_rom(&self) -> [usize; 2] {
        self.rom_starts
    }

    /// Takes the registers as they are after something other than a write changed them.
    pub(crate) fn map_rom(&mut self) {
        self.rom_starts = self.rom_starts();
    }

    #[inline(always)]
    pub fn read_rom(&self, addr: u16) -> u8 {
        #[cfg(any(debug_assertions, test))]
        assert!(
            self.rom_starts == self.rom_starts(),
            "the ROM is mapped as the registers were"
        );
        let start = self.rom_starts[(addr >> 14 & 1) as usize];
        self.rom.get(start + (addr as usize & 0x3FFF))
            .copied()
            .unwrap_or(0xFF)
    }

    pub fn write_register(&mut self, addr: u16, value: u8) {
        self.write_register_alone(addr, value);
        self.map_rom();
    }

    /// A register write at dot `now`, which a rumble cartridge's motor is counted up to.
    pub(crate) fn write_register_at(&mut self, addr: u16, value: u8, now: u64) {
        if self.rumble && (0x4000..=0x5FFF).contains(&addr) {
            self.run_motor(now);
        }
        self.write_register(addr, value);
    }

    // Kept in the RAM bank register, so a state carries it.
    fn motor(&self) -> bool {
        self.rumble && self.upper_bank & 0x08 != 0
    }

    fn run_motor(&mut self, now: u64) {
        if self.motor() {
            self.motor_dots += now.saturating_sub(self.motor_from);
        }
        self.motor_from = now;
    }

    /// The dots the motor ran since the last call, up to dot `now`.
    pub(crate) fn take_motor_dots(&mut self, now: u64) -> u64 {
        self.run_motor(now);
        std::mem::take(&mut self.motor_dots)
    }

    fn write_register_alone(&mut self, addr: u16, value: u8) {
        match (self.kind, addr) {
            (Kind::None, _) => {}
            (Kind::Mbc1, 0x0000..=0x1FFF) => self.ram_enabled = value & 0x0F == 0x0A,
            (Kind::Mbc1, 0x2000..=0x3FFF) => self.rom_bank = (value & 0x1F).max(1) as u16,
            (Kind::Mbc1, 0x4000..=0x5FFF) => self.upper_bank = value & 3,
            (Kind::Mbc1, _) => self.banking_mode = value & 1 != 0,
            (Kind::Mbc2, 0x0000..=0x3FFF) => {
                if addr & 0x100 == 0 {
                    self.ram_enabled = value & 0x0F == 0x0A;
                } else {
                    self.rom_bank = (value & 0x0F).max(1) as u16;
                }
            }
            (Kind::Mbc2, _) => {}
            (Kind::Mbc3, 0x0000..=0x1FFF) => self.ram_enabled = value & 0x0F == 0x0A,
            (Kind::Mbc3, 0x2000..=0x3FFF) => self.rom_bank = (value & 0x7F).max(1) as u16,
            (Kind::Mbc3, 0x4000..=0x5FFF) => self.upper_bank = value,
            (Kind::Mbc3, _) if self.timer => self.clock.write_latch(&self.rtc, value),
            (Kind::Mbc3, _) => {}
            (Kind::Mbc5, 0x0000..=0x1FFF) => self.ram_enabled = value == 0x0A,
            (Kind::Mbc5, 0x2000..=0x2FFF) => self.rom_bank = self.rom_bank & 0x100 | value as u16,
            (Kind::Mbc5, 0x3000..=0x3FFF) => {
                self.rom_bank = self.rom_bank & 0xFF | ((value as u16 & 1) << 8)
            }
            (Kind::Mbc5, 0x4000..=0x5FFF) => {
                self.upper_bank = value & 0x0F
            }
            (Kind::Mbc5, _) => {}
            (Kind::Mbc7, 0x0000..=0x1FFF) => self.ram_enabled = value == 0x0A,
            (Kind::Mbc7, 0x2000..=0x3FFF) => self.rom_bank = (value & 0x7F) as u16,
            // The second enable, which wants 0x40.
            (Kind::Mbc7, 0x4000..=0x5FFF) => self.upper_bank = value,
            (Kind::Mbc7, _) => {}
            (Kind::Mmm01, _) => self.write_mmm01(addr, value),
            (Kind::Camera, 0x0000..=0x1FFF) => self.ram_enabled = value & 0x0F == 0x0A,
            (Kind::Camera, 0x2000..=0x3FFF) => self.rom_bank = (value & 0x3F) as u16,
            // Bit 4 picks the registers; otherwise a RAM bank.
            (Kind::Camera, 0x4000..=0x5FFF) => self.upper_bank = value,
            (Kind::Camera, _) => {}
            (Kind::Huc1 | Kind::Huc3, 0x0000..=0x1FFF) => self.huc_mode = value,
            (Kind::Huc1, 0x2000..=0x3FFF) => self.rom_bank = (value & 0x3F) as u16,
            (Kind::Huc3, 0x2000..=0x3FFF) => self.rom_bank = (value & 0x7F) as u16,
            (Kind::Huc1 | Kind::Huc3, 0x4000..=0x5FFF) => self.upper_bank = value & 0x03,
            (Kind::Huc1 | Kind::Huc3, _) => {}
            // TAMA5 is reached only through 0xA000-0xBFFF.
            (Kind::Tama5, _) => {}
        }
    }

    // An MMM01's writes: the bits that pick the game only while none is mapped, and the bits
    // a mask locks never.
    fn write_mmm01(&mut self, addr: u16, value: u8) {
        let unmapped = !self.mmm01_mapped();
        let take = |old: u8, writable: u8| old & !writable | value & writable;
        match addr {
            0x0000..=0x1FFF => {
                self.ram_enabled = value & 0x0F == 0x0A;
                if unmapped {
                    self.mmm01[0] = value & 0x70;
                }
            }
            0x2000..=0x3FFF => {
                let low = 0x1F & !self.mmm01_rom_mask();
                let writable = if unmapped { low | 0x60 } else { low };
                self.rom_bank = take(self.rom_bank as u8, writable) as u16;
            }
            0x4000..=0x5FFF => {
                let low = 0x03 & !self.mmm01_ram_mask();
                let writable = if unmapped { low | 0x7C } else { low };
                self.upper_bank = take(self.upper_bank, writable);
            }
            _ => {
                // Bit 6 of 0x4000 locks the mode.
                if self.upper_bank & 0x40 == 0 {
                    self.banking_mode = value & 1 != 0;
                }
                if unmapped {
                    self.mmm01[1] = value & 0x7E;
                }
            }
        }
    }

    fn ram_offset(&self, addr: u16) -> Option<usize> {
        // HuC-1 has no RAM enable: its RAM shows whenever the infrared port does not.
        let enabled = match self.kind {
            Kind::None => true,
            // The camera's RAM reads whatever its enable says; writes check it themselves.
            Kind::Camera => true,
            Kind::Huc1 => !self.ir_selected(),
            Kind::Huc3 => matches!(self.huc_mode, 0x00 | 0x0A),
            _ => self.ram_enabled,
        };
        if !enabled || self.ram.is_empty() {
            return None;
        }
        let bank = match self.kind {
            Kind::Mbc1 if self.banking_mode => self.upper_bank as usize,
            // A rumble cartridge's bit 3 is its motor's.
            Kind::Mbc5 if self.rumble => (self.upper_bank & 0x07) as usize,
            Kind::Mbc3 | Kind::Mbc5 | Kind::Huc1 | Kind::Huc3 => self.upper_bank as usize,
            Kind::Camera => (self.upper_bank & 0x0F) as usize,
            Kind::Mmm01 => {
                let high = (self.upper_bank >> 2 & 0x03) << 2;
                let low = if self.mmm01_multiplex() {
                    self.rom_bank as u8 >> 5 & 0x03
                } else if self.banking_mode {
                    self.upper_bank & 0x03
                } else {
                    self.upper_bank & self.mmm01_ram_mask()
                };
                (high | low) as usize
            }
            _ => 0,
        };
        let offset = match self.kind {
            Kind::Mbc2 => addr as usize & 0x1FF,
            _ => bank * 0x2000 + (addr as usize & 0x1FFF),
        };
        Some(offset % self.ram.len())
    }

    fn rtc_register(&self) -> Option<usize> {
        let selected = self.kind == Kind::Mbc3 && self.ram_enabled;
        (selected && (0x08..=0x0C).contains(&self.upper_bank))
            .then(|| self.upper_bank as usize - 0x08)
    }

    // Whether MBC7's registers show: both enables set, in 0xA000-0xAFFF.
    fn mbc7_selected(&self, addr: u16) -> bool {
        self.ram_enabled && self.upper_bank == 0x40 && addr < 0xB000
    }

    #[cfg(test)]
    pub fn read_ram(&self, addr: u16) -> u8 {
        self.read_ram_at(addr, 0)
    }

    /// Reads 0xA000-0xBFFF at dot `now`, which a camera's capture runs to.
    pub(crate) fn read_ram_at(&self, addr: u16, now: u64) -> u8 {
        if self.kind == Kind::Camera {
            return match () {
                _ if self.upper_bank & 0x10 != 0 => self.camera.read(addr, now),
                // RAM reads 0x00 while a capture runs.
                _ if self.camera.busy(now) => 0x00,
                _ => self.ram_offset(addr).map_or(0xFF, |offset| self.ram[offset]),
            };
        }
        if self.kind == Kind::Tama5 {
            return self.tama5.read(addr);
        }
        if self.kind == Kind::Mbc7 {
            return match self.mbc7_selected(addr) {
                true => self.mbc7.read(addr),
                false => 0xFF,
            };
        }
        if self.kind == Kind::Huc3 {
            match self.huc_mode {
                0x0C => return self.huc3.answer(),
                // The clock's semaphore: ready unless a tone is playing.
                0x0D => return if self.huc3.busy(now) { 0x00 } else { 0x01 },
                _ => {}
            }
        }
        if let Some(reg) = self.rtc_register() {
            return if self.timer {
                self.clock.read(reg)
            } else {
                self.rtc[reg]
            };
        }
        match self.ram_offset(addr) {
            Some(offset) if self.kind == Kind::Mbc2 => self.ram[offset] | 0xF0,
            Some(offset) => self.ram[offset],
            None => 0xFF,
        }
    }

    pub fn write_ram(&mut self, addr: u16, value: u8) {
        self.write_ram_at(addr, value, 0, 4);
    }

    /// Writes 0xA000-0xBFFF at dot `now`, `dots_per_cycle` dots an M-cycle.
    pub(crate) fn write_ram_at(&mut self, addr: u16, value: u8, now: u64, dots_per_cycle: u64) {
        if self.kind == Kind::Camera {
            if self.upper_bank & 0x10 != 0 {
                // A picture is not a change to save: the game copies the ones it keeps.
                self.camera.write(addr, value, now, dots_per_cycle, &mut self.ram);
                return;
            }
            if !self.ram_enabled || self.camera.busy(now) {
                return;
            }
        }
        if self.kind == Kind::Tama5 {
            match self.tama5.write(addr, value, &self.ram) {
                tama5::Effect::None => {}
                tama5::Effect::RomBank(bank) => {
                    self.rom_bank = bank;
                    self.map_rom();
                }
                tama5::Effect::Ram(at, byte) => {
                    if std::mem::replace(&mut self.ram[at], byte) != byte {
                        self.ram_generation += 1;
                    }
                }
                tama5::Effect::Clock => self.ram_generation += 1,
            }
            return;
        }
        if self.kind == Kind::Mbc7 {
            if self.mbc7_selected(addr) && self.mbc7.write(addr, value, &mut self.ram) {
                self.ram_generation += 1;
            }
            return;
        }
        if self.ir_selected() {
            self.ir_led = value & 1 != 0;
            return;
        }
        match (self.kind, self.huc_mode) {
            (Kind::Huc3, 0x0B) => {
                if self.huc3.command(value, now) {
                    self.ram_generation += 1;
                }
                return;
            }
            (Kind::Huc3, 0x00 | 0x0C | 0x0D) => return,
            _ => {}
        }
        if let Some(reg) = self.rtc_register() {
            if !self.timer {
                self.rtc[reg] = value;
            } else if self.clock.write(&mut self.rtc, reg, value) {
                self.ram_generation += 1;
            }
            return;
        }
        if let Some(offset) = self.ram_offset(addr) {
            let value = if self.kind == Kind::Mbc2 {
                value & 0x0F
            } else {
                value
            };
            if self.ram[offset] != value {
                self.ram[offset] = value;
                self.ram_generation += 1;
            }
        }
    }
}

crate::state::snapshot!(Mbc {
    ram: Vec<u8>,
    ram_enabled: bool,
    rom_bank: u16,
    upper_bank: u8,
    banking_mode: bool,
    rtc: [u8; 5],
    clock: Clock,
    huc_mode: u8,
    ir_led: bool,
    huc3: Huc3Clock,
    mbc7: Mbc7,
    camera: Camera,
    tama5: Tama5,
    mmm01: [u8; 2],
} skip { kind, cartridge, rom, rom_banks, rom_starts, multicart, rumble, motor_from, motor_dots, timer, ram_generation });

#[cfg(test)]
mod tests {
    use super::*;

    fn cart(kind: u8, ram_code: u8) -> Mbc {
        let mut rom = vec![0; 0x8000];
        rom[0x147] = kind;
        rom[0x149] = ram_code;
        rom[0x14D] = rom[0x134..0x14D]
            .iter()
            .fold(0u8, |sum, &b| sum.wrapping_sub(b).wrapping_sub(1));
        Mbc::new(Cartridge::new(rom).unwrap()).unwrap()
    }

    // A 1 MiB MBC1 ROM whose 16-bank games each start with the logo, or only the first does.
    fn collection(games: usize) -> Mbc {
        let mut rom = vec![0; 0x10_0000];
        for game in 0..games {
            let at = game * 0x40000;
            rom[at + 0x104..at + 0x134].copy_from_slice(&TEST_LOGO);
        }
        rom[0x147] = 0x01;
        rom[0x148] = 0x05;
        rom[0x14D] = rom[0x134..0x14D]
            .iter()
            .fold(0u8, |sum, &b| sum.wrapping_sub(b).wrapping_sub(1));
        Mbc::new(Cartridge::new(rom).unwrap()).unwrap()
    }

    #[test]
    fn tama5_banks_rom_and_keeps_ram_and_clock_through_0xa000() {
        let mut rom = vec![0; 0x80000];
        for bank in 0..0x20 {
            rom[bank * 0x4000 + 1] = bank as u8;
        }
        rom[0x147] = 0xFD;
        rom[0x148] = 0x04;
        // A RAM size code no other cartridge takes still loads.
        rom[0x149] = 0x0A;
        rom[0x14D] = rom[0x134..0x14D]
            .iter()
            .fold(0u8, |sum, &b| sum.wrapping_sub(b).wrapping_sub(1));
        let mut mbc = Mbc::new(Cartridge::new(rom).unwrap()).unwrap();
        let set = |mbc: &mut Mbc, reg: u8, value: u8| {
            mbc.write_ram(0xA001, reg);
            mbc.write_ram(0xA000, value);
        };
        mbc.write_ram(0xA001, 0x0A);
        assert_eq!(mbc.read_ram(0xA000), 0xF1);
        set(&mut mbc, 0x00, 0x03);
        set(&mut mbc, 0x01, 0x01);
        assert_eq!(mbc.read_rom(0x4001), 0x13);
        for (reg, value) in [(0x04, 0xC), (0x05, 0x3), (0x06, 0x1), (0x07, 0x2)] {
            set(&mut mbc, reg, value);
        }
        assert_eq!(mbc.ram_generation(), 1);
        let save = mbc.battery_save().unwrap();
        assert_eq!(save.len(), 32 + tama5::FOOTER_LEN);
        assert_eq!(save[0x12], 0x3C);
        assert!(save_fits(&mbc.cartridge().rom()[..0x150], save.len()));
        assert!(save_fits(&mbc.cartridge().rom()[..0x150], 32));
        let mut again = Mbc::new(mbc.cartridge().clone()).unwrap();
        again.load_battery_ram(&save).unwrap();
        assert_eq!(again.battery_save().unwrap()[..32], save[..32]);
        mbc.poke_ram(0, 0xA000, 0x55);
        assert_eq!(mbc.battery_save().unwrap()[0], 0xFF, "a cheat leaves the registers alone");
    }

    #[test]
    fn a_multi_game_mbc1_picks_16_bank_games_with_its_upper_bits() {
        let mut mbc = collection(4);
        mbc.write_register(0x4000, 2);
        mbc.write_register(0x2000, 0x13);
        assert_eq!(mbc.rom_starts(), [0, (0x20 | 0x03) * 0x4000], "bit 4 of the bank is not wired");
        mbc.write_register(0x2000, 0x10);
        assert_eq!(mbc.rom_starts()[1], 0x20 * 0x4000, "its zero check still sees bit 4");
        mbc.write_register(0x6000, 1);
        assert_eq!(mbc.rom_starts()[0], 0x20 * 0x4000, "the game's first bank at 0x0000");
        let mut plain = collection(1);
        plain.write_register(0x4000, 2);
        plain.write_register(0x2000, 0x13);
        assert_eq!(plain.rom_starts()[1], 0x53 * 0x4000 % 0x10_0000, "an ordinary MBC1");
    }

    #[test]
    fn a_cheat_on_a_multi_game_mbc1_reaches_every_game() {
        let mbc = collection(4);
        assert_eq!(mbc.banks_at(0x0100), [0, 0x10, 0x20, 0x30]);
        let high = mbc.banks_at(0x4100);
        assert!(high.contains(&0x10) && high.contains(&0x11) && !high.contains(&0));
        let plain = collection(1);
        assert_eq!(plain.banks_at(0x0100), [0, 0x20]);
    }

    #[test]
    fn a_save_fits_a_cartridge_as_long_as_the_cartridge_writes_it() {
        for (kind, ram_code) in [
            (0x03, 2),
            (0x06, 0),
            (0x0F, 0),
            (0x10, 3),
            (0x13, 3),
            (0x1B, 4),
            (0x1E, 5),
            (0x22, 0),
            (0xFD, 0),
        ] {
            let mbc = cart(kind, ram_code);
            let len = mbc.battery_save().unwrap().len();
            let header = &mbc.cartridge().rom()[..0x150];
            assert!(save_fits(header, len), "{kind:#04x} takes its own save");
            assert!(
                !save_fits(header, len + 1),
                "{kind:#04x} refuses a longer one"
            );
            assert!(
                !save_fits(header, len.saturating_sub(1)),
                "{kind:#04x} refuses a shorter one"
            );
        }
        let timed = cart(0x10, 3);
        let header = &timed.cartridge().rom()[..0x150];
        assert!(
            save_fits(header, 0x8000),
            "a clock's footer may be left out"
        );
        assert!(
            save_fits(header, 0x8000 + 44),
            "or be another emulator's shorter one"
        );
        for (kind, ram_code) in [(0x01, 2), (0x02, 2), (0x00, 0), (0x03, 0)] {
            let mbc = cart(kind, ram_code);
            assert!(
                !save_fits(&mbc.cartridge().rom()[..0x150], 0x2000),
                "{kind:#04x} keeps no save"
            );
        }
        assert!(
            !save_fits(&[0; 0x100], 0x2000),
            "a header too short to read"
        );
    }

    #[test]
    fn a_rumble_cartridge_s_motor_runs_while_bit_3_of_the_ram_bank_is_set() {
        let mut mbc = cart(0x1E, 3);
        mbc.write_register(0x0000, 0x0A);
        mbc.write_register_at(0x4000, 0x09, 100);
        mbc.write_ram(0xA000, 7);
        mbc.write_register_at(0x4000, 0x01, 200);
        assert_eq!(mbc.read_ram(0xA000), 7, "the motor's bit is not a bank bit");
        mbc.write_register_at(0x4000, 0x09, 300);
        mbc.write_register_at(0x5FFF, 0x01, 400);
        mbc.write_register_at(0x4000, 0x08, 1000);
        assert_eq!(mbc.take_motor_dots(1500), 100 + 100 + 500);
        assert_eq!(mbc.take_motor_dots(1600), 100);
        mbc.write_register_at(0x2000, 0x00, 1700);
        assert_eq!(mbc.take_motor_dots(1800), 200, "a ROM bank write leaves the motor");
        let mut plain = cart(0x1B, 3);
        plain.write_register_at(0x4000, 0x08, 0);
        assert_eq!(plain.take_motor_dots(100), 0);
        assert_eq!(plain.upper_bank, 8);
    }

    #[test]
    fn only_a_changed_byte_in_enabled_ram_counts() {
        let mut mbc = cart(0x13, 2);
        mbc.write_ram(0xA000, 1);
        assert_eq!(mbc.ram_generation(), 0);
        mbc.write_register(0x0000, 0x0A);
        mbc.write_ram(0xA000, 1);
        mbc.write_ram(0xA000, 1);
        assert_eq!(mbc.ram_generation(), 1);
        mbc.write_register(0x4000, 0x08);
        mbc.write_ram(0xA000, 5);
        assert_eq!(mbc.ram_generation(), 1);
    }

    #[test]
    fn a_save_restores_the_ram_and_may_carry_more() {
        let mut mbc = cart(0x03, 2);
        let mut save = vec![7; 0x2000];
        save.extend_from_slice(&[0; 48]);
        mbc.load_battery_ram(&save).unwrap();
        mbc.write_register(0x0000, 0x0A);
        assert_eq!(mbc.read_ram(0xBFFF), 7);
        assert_eq!(mbc.battery_ram().unwrap().len(), 0x2000);
        assert_eq!(
            mbc.load_battery_ram(&[0; 0x1000]),
            Err(SaveError::TooShort {
                expected: 0x2000,
                actual: 0x1000
            })
        );
    }

    #[test]
    fn a_timer_cartridge_counts_its_clock_and_saves_it_after_the_ram() {
        let mut mbc = cart(0x10, 2);
        mbc.write_register(0x0000, 0x0A);
        mbc.write_register(0x4000, 0x08);
        mbc.write_ram(0xA000, 30);
        mbc.write_ram(0xA000, 30);
        assert_eq!(mbc.ram_generation(), 1, "a clock set is saved");
        mbc.run_clock(5 * crate::CLOCK_HZ as u64 * crate::rtc::TICKS_PER_DOT);
        assert_eq!(mbc.read_ram(0xA000), 30);
        mbc.write_register(0x6000, 0x00);
        mbc.write_register(0x6000, 0x01);
        assert_eq!(mbc.read_ram(0xA000), 35);
        assert_eq!(mbc.ram_generation(), 1, "time passing is not");

        let save = mbc.battery_save().unwrap();
        assert_eq!(save.len(), 0x2000 + FOOTER_LEN);
        let mut other = cart(0x10, 2);
        other.load_battery_ram(&save).unwrap();
        assert_eq!(other.battery_save().unwrap(), save);
    }

    #[test]
    fn a_timer_without_ram_still_keeps_its_clock() {
        let mbc = cart(0x0F, 0);
        assert!(mbc.battery_ram().is_none());
        assert_eq!(mbc.battery_save().map(|save| save.len()), Some(FOOTER_LEN));
    }

    #[test]
    fn an_mbc3_without_a_timer_holds_what_was_written() {
        let mut mbc = cart(0x13, 2);
        mbc.write_register(0x0000, 0x0A);
        mbc.write_register(0x4000, 0x08);
        mbc.write_ram(0xA000, 0xFF);
        mbc.run_clock(5 * crate::CLOCK_HZ as u64 * crate::rtc::TICKS_PER_DOT);
        assert_eq!(mbc.read_ram(0xA000), 0xFF);
        assert_eq!(mbc.battery_save().unwrap().len(), 0x2000);
    }

    #[test]
    fn huc1_shows_its_ram_unless_its_infrared_port_is_picked() {
        let mut mbc = cart(0xFF, 3);
        mbc.write_register(0x4000, 0x02);
        mbc.write_ram(0xA123, 0x5A);
        assert_eq!(mbc.read_ram(0xA123), 0x5A, "no RAM enable to write first");
        mbc.write_register(0x0000, 0x0E);
        assert!(mbc.ir_selected());
        mbc.write_ram(0xA000, 0x01);
        assert!(mbc.ir_led());
        mbc.write_register(0x0000, 0x0A);
        assert!(!mbc.ir_selected() && mbc.ir_led(), "the LED stays as it was");
        assert_eq!(mbc.read_ram(0xA123), 0x5A, "the LED's write left the RAM");
        assert_eq!(mbc.battery_save().unwrap().len(), 0x8000);
    }

    #[test]
    fn huc3_reaches_ram_clock_or_infrared_by_its_mode() {
        let mut mbc = cart(0xFE, 3);
        mbc.write_register(0x0000, 0x0A);
        mbc.write_register(0x4000, 0x01);
        mbc.write_ram(0xA000, 0x77);
        mbc.write_register(0x0000, 0x00);
        assert_eq!(mbc.read_ram(0xA000), 0x77, "mode 0 reads the RAM");
        mbc.write_ram(0xA000, 0x11);
        assert_eq!(mbc.read_ram(0xA000), 0x77, "and does not write it");
        mbc.write_register(0x0000, 0x0D);
        assert_eq!(mbc.read_ram(0xA000) & 1, 1, "the clock is ready");
        mbc.write_register(0x0000, 0x0B);
        mbc.write_ram(0xA000, 0x62);
        mbc.write_register(0x0000, 0x0C);
        assert_eq!(mbc.read_ram(0xA000), 0x01, "and says so");
        mbc.write_register(0x0000, 0x0E);
        assert!(mbc.ir_selected());
        mbc.write_register(0x0000, 0x05);
        assert_eq!(mbc.read_ram(0xA000), 0xFF, "other modes reach nothing");
        let save = mbc.battery_save().unwrap();
        assert_eq!(save.len(), 0x8000 + crate::huc3::FOOTER_LEN);
        assert!(save_fits(&mbc.cartridge().rom()[..0x150], save.len()));
        assert!(save_fits(&mbc.cartridge().rom()[..0x150], 0x8000));
        assert!(
            save_fits(&mbc.cartridge().rom()[..0x150], 0x8000 + 12),
            "as FlashGBX backs it up"
        );
        let mut other = cart(0xFE, 3);
        other.load_battery_ram(&save).unwrap();
        assert_eq!(other.battery_save().unwrap(), save);
    }

    #[test]
    fn huc3_banks_rom_0_into_the_upper_half() {
        let mut rom = vec![0; 0x20000];
        for bank in 0..8 {
            rom[bank * 0x4000 + 0x100] = bank as u8;
        }
        rom[0x147] = 0xFE;
        rom[0x148] = 2;
        rom[0x149] = 3;
        rom[0x14D] = rom[0x134..0x14D]
            .iter()
            .fold(0u8, |sum, &b| sum.wrapping_sub(b).wrapping_sub(1));
        let mut mbc = Mbc::new(Cartridge::new(rom).unwrap()).unwrap();
        mbc.write_register(0x2000, 0x00);
        assert_eq!(mbc.read_rom(0x4100), 0);
        mbc.write_register(0x2000, 0x85);
        assert_eq!(mbc.read_rom(0x4100), 5);
    }

    // A Pocket Camera: 1 MiB of ROM, 128 KiB of RAM.
    fn camera() -> Mbc {
        let mut rom = vec![0; 0x10_0000];
        for bank in 0..64 {
            rom[bank * 0x4000 + 0x100] = bank as u8;
        }
        rom[0x147] = 0xFC;
        rom[0x148] = 5;
        rom[0x149] = 4;
        rom[0x14D] = rom[0x134..0x14D]
            .iter()
            .fold(0u8, |sum, &b| sum.wrapping_sub(b).wrapping_sub(1));
        Mbc::new(Cartridge::new(rom).unwrap()).unwrap()
    }

    #[test]
    fn the_camera_banks_rom_and_ram_like_an_mbc3_and_keeps_a_battery_save() {
        let mut mbc = camera();
        assert!(mbc.has_camera());
        mbc.write_register(0x2000, 0x00);
        assert_eq!(mbc.read_rom(0x4100), 0, "bank 0 can show in the upper half");
        mbc.write_register(0x2000, 0x7F);
        assert_eq!(mbc.read_rom(0x4100), 0x3F);
        mbc.write_register(0x4000, 0x03);
        mbc.write_ram(0xA010, 0x55);
        assert_eq!(mbc.read_ram(0xA010), 0xFF, "RAM is not written while disabled");
        mbc.write_register(0x0000, 0x0A);
        mbc.write_ram(0xA010, 0x55);
        mbc.write_register(0x0000, 0x00);
        assert_eq!(mbc.read_ram(0xA010), 0x55, "but reads whatever the enable says");
        assert_eq!(mbc.battery_save().unwrap().len(), 0x20000);
        assert!(save_fits(&mbc.cartridge().rom()[..0x150], 0x20000));
    }

    #[test]
    fn a_capture_holds_ram_for_its_time_then_shows_its_picture() {
        let mut mbc = camera();
        mbc.write_register(0x0000, 0x0A);
        mbc.write_register(0x4000, 0x00);
        mbc.write_ram_at(0xA100, 0x12, 0, 4);
        mbc.write_register(0x4000, 0x10);
        // Exposure 0x0300; the matrix's thresholds all 0x80, so a picture is black or white.
        mbc.write_ram_at(0xA002, 0x03, 0, 4);
        mbc.write_ram_at(0xA003, 0x00, 0, 4);
        mbc.write_ram_at(0xA001, 0x80, 0, 4);
        for reg in 0x06..0x36 {
            mbc.write_ram_at(0xA000 + reg, 0x80, 0, 4);
        }
        assert_eq!(mbc.read_ram_at(0xA081, 0), 0x00, "write-only registers read 0");
        // A white left half, a black right half.
        let picture: Vec<u8> = (0..crate::CAMERA_WIDTH * crate::CAMERA_HEIGHT)
            .map(|i| if i % 128 < 64 { 0xFF } else { 0x00 })
            .collect();
        mbc.set_camera_picture(Some(picture.into()));
        let generation = mbc.ram_generation();
        mbc.write_ram_at(0xA080, 0x01, 1000, 4);
        let cycles = 32446 + 16 * 0x0300;
        let end = 1000 + cycles * 4;
        assert_eq!(mbc.read_ram_at(0xA000, end - 1), 0x01, "busy");
        assert_eq!(mbc.read_ram_at(0xA000, end), 0x00, "done");
        mbc.write_register(0x4000, 0x00);
        assert_eq!(mbc.read_ram_at(0xA100, end - 1), 0x00, "RAM reads 0 during a capture");
        mbc.write_ram_at(0xA100, 0x34, end - 1, 4);
        // The first tile is white (colour 0), the last of a row black (colour 3).
        assert_eq!(mbc.read_ram_at(0xA100, end), 0x00);
        assert_eq!(mbc.read_ram_at(0xA100 + 15 * 16, end), 0xFF);
        assert_eq!(mbc.read_ram_at(0xA100 + 15 * 16 + 1, end), 0xFF);
        assert_eq!(mbc.ram_generation(), generation, "a picture is no change to save");
        // Stopping a capture ends it at once.
        mbc.write_register(0x4000, 0x10);
        mbc.write_ram_at(0xA000, 0x01, end, 2);
        assert_eq!(mbc.read_ram_at(0xA000, end + cycles * 2 - 1), 0x01, "double speed: half the dots");
        mbc.write_ram_at(0xA000, 0x00, end + 10, 2);
        assert_eq!(mbc.read_ram_at(0xA000, end + 10), 0x00);
    }

    #[test]
    fn the_camera_s_registers_ride_in_a_state() {
        use crate::state::Snapshot;
        let mut mbc = camera();
        mbc.write_register(0x4000, 0x10);
        mbc.write_ram_at(0xA004, 0x5A, 0, 4);
        mbc.write_ram_at(0xA000, 0x07, 0, 4);
        let mut out = Vec::new();
        mbc.camera.save_to(&mut out);
        let mut other = Camera::new();
        let layout = crate::state::Layout::parse(&intact_state::layout_of::<Camera>()).unwrap();
        other.load_from(&mut crate::state::Reader::new(&out), &layout).unwrap();
        assert_eq!(other, mbc.camera);
        assert_eq!(other.read(0xA000, 0), 0x07);
    }

    #[test]
    fn command_master_s_eeprom_is_twice_kirby_s_and_a_cheat_leaves_it() {
        let mut rom = vec![0; 0x20_0000];
        rom[0x147] = 0x22;
        rom[0x148] = 6;
        rom[0x14D] = rom[0x134..0x14D]
            .iter()
            .fold(0u8, |sum, &b| sum.wrapping_sub(b).wrapping_sub(1));
        let mut mbc = Mbc::new(Cartridge::new(rom).unwrap()).unwrap();
        assert_eq!(mbc.battery_save().unwrap().len(), 512);
        assert!(save_fits(&mbc.cartridge().rom()[..0x150], 512));
        assert!(!save_fits(&mbc.cartridge().rom()[..0x150], 256));
        mbc.poke_ram(0, 0xA000, 0);
        assert_eq!(mbc.ram_generation(), 0);
        assert_eq!(cart(0x22, 0).battery_save().unwrap().len(), 256);
    }

    #[test]
    fn a_kirby_save_kept_low_byte_first_is_turned_round() {
        let mut mbc = cart(0x22, 0);
        let mut save = vec![0; 256];
        save[..6].copy_from_slice(b"ATAM\x1d\x00");
        mbc.load_battery_ram(&save).unwrap();
        assert_eq!(&mbc.battery_save().unwrap()[..6], b"TAMA\x00\x1d");
        save[..4].copy_from_slice(b"TAMA");
        mbc.load_battery_ram(&save).unwrap();
        assert_eq!(&mbc.battery_save().unwrap()[..4], b"TAMA", "high byte first stays");
    }

    #[test]
    fn mbc2_keeps_its_built_in_ram() {
        let mbc = cart(0x06, 0);
        assert_eq!(mbc.battery_ram().map(<[u8]>::len), Some(512));
    }

    #[test]
    fn no_battery_no_save() {
        let mut mbc = cart(0x02, 2);
        assert!(mbc.battery_ram().is_none());
        assert_eq!(
            mbc.load_battery_ram(&[0; 0x2000]),
            Err(SaveError::NoBattery)
        );
    }

    // A 512 KiB MMM01 in the chip's order: each bank holds its number at 0x2000 within it, and
    // the menu's header sits in the last 32 KiB.
    fn mmm01_rom(kind: u8, ram_code: u8) -> Vec<u8> {
        let mut rom = vec![0; 0x80000];
        for bank in 0..32 {
            rom[bank * 0x4000 + 0x2000] = bank as u8;
        }
        for game in [0, 8, 16, 24] {
            rom[game * 0x4000 + 0x104..][..0x30].copy_from_slice(&TEST_LOGO);
        }
        let menu = &mut rom[0x78000..];
        menu[0x104..0x134].copy_from_slice(&TEST_LOGO);
        menu[0x134..0x13A].copy_from_slice(b"MMM01!");
        menu[0x147] = kind;
        menu[0x148] = 0x00;
        menu[0x149] = ram_code;
        menu[0x14D] = menu[0x134..0x14D]
            .iter()
            .fold(0u8, |sum, &b| sum.wrapping_sub(b).wrapping_sub(1));
        rom
    }

    fn mmm01(rom: Vec<u8>) -> Mbc {
        Mbc::new(Cartridge::new(rom).unwrap()).unwrap()
    }

    fn banks(mbc: &Mbc) -> [u8; 2] {
        [mbc.read_rom(0x2000), mbc.read_rom(0x6000)]
    }

    // What a menu writes to start a game: the ROM bank, the mode with the ROM mask, the RAM
    // bank with the mode lock, then the RAM mask with mapping on.
    fn start_game(mbc: &mut Mbc, rom_bank: u8, rom_mask: u8, ram_bank: u8, ram_mask: u8) {
        mbc.write_register(0x2000, rom_bank);
        mbc.write_register(0x6000, rom_mask << 1);
        mbc.write_register(0x4000, 0x40 | ram_bank);
        mbc.write_register(0x0000, ram_mask << 4);
        mbc.write_register(0x0000, 0x40 | ram_mask << 4);
    }

    #[test]
    fn an_mmm01_starts_in_its_menu_in_the_last_32_kib() {
        let rom = mmm01_rom(0x0B, 0);
        let mbc = mmm01(rom.clone());
        assert_eq!(mbc.cartridge().title(), "MMM01!", "the menu's header describes it");
        assert_eq!(mbc.cartridge().rom().len(), 0x80000, "the whole chip is kept");
        assert_eq!(banks(&mbc), [30, 31]);
        let mut menu_first = rom[0x78000..].to_vec();
        menu_first.extend_from_slice(&rom[..0x78000]);
        let reordered = mmm01(menu_first);
        assert_eq!(banks(&reordered), [30, 31], "a dump with the menu first reads the same");
    }

    #[test]
    fn an_mmm01_game_banks_like_an_mbc1_inside_its_part() {
        for order in [false, true] {
            let mut rom = mmm01_rom(0x0B, 0);
            if order {
                rom.rotate_left(0x78000);
            }
            let mut mbc = mmm01(rom);
            // The second of four 128 KiB games: ROM Bank Low's bits 3-4 pick it.
            start_game(&mut mbc, 0x08, 0x18, 0, 0);
            assert_eq!(banks(&mbc), [8, 9], "the game's bank 0 maps its bank 1");
            mbc.write_register(0x2000, 0x03);
            assert_eq!(banks(&mbc), [8, 11]);
            mbc.write_register(0x2000, 0xFF);
            assert_eq!(banks(&mbc), [8, 15], "the game reaches only its own banks");
            mbc.write_register(0x0000, 0x00);
            mbc.write_register(0x2000, 0x60);
            mbc.write_register(0x4000, 0x30);
            assert_eq!(banks(&mbc), [8, 9], "mapped, the game can't leave");
        }
    }

    #[test]
    fn an_mmm01_s_mid_and_high_bits_pick_the_game_s_part() {
        let mut mbc = mmm01(mmm01_rom(0x0B, 0));
        // A 32 KiB game at bank 0x22 % 32 = 2: mid bits 01, low bits locked but bit 0.
        start_game(&mut mbc, 0x22, 0x1E, 0, 0);
        assert_eq!(banks(&mbc), [2, 3]);
        mbc.write_register(0x2000, 0x00);
        assert_eq!(banks(&mbc), [2, 3], "bank 0 still maps bank 1");
        mbc.write_register(0x2000, 0x01);
        assert_eq!(banks(&mbc), [2, 3]);
    }

    #[test]
    fn an_mmm01_s_ram_masks_keep_a_game_to_its_bank() {
        let mut mbc = mmm01(mmm01_rom(0x0D, 4));
        start_game(&mut mbc, 0x00, 0x00, 0x05, 0x3);
        mbc.write_register(0x0000, 0x0A);
        mbc.write_ram(0xA000, 0x42);
        assert_eq!(mbc.ram[0x2000 * 5], 0x42, "RAM Bank High and Low pick bank 5");
        mbc.write_register(0x4000, 0x02);
        mbc.write_register(0x6000, 0x01);
        assert_eq!(mbc.read_ram(0xA000), 0x42, "a locked bit can't change");
        mbc.write_register(0x0000, 0x00);
        assert_eq!(mbc.read_ram(0xA000), 0xFF, "the game still turns its RAM off");
        assert!(mbc.battery_save().is_some());
    }

    #[test]
    fn an_mmm01_s_mode_lock_holds_mode_0() {
        let mut mbc = mmm01(mmm01_rom(0x0D, 3));
        start_game(&mut mbc, 0x00, 0x00, 0x00, 0x0);
        mbc.write_register(0x0000, 0x0A);
        mbc.write_register(0x4000, 0x01);
        mbc.write_register(0x6000, 0x01);
        mbc.write_ram(0xA000, 7);
        assert_eq!(mbc.ram[0], 7, "mode 0 keeps bank 0");
    }

    #[test]
    fn a_cheat_on_an_mmm01_reaches_the_banks_each_half_shows() {
        let mbc = mmm01(mmm01_rom(0x0B, 0));
        // Kept menu first: the chip's bank n is bank n + 2.
        assert_eq!(mbc.banks_at(0x0150), [0, 2, 10, 18, 26]);
        let high = mbc.banks_at(0x4150);
        assert_eq!(high.len(), 27);
        assert!(high.contains(&1) && !high.contains(&2));
    }

    #[test]
    fn a_header_without_the_logo_is_no_mmm01_menu() {
        let mut rom = mmm01_rom(0x0B, 0);
        rom[0x78104] ^= 0xFF;
        assert!(Cartridge::new(rom).is_err(), "the first game's zeroed header doesn't add up");
    }

    #[test]
    fn a_save_fits_an_mmm01_by_its_menu_s_header() {
        let rom = mmm01_rom(0x0D, 3);
        assert!(save_fits(&rom, 0x8000));
        assert!(!save_fits(&rom, 0x2000));
        assert!(!save_fits(&mmm01_rom(0x0C, 3), 0x8000), "no battery");
    }
}
