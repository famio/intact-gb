//! Cheat codes: what a Game Genie and a GameShark do to a game (Pan Docs, "Game Genie/Shark
//! Cheats").

use std::sync::Arc;

use crate::mbc::Mbc;

/// The device a code is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Format {
    /// It changes what the game reads from ROM.
    GameGenie,
    /// It writes to RAM.
    GameShark,
}

/// A cheat code, for [`crate::GameBoy::set_cheats`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
#[allow(missing_docs)]
pub enum Code {
    /// Answers `value` for reads of `address` in ROM, when the ROM holds `compare` there.
    Genie {
        address: u16,
        value: u8,
        compare: Option<u8>,
    },
    /// Writes `value` to `address` in RAM or high RAM every frame.
    Shark { bank: Bank, address: u16, value: u8 },
}

/// The bank a GameShark code writes to, by the code's first byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bank {
    /// The cartridge RAM bank for A000-BFFF; D000-DFFF stays as SVBK has it.
    Cartridge(u8),
    /// The work RAM bank for D000-DFFF on a Game Boy Color; A000-BFFF reads bank 0.
    Work(u8),
}

impl Code {
    /// Reads one line: `ABC-DEF-GHI` or `ABC-DEF` for a Game Genie, `ttvvllhh` for a
    /// GameShark. Case and the spaces around it do not matter.
    pub fn parse(line: &str) -> Option<Self> {
        let line = line.trim();
        let dashed = line.contains('-');
        let digits: Vec<u8> = line
            .chars()
            .filter(|&c| c != '-')
            .map(|c| c.to_digit(16).map(|d| d as u8))
            .collect::<Option<_>>()?;
        if dashed && !matches!(line.len(), 7 | 11) {
            return None;
        }
        if dashed && line.char_indices().any(|(i, c)| (c == '-') != (i % 4 == 3)) {
            return None;
        }
        let byte = |at: usize| digits[at] << 4 | digits[at + 1];
        match digits.len() {
            6 | 9 => {
                let [a, b, c, d, e, f] = [0, 1, 2, 3, 4, 5].map(|i| digits[i] as u16);
                let address = (f << 12 | c << 8 | d << 4 | e) ^ 0xF000;
                if address > 0x7FFF {
                    return None;
                }
                let compare = (digits.len() == 9)
                    .then(|| (digits[6] << 4 | digits[8]).rotate_right(2) ^ 0xBA);
                Some(Self::Genie {
                    address,
                    value: (a << 4 | b) as u8,
                    compare,
                })
            }
            8 if !dashed => {
                let bank = match byte(0) {
                    t @ (0x00..=0x0F | 0x80..=0x8F) => Bank::Cartridge(t & 0x0F),
                    t @ 0x90..=0x97 => Bank::Work((t & 7).max(1)),
                    _ => return None,
                };
                let address = u16::from_le_bytes([byte(4), byte(6)]);
                matches!(address, 0xA000..=0xDFFF | 0xFF80..=0xFFFE).then_some(Self::Shark {
                    bank,
                    address,
                    value: byte(2),
                })
            }
            _ => None,
        }
    }

    /// The device it is for.
    pub fn format(&self) -> Format {
        match self {
            Self::Genie { .. } => Format::GameGenie,
            Self::Shark { .. } => Format::GameShark,
        }
    }
}

/// The ROM as the Game Genie codes among `codes` show it, or `None` without any.
pub(crate) fn patched_rom(mbc: &Mbc, codes: &[Code]) -> Option<Arc<[u8]>> {
    let original = mbc.cartridge().rom();
    let mut rom: Option<Vec<u8>> = None;
    for &code in codes {
        let Code::Genie {
            address,
            value,
            compare,
        } = code
        else {
            continue;
        };
        let rom = rom.get_or_insert_with(|| original.to_vec());
        for bank in mbc.banks_at(address) {
            let at = bank * 0x4000 + (address as usize & 0x3FFF);
            if compare.is_none_or(|old| original.get(at) == Some(&old)) {
                if let Some(byte) = rom.get_mut(at) {
                    *byte = value;
                }
            }
        }
    }
    rom.map(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_genie_code_reads_with_or_without_its_compare() {
        assert_eq!(
            Code::parse("3e6-12f"),
            Some(Code::Genie {
                address: 0x0612,
                value: 0x3E,
                compare: None
            })
        );
        // GI is 0x49: rotated right by two 0x52, then ^ 0xBA.
        assert_eq!(
            Code::parse(" 00A-17B-4C9 "),
            Some(Code::Genie {
                address: 0x4A17,
                value: 0x00,
                compare: Some(0xE8)
            })
        );
        assert_eq!(Code::parse("00A17B4C9"), Code::parse("00A-17B-4C9"));
    }

    #[test]
    fn a_genie_code_stays_in_rom() {
        // F is 7: the address would be 0x8000 and up.
        assert_eq!(Code::parse("00A-177-4C9"), None);
        assert_eq!(Code::parse("00A-17B-4C"), None);
        assert_eq!(Code::parse("00A1-7B-4C9"), None);
        assert_eq!(Code::parse("00A-17G-4C9"), None);
    }

    #[test]
    fn a_shark_code_puts_its_address_low_byte_first() {
        assert_eq!(
            Code::parse("010238CD"),
            Some(Code::Shark {
                bank: Bank::Cartridge(1),
                address: 0xCD38,
                value: 0x02
            })
        );
        assert_eq!(
            Code::parse("91ff05d0"),
            Some(Code::Shark {
                bank: Bank::Work(1),
                address: 0xD005,
                value: 0xFF
            })
        );
        assert_eq!(
            Code::parse("900105D0").map(|c| c.format()),
            Some(Format::GameShark)
        );
    }

    #[test]
    fn a_shark_code_writes_only_ram() {
        assert_eq!(Code::parse("01020080"), None);
        assert_eq!(Code::parse("010200FF"), None);
        assert_eq!(Code::parse("010280FF").map(|c| c.format()), Some(Format::GameShark));
        assert_eq!(Code::parse("A10238CD"), None);
        assert_eq!(Code::parse("0102-38CD"), None);
        assert_eq!(Code::parse(""), None);
    }
}
