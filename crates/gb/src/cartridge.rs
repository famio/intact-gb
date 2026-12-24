use std::fmt;
use std::sync::Arc;

const HEADER_END: usize = 0x150;
const LOGO: usize = 0x104;
const TITLE: usize = 0x134;
const COLOR_FLAG: usize = 0x143;
const KIND: usize = 0x147;
const ROM_SIZE: usize = 0x148;
const RAM_SIZE: usize = 0x149;
const NEW_LICENSEE: usize = 0x144;
const OLD_LICENSEE: usize = 0x14B;
const HEADER_CHECKSUM: usize = 0x14D;

/// What a cartridge's header says of the Game Boy Color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorSupport {
    /// Made for the Game Boy.
    Monochrome,
    /// Made for both.
    Enhanced,
    /// Made for the Color alone.
    Required,
}

/// Why a ROM does not run.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CartridgeError {
    /// It has this many bytes, too few for a header.
    TooShort(usize),
    /// The header's checksum is wrong, which a boot ROM stops at too.
    HeaderChecksum {
        /// What the header holds.
        stored: u8,
        /// What it should.
        computed: u8,
    },
    /// The header's ROM size code is none there is.
    UnknownRomSize(u8),
    /// The header's RAM size code is none there is.
    UnknownRamSize(u8),
    /// The file is shorter than the ROM.
    Truncated {
        /// The ROM's bytes by the header.
        declared: usize,
        /// The file's.
        actual: usize,
    },
    /// The core does not have the header's cartridge type.
    UnsupportedMapper(u8),
}

impl fmt::Display for CartridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort(len) => write!(f, "{len} bytes is too short for a cartridge header"),
            Self::HeaderChecksum { stored, computed } => {
                write!(
                    f,
                    "header checksum is {stored:#04x}, expected {computed:#04x}"
                )
            }
            Self::UnknownRomSize(code) => write!(f, "unknown ROM size code {code:#04x}"),
            Self::UnknownRamSize(code) => write!(f, "unknown RAM size code {code:#04x}"),
            Self::Truncated { declared, actual } => {
                write!(
                    f,
                    "header declares {declared} bytes of ROM, file has {actual}"
                )
            }
            Self::UnsupportedMapper(kind) => {
                write!(f, "cartridge type {kind:#04x} is not supported")
            }
        }
    }
}

impl std::error::Error for CartridgeError {}

impl fmt::Debug for Cartridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cartridge")
            .field("title", &self.title)
            .field("kind", &self.kind())
            .finish_non_exhaustive()
    }
}

// The most ROM an MBC addresses: MBC5's 512 banks.
const MAX_ROM: usize = 0x80_0000;

// Whether a file past the `declared` ROM is a bigger chip rather than an overdump.
fn holds_more(rom: &[u8], declared: usize) -> bool {
    let (head, rest) = rom.split_at(declared.min(rom.len()));
    let fill = |byte: u8| rest.iter().all(|&b| b == byte);
    rom.len() > declared
        && rom.len().is_power_of_two()
        && rom.len() <= MAX_ROM
        && !fill(0xFF)
        && !fill(0x00)
        && !rest.chunks(declared).all(|copy| copy == head)
}

/// A game's ROM, read. A clone shares it.
#[derive(Clone)]
pub struct Cartridge {
    rom: Arc<[u8]>,
    identity: u64,
    title: String,
    color: ColorSupport,
    ram_size: usize,
}

impl Cartridge {
    /// Reads a ROM file. One longer than its header says is cut to size, unless the rest is
    /// more of the chip.
    pub fn new(rom: Vec<u8>) -> Result<Self, CartridgeError> {
        if rom.len() < HEADER_END {
            return Err(CartridgeError::TooShort(rom.len()));
        }
        let mut rom = rom;
        let mmm01 = menu_first(&mut rom);
        let computed = header_checksum(&rom);
        if rom[HEADER_CHECKSUM] != computed {
            return Err(CartridgeError::HeaderChecksum {
                stored: rom[HEADER_CHECKSUM],
                computed,
            });
        }
        let declared = match rom[ROM_SIZE] {
            code @ 0..=8 => 0x8000 << code,
            code => return Err(CartridgeError::UnknownRomSize(code)),
        };
        if rom.len() < declared && !mmm01 {
            return Err(CartridgeError::Truncated {
                declared,
                actual: rom.len(),
            });
        }
        // A larger file holds the chip itself where the header understates it, as a test
        // cartridge's can (gbmicrotest mbc1_rom_banks): one of a power-of-two size no MBC
        // outgrows, past the declared ROM with more than padding or copies of it. Anything else
        // past the declared size is dropped.
        // An MMM01's header describes its menu, not the chip, so the whole file is kept.
        if !mmm01 && !holds_more(&rom, declared) {
            rom.truncate(declared);
        }
        let identity = crate::state::fingerprint(&rom);
        // TAMA5's 32 bytes have no RAM size code: whatever the header holds is passed over.
        let ram_size = match ram_size(rom[RAM_SIZE]) {
            Some(size) => size,
            None if rom[KIND] == 0xFD => 0,
            None => return Err(CartridgeError::UnknownRamSize(rom[RAM_SIZE])),
        };
        let color = match rom[COLOR_FLAG] {
            0xC0 => ColorSupport::Required,
            flag if flag & 0x80 != 0 => ColorSupport::Enhanced,
            _ => ColorSupport::Monochrome,
        };
        let title_end = if color == ColorSupport::Monochrome {
            COLOR_FLAG + 1
        } else {
            COLOR_FLAG
        };
        let title = rom[TITLE..title_end]
            .iter()
            .take_while(|&&b| b != 0)
            .map(|&b| {
                if b.is_ascii_graphic() || b == b' ' {
                    b as char
                } else {
                    '?'
                }
            })
            .collect::<String>()
            .trim_end()
            .to_owned();
        Ok(Self {
            identity,
            rom: rom.into(),
            title,
            color,
            ram_size,
        })
    }

    /// The header's title, `?` for what is not ASCII.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// What the header says of the Game Boy Color.
    pub fn color(&self) -> ColorSupport {
        self.color
    }

    /// The header's cartridge type, at 0147.
    pub fn kind(&self) -> u8 {
        self.rom[KIND]
    }

    /// The header's checksum, at 014D.
    pub fn header_checksum(&self) -> u8 {
        self.rom[HEADER_CHECKSUM]
    }

    /// What a CGB's boot ROM leaves in B for a cartridge without CGB support: the sum of the
    /// title's sixteen bytes under Nintendo's licensee code, else 0 (Pan Docs, "Power-Up
    /// Sequence").
    pub fn title_sum(&self) -> u8 {
        let nintendo = match self.rom[OLD_LICENSEE] {
            0x01 => true,
            0x33 => self.rom[NEW_LICENSEE..NEW_LICENSEE + 2] == *b"01",
            _ => false,
        };
        if !nintendo {
            return 0;
        }
        self.rom[TITLE..TITLE + 16]
            .iter()
            .fold(0, |sum: u8, byte| sum.wrapping_add(*byte))
    }

    /// The ROM, held together with this cartridge.
    pub(crate) fn shared_rom(&self) -> Arc<[u8]> {
        self.rom.clone()
    }

    /// The ROM.
    pub fn rom(&self) -> &[u8] {
        &self.rom
    }

    /// Tells a state's game: a hash of the whole ROM, which a patched game keeping the header
    /// does not share.
    pub(crate) fn identity(&self) -> u64 {
        self.identity
    }

    /// The bytes of RAM the header gives the cartridge.
    pub fn ram_size(&self) -> usize {
        self.ram_size
    }

    /// Whether the header marks support for the Super Game Boy.
    pub fn supports_sgb(&self) -> bool {
        crate::sgb::supported(&self.rom)
    }

    /// Whether a battery keeps the cartridge RAM (Pan Docs, "The Cartridge Header", 0147).
    pub fn has_battery(&self) -> bool {
        has_battery(self.kind())
    }
}

pub(crate) fn has_battery(kind: u8) -> bool {
    matches!(kind, 0x03 | 0x0D | 0x06 | 0x09 | 0x0F | 0x10 | 0x13 | 0x1B | 0x1E | 0x22 | 0xFC | 0xFD | 0xFE | 0xFF)
}

pub(crate) fn ram_size(code: u8) -> Option<usize> {
    match code {
        0 | 1 => Some(0),
        2 => Some(0x2000),
        3 => Some(0x8000),
        4 => Some(0x20000),
        5 => Some(0x10000),
        _ => None,
    }
}

/// The header's cartridge type and RAM size code, from a ROM's first bytes.
pub(crate) fn header_codes(header: &[u8]) -> Option<(u8, u8)> {
    Some((*header.get(KIND)?, *header.get(RAM_SIZE)?))
}

// The MMM01's cartridge types: alone, with RAM, with RAM and a battery.
pub(crate) fn is_mmm01(kind: u8) -> bool {
    (0x0B..=0x0D).contains(&kind)
}

// Whether `rom` holds an MMM01's menu header at `at`: its type, the Nintendo logo and a
// checksum that adds up.
fn mmm01_header_at(rom: &[u8], at: usize) -> bool {
    rom.get(at..at + HEADER_END).is_some_and(|header| {
        is_mmm01(header[KIND])
            && header[HEADER_CHECKSUM] == header_checksum(header)
            && crate::mbc::is_logo(&header[LOGO..TITLE])
    })
}

// Whether `rom` is an MMM01 collection, as a whole number of 32 KiB parts no larger than the
// mapper reaches, with its menu header in the last part (the chip's order) or the first.
fn mmm01_menu(rom: &[u8]) -> Option<usize> {
    let len = rom.len();
    if len < 0x10000 || len % 0x8000 != 0 || len > MAX_ROM {
        return None;
    }
    [len - 0x8000, 0].into_iter().find(|&at| mmm01_header_at(rom, at))
}

/// The header that describes a ROM whose file starts with `rom`: an MMM01 collection's menu
/// header, which sits in its last 32 KiB (Pan Docs, "MMM01"), or the one at the start.
pub(crate) fn header_of(rom: &[u8]) -> &[u8] {
    match mmm01_menu(rom) {
        Some(at) => &rom[at..],
        None => rom,
    }
}

/// An MMM01 starts with its last 32 KiB, its menu, in both halves of the ROM's address space:
/// the ROM is kept with that part first, so the header reads where every other cartridge's
/// does. The menu is moved there from the end of a dump in the chip's order; some dumps already
/// put it first. Whether the ROM is an MMM01.
fn menu_first(rom: &mut [u8]) -> bool {
    match mmm01_menu(rom) {
        Some(0) => true,
        Some(at) => {
            rom.rotate_left(at);
            true
        }
        None => false,
    }
}

fn header_checksum(rom: &[u8]) -> u8 {
    rom[TITLE..HEADER_CHECKSUM]
        .iter()
        .fold(0u8, |sum, &b| sum.wrapping_sub(b).wrapping_sub(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rom(title: &[u8], color: u8, rom_code: u8, ram_code: u8) -> Vec<u8> {
        let mut rom = vec![0; 0x8000 << rom_code];
        rom[TITLE..TITLE + title.len()].copy_from_slice(title);
        rom[COLOR_FLAG] = color;
        rom[KIND] = 0x03;
        rom[ROM_SIZE] = rom_code;
        rom[RAM_SIZE] = ram_code;
        rom[HEADER_CHECKSUM] = header_checksum(&rom);
        rom
    }

    #[test]
    fn reads_a_monochrome_header() {
        let cart = Cartridge::new(rom(b"INTACT TEST", 0x00, 1, 3)).unwrap();
        assert_eq!(cart.title(), "INTACT TEST");
        assert_eq!(cart.color(), ColorSupport::Monochrome);
        assert_eq!(cart.kind(), 0x03);
        assert_eq!(cart.ram_size(), 0x8000);
        assert_eq!(cart.rom().len(), 0x10000);
    }

    #[test]
    fn color_flag_shortens_the_title() {
        let cart = Cartridge::new(rom(b"FIFTEEN CHARS!!X", 0xC0, 0, 0)).unwrap();
        assert_eq!(cart.color(), ColorSupport::Required);
        assert_eq!(cart.title(), "FIFTEEN CHARS!!");
        let cart = Cartridge::new(rom(b"ENHANCED", 0x80, 0, 0)).unwrap();
        assert_eq!(cart.color(), ColorSupport::Enhanced);
    }

    #[test]
    fn the_title_s_sum_counts_only_under_nintendo_s_licensee_code() {
        let with_licensee = |old: u8, new: &[u8; 2]| {
            let mut bytes = rom(b"AB", 0, 0, 0);
            bytes[OLD_LICENSEE] = old;
            bytes[NEW_LICENSEE..NEW_LICENSEE + 2].copy_from_slice(new);
            bytes[HEADER_CHECKSUM] = header_checksum(&bytes);
            Cartridge::new(bytes).unwrap().title_sum()
        };
        assert_eq!(with_licensee(0x00, b"01"), 0);
        assert_eq!(with_licensee(0x01, b"00"), b'A' + b'B');
        assert_eq!(with_licensee(0x33, b"01"), b'A' + b'B');
        assert_eq!(with_licensee(0x33, b"02"), 0);
    }

    #[test]
    fn battery_comes_from_the_cartridge_type() {
        let mut bytes = rom(b"BATTERY", 0, 0, 2);
        assert!(Cartridge::new(bytes.clone()).unwrap().has_battery());
        bytes[KIND] = 0x02;
        bytes[HEADER_CHECKSUM] = header_checksum(&bytes);
        assert!(!Cartridge::new(bytes).unwrap().has_battery());
    }

    #[test]
    fn rejects_a_corrupt_header() {
        let mut bytes = rom(b"BROKEN", 0, 0, 0);
        bytes[TITLE] ^= 0xFF;
        assert!(matches!(
            Cartridge::new(bytes),
            Err(CartridgeError::HeaderChecksum { .. })
        ));
    }

    #[test]
    fn accepts_an_overdump() {
        let mut bytes = rom(b"OVERDUMP", 0, 0, 0);
        let declared = Cartridge::new(bytes.clone()).unwrap();
        bytes.resize(0x10000, 0xFF);
        let padded = Cartridge::new(bytes.clone()).unwrap();
        assert_eq!(padded.rom().len(), 0x8000);
        assert_eq!(padded.identity(), declared.identity());
        bytes.copy_within(..0x8000, 0x8000);
        assert_eq!(Cartridge::new(bytes).unwrap().rom().len(), 0x8000);
    }

    #[test]
    fn keeps_a_rom_the_header_understates() {
        let mut bytes = rom(b"UNDERSTATED", 0, 0, 0);
        bytes.resize(0x10000, 0xFF);
        bytes[0x8000] = 2;
        let whole = Cartridge::new(bytes.clone()).unwrap();
        assert_eq!(whole.rom().len(), 0x10000);
        bytes.push(0);
        assert_eq!(Cartridge::new(bytes).unwrap().rom().len(), 0x8000);
    }

    #[test]
    fn rejects_a_truncated_file() {
        let mut bytes = rom(b"SHORT", 0, 1, 0);
        bytes.truncate(0x8000);
        assert_eq!(
            Cartridge::new(bytes).err(),
            Some(CartridgeError::Truncated {
                declared: 0x10000,
                actual: 0x8000
            })
        );
        assert_eq!(
            Cartridge::new(vec![0; 0x100]).err(),
            Some(CartridgeError::TooShort(0x100))
        );
    }
}
