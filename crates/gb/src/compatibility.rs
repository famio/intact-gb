//! The palettes a Game Boy Color's boot ROM colours a Game Boy game with, chosen from the
//! cartridge's header as Pan Docs ("Power Up Sequence", "Compatibility palettes") describes, or
//! by the button held during its logo. The colours are The Cutting Room Floor's tables
//! ("Notes:Game Boy Color Bootstrap ROM"), written there as 24-bit RGB that each RGB555 value
//! is widened to.

use crate::{Cartridge, Colors};

/// BG palette 0, then OBJ palettes 0 and 1, each lightest first, as RGB555.
pub(crate) type CompatibilityPalettes = [[u16; 4]; 3];

type Rgb = [[u32; 4]; 3];

const fn rgb555(rgb: u32) -> u16 {
    let [_, r, g, b] = rgb.to_be_bytes();
    (r >> 3) as u16 | ((g >> 3) as u16) << 5 | ((b >> 3) as u16) << 10
}

const fn palettes(rgb: Rgb) -> CompatibilityPalettes {
    let mut out = [[0; 4]; 3];
    let mut p = 0;
    while p < 3 {
        let mut c = 0;
        while c < 4 {
            out[p][c] = rgb555(rgb[p][c]);
            c += 1;
        }
        p += 1;
    }
    out
}

/// What a game the boot ROM has no palettes for gets, and a game not under Nintendo's licensee
/// code: TCRF's dummy entry, as dmg-acid2's CGB reference image shows it.
pub(crate) const DEFAULT: CompatibilityPalettes = palettes([
    [0xFFFFFF, 0x7BFF31, 0x0063C5, 0x000000],
    [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
    [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
]);

// Each set of palettes, and the title sums that pick it. A sum the boot ROM finds more than once
// in its table goes with the title's fourth letter (Pan Docs); `None` is a sum it finds once.
const ASSIGNED: &[(&[(u8, Option<u8>)], Rgb)] = &[
    (
        &[(0xB3, Some(b'U'))],
        [
            [0xFFFFFF, 0xADAD84, 0x42737B, 0x000000],
            [0xFFFFFF, 0xFF7300, 0x944200, 0x000000],
            [0xFFFFFF, 0xFF7300, 0x944200, 0x000000],
        ],
    ),
    (
        &[(0x59, None), (0xC6, Some(b'A'))],
        [
            [0xFFFFFF, 0xADAD84, 0x42737B, 0x000000],
            [0xFFFFFF, 0xFF7300, 0x944200, 0x000000],
            [0xFFFFFF, 0x5ABDFF, 0xFF0000, 0x0000FF],
        ],
    ),
    (
        &[(0x8C, None)],
        [
            [0xFFFF9C, 0x94B5FF, 0x639473, 0x003A3A],
            [0xFFFF9C, 0x94B5FF, 0x639473, 0x003A3A],
            [0xFFFF9C, 0x94B5FF, 0x639473, 0x003A3A],
        ],
    ),
    (
        &[(0x86, None), (0xA8, None)],
        [
            [0xFFFF9C, 0x94B5FF, 0x639473, 0x003A3A],
            [0xFFC542, 0xFFD600, 0x943A00, 0x4A0000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
        ],
    ),
    (
        &[(0xBF, Some(b'C')), (0xCE, None), (0xD1, None), (0xF0, None)],
        [
            [0x6BFF00, 0xFFFFFF, 0xFF524A, 0x000000],
            [0xFFFFFF, 0xFFFFFF, 0x63A5FF, 0x0000FF],
            [0xFFFFFF, 0xFFAD63, 0x843100, 0x000000],
        ],
    ),
    (
        &[(0x36, None)],
        [
            [0x52DE00, 0xFF8400, 0xFFFF00, 0xFFFFFF],
            [0xFFFFFF, 0xFFFFFF, 0x63A5FF, 0x0000FF],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
        ],
    ),
    (
        &[(0x34, None), (0x66, Some(b'E')), (0xF4, Some(b' '))],
        [
            [0xFFFFFF, 0x7BFF00, 0xB57300, 0x000000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
        ],
    ),
    (
        &[(0x3D, None), (0x6A, Some(b'I'))],
        [
            [0xFFFFFF, 0x52FF00, 0xFF4200, 0x000000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
        ],
    ),
    (
        &[(0x95, None), (0xB3, Some(b'R'))],
        [
            [0xFFFFFF, 0x52FF00, 0xFF4200, 0x000000],
            [0xFFFFFF, 0x52FF00, 0xFF4200, 0x000000],
            [0xFFFFFF, 0x5ABDFF, 0xFF0000, 0x0000FF],
        ],
    ),
    (
        &[(0x71, None), (0xFF, None)],
        [
            [0xFFFFFF, 0xFF9C00, 0xFF0000, 0x000000],
            [0xFFFFFF, 0xFF9C00, 0xFF0000, 0x000000],
            [0xFFFFFF, 0xFF9C00, 0xFF0000, 0x000000],
        ],
    ),
    (
        &[(0x19, None)],
        [
            [0xFFFFFF, 0xFF9C00, 0xFF0000, 0x000000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
        ],
    ),
    (
        &[(0x3E, None), (0xE0, None)],
        [
            [0xFFFFFF, 0xFF9C00, 0xFF0000, 0x000000],
            [0xFFFFFF, 0xFF9C00, 0xFF0000, 0x000000],
            [0xFFFFFF, 0x5ABDFF, 0xFF0000, 0x0000FF],
        ],
    ),
    (
        &[(0x15, None), (0xDB, None)],
        [
            [0xFFFFFF, 0xFFFF00, 0xFF0000, 0x000000],
            [0xFFFFFF, 0xFFFF00, 0xFF0000, 0x000000],
            [0xFFFFFF, 0xFFFF00, 0xFF0000, 0x000000],
        ],
    ),
    (
        &[(0x0D, Some(b'R')), (0x69, None), (0xF2, None)],
        [
            [0xFFFFFF, 0xFFFF00, 0xFF0000, 0x000000],
            [0xFFFFFF, 0xFFFF00, 0xFF0000, 0x000000],
            [0xFFFFFF, 0x5ABDFF, 0xFF0000, 0x0000FF],
        ],
    ),
    (
        &[(0x88, None)],
        [
            [0xA59CFF, 0xFFFF00, 0x006300, 0x000000],
            [0xA59CFF, 0xFFFF00, 0x006300, 0x000000],
            [0xA59CFF, 0xFFFF00, 0x006300, 0x000000],
        ],
    ),
    (
        &[(0x1D, None)],
        [
            [0xA59CFF, 0xFFFF00, 0x006300, 0x000000],
            [0xFF6352, 0xD60000, 0x630000, 0x000000],
            [0xFF6352, 0xD60000, 0x630000, 0x000000],
        ],
    ),
    (
        &[
            (0x27, Some(b'B')),
            (0x49, None),
            (0x5C, None),
            (0xB3, Some(b'B')),
        ],
        [
            [0xA59CFF, 0xFFFF00, 0x006300, 0x000000],
            [0xFF6352, 0xD60000, 0x630000, 0x000000],
            [0x0000FF, 0xFFFFFF, 0xFFFF7B, 0x0084FF],
        ],
    ),
    (
        &[(0xC9, None)],
        [
            [0xFFFFCE, 0x63EFEF, 0x9C8431, 0x5A5A5A],
            [0xFFFFFF, 0xFF7300, 0x944200, 0x000000],
            [0xFFFFFF, 0x63A5FF, 0x0000FF, 0x000000],
        ],
    ),
    (
        &[(0x46, Some(b'E'))],
        [
            [0xB5B5FF, 0xFFFF94, 0xAD5A42, 0x000000],
            [0x000000, 0xFFFFFF, 0xFF8484, 0x943A3A],
            [0x000000, 0xFFFFFF, 0xFF8484, 0x943A3A],
        ],
    ),
    (
        &[(0x61, Some(b'E'))],
        [
            [0xFFFFFF, 0x63A5FF, 0x0000FF, 0x000000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
            [0xFFFFFF, 0x63A5FF, 0x0000FF, 0x000000],
        ],
    ),
    (
        &[(0x3C, None)],
        [
            [0xFFFFFF, 0x63A5FF, 0x0000FF, 0x000000],
            [0xFFFFFF, 0x63A5FF, 0x0000FF, 0x000000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
        ],
    ),
    (
        &[(0x4E, None)],
        [
            [0xFFFFFF, 0x63A5FF, 0x0000FF, 0x000000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
            [0xFFFFFF, 0xFFFF7B, 0x0084FF, 0xFF0000],
        ],
    ),
    (
        &[(0x9C, None)],
        [
            [0xFFFFFF, 0x8C8CDE, 0x52528C, 0x000000],
            [0xFFFFFF, 0x8C8CDE, 0x52528C, 0x000000],
            [0xFFC542, 0xFFD600, 0x943A00, 0x4A0000],
        ],
    ),
    (
        &[(0x0D, Some(b'E'))],
        [
            [0xFFFFFF, 0x8C8CDE, 0x52528C, 0x000000],
            [0xFFC542, 0xFFD600, 0x943A00, 0x4A0000],
            [0xFFC542, 0xFFD600, 0x943A00, 0x4A0000],
        ],
    ),
    (
        &[(0x18, Some(b'K')), (0x6A, Some(b'K')), (0x6B, None)],
        [
            [0xFFFFFF, 0x8C8CDE, 0x52528C, 0x000000],
            [0xFFC542, 0xFFD600, 0x943A00, 0x4A0000],
            [0xFFFFFF, 0x5ABDFF, 0xFF0000, 0x0000FF],
        ],
    ),
    (
        &[(0xD3, Some(b'R'))],
        [
            [0xFFFFFF, 0x8C8CDE, 0x52528C, 0x000000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
            [0xFFFFFF, 0x8C8CDE, 0x52528C, 0x000000],
        ],
    ),
    (
        &[(0xBF, Some(b' '))],
        [
            [0xFFFFFF, 0x8C8CDE, 0x52528C, 0x000000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
        ],
    ),
    (
        &[(0x9D, None)],
        [
            [0xFFFFFF, 0x8C8CDE, 0x52528C, 0x000000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
            [0xFFFFFF, 0xFFAD63, 0x843100, 0x000000],
        ],
    ),
    (
        &[
            (0x28, Some(b'F')),
            (0x4B, None),
            (0x90, None),
            (0x9A, None),
            (0xBD, None),
        ],
        [
            [0xFFFFFF, 0x7BFF31, 0x008400, 0x000000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
        ],
    ),
    (
        &[
            (0x17, None),
            (0x27, Some(b'N')),
            (0x61, Some(b'A')),
            (0x8B, None),
        ],
        [
            [0xFFFFFF, 0x7BFF31, 0x008400, 0x000000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
            [0xFFFFFF, 0x63A5FF, 0x0000FF, 0x000000],
        ],
    ),
    (
        &[(0x39, None), (0x43, None), (0x97, None)],
        [
            [0xFFFFFF, 0xFFAD63, 0x843100, 0x000000],
            [0xFFFFFF, 0x63A5FF, 0x0000FF, 0x000000],
            [0xFFFFFF, 0x63A5FF, 0x0000FF, 0x000000],
        ],
    ),
    (
        &[
            (0x01, None),
            (0x10, None),
            (0x29, None),
            (0x52, None),
            (0x5D, None),
            (0x68, None),
            (0x6D, None),
            (0xF6, None),
        ],
        [
            [0xFFFFFF, 0xFFAD63, 0x843100, 0x000000],
            [0xFFFFFF, 0x63A5FF, 0x0000FF, 0x000000],
            [0xFFFFFF, 0x7BFF31, 0x008400, 0x000000],
        ],
    ),
    (
        &[(0x14, None)],
        [
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
            [0xFFFFFF, 0x7BFF31, 0x008400, 0x000000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
        ],
    ),
    (
        &[(0x70, None)],
        [
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
            [0xFFFFFF, 0x00FF00, 0x318400, 0x004A00],
            [0xFFFFFF, 0x63A5FF, 0x0000FF, 0x000000],
        ],
    ),
    (
        &[
            (0x0C, None),
            (0x16, None),
            (0x35, None),
            (0x67, None),
            (0x75, None),
            (0x92, None),
            (0x99, None),
            (0xB7, None),
        ],
        [
            [0xFFFFFF, 0xFFAD63, 0x843100, 0x000000],
            [0xFFFFFF, 0xFFAD63, 0x843100, 0x000000],
            [0xFFFFFF, 0xFFAD63, 0x843100, 0x000000],
        ],
    ),
    (
        &[(0xA5, Some(b'R'))],
        [
            [0xFFFFFF, 0xFFAD63, 0x843100, 0x000000],
            [0xFFFFFF, 0x7BFF31, 0x008400, 0x000000],
            [0xFFFFFF, 0x7BFF31, 0x008400, 0x000000],
        ],
    ),
    (
        &[(0xA2, None), (0xF7, None)],
        [
            [0xFFFFFF, 0xFFAD63, 0x843100, 0x000000],
            [0xFFFFFF, 0x7BFF31, 0x008400, 0x000000],
            [0xFFFFFF, 0x63A5FF, 0x0000FF, 0x000000],
        ],
    ),
    (
        &[(0x28, Some(b'A')), (0xA5, Some(b'A')), (0xE8, None)],
        [
            [0x000000, 0x008484, 0xFFDE00, 0xFFFFFF],
            [0x000000, 0x008484, 0xFFDE00, 0xFFFFFF],
            [0x000000, 0x008484, 0xFFDE00, 0xFFFFFF],
        ],
    ),
    (
        &[(0x46, Some(b'R'))],
        [
            [0xFFFFFF, 0x63A5FF, 0x0000FF, 0x000000],
            [0xFFFF00, 0xFF0000, 0x630000, 0x000000],
            [0xFFFFFF, 0x7BFF31, 0x008400, 0x000000],
        ],
    ),
    (
        &[(0xD3, Some(b'I'))],
        [
            [0xFFFFFF, 0xADAD84, 0x42737B, 0x000000],
            [0xFFFFFF, 0xFFAD63, 0x843100, 0x000000],
            [0xFFFFFF, 0x63A5FF, 0x0000FF, 0x000000],
        ],
    ),
    (
        &[(0x58, None)],
        [
            [0xFFFFFF, 0xA5A5A5, 0x525252, 0x000000],
            [0xFFFFFF, 0xA5A5A5, 0x525252, 0x000000],
            [0xFFFFFF, 0xA5A5A5, 0x525252, 0x000000],
        ],
    ),
    (
        &[(0x6F, None)],
        [
            [0xFFFFFF, 0xFFCE00, 0x9C6300, 0x000000],
            [0xFFFFFF, 0xFFCE00, 0x9C6300, 0x000000],
            [0xFFFFFF, 0xFFCE00, 0x9C6300, 0x000000],
        ],
    ),
    (
        &[(0xAA, None)],
        [
            [0xFFFFFF, 0x7BFF31, 0x0063C5, 0x000000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
            [0xFFFFFF, 0x7BFF31, 0x0063C5, 0x000000],
        ],
    ),
    (
        &[
            (0x00, None),
            (0x18, Some(b'I')),
            (0x3F, None),
            (0x66, Some(b'L')),
            (0xC6, Some(b' ')),
        ],
        [
            [0xFFFFFF, 0x7BFF31, 0x0063C5, 0x000000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
        ],
    ),
    (
        &[(0xF4, Some(b'-'))],
        [
            [0xFFFFFF, 0x7BFF31, 0x0063C5, 0x000000],
            [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
            [0xFFFFFF, 0x63A5FF, 0x0000FF, 0x000000],
        ],
    ),
];

/// The colors the boot ROM picks for `cartridge`, holding no button.
pub fn assigned(cartridge: &Cartridge) -> Colors {
    Colors::from_rgb555(palettes_of(cartridge))
}

pub(crate) fn palettes_of(cartridge: &Cartridge) -> CompatibilityPalettes {
    // Zero when the licensee is not Nintendo, which is the dummy entry's sum.
    let sum = cartridge.title_sum();
    let fourth = cartridge.rom()[0x137];
    let mut letters = ASSIGNED
        .iter()
        .flat_map(|(keys, rgb)| keys.iter().map(move |key| (key, rgb)))
        .filter(|((s, _), _)| *s == sum)
        .peekable();
    let found = match letters.peek() {
        Some(((_, None), rgb)) => Some(*rgb),
        _ => letters
            .find(|((_, letter), _)| *letter == Some(fourth))
            .map(|(_, rgb)| rgb),
    };
    found.map_or(DEFAULT, |rgb| palettes(*rgb))
}

/// A direction and button held during the boot ROM's logo, which picks one of twelve sets of
/// palettes over the one the game would get.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Held {
    Up,
    UpA,
    UpB,
    Left,
    LeftA,
    LeftB,
    Down,
    DownA,
    DownB,
    Right,
    RightA,
    RightB,
}

impl Held {
    /// Every one of them.
    pub const ALL: [Self; 12] = [
        Self::Up,
        Self::UpA,
        Self::UpB,
        Self::Left,
        Self::LeftA,
        Self::LeftB,
        Self::Down,
        Self::DownA,
        Self::DownB,
        Self::Right,
        Self::RightA,
        Self::RightB,
    ];

    /// The colors it picks.
    pub fn colors(self) -> Colors {
        Colors::from_rgb555(self.palettes())
    }

    pub(crate) fn palettes(self) -> CompatibilityPalettes {
        palettes(match self {
            Self::Up => [
                [0xFFFFFF, 0xFFAD63, 0x843100, 0x000000],
                [0xFFFFFF, 0xFFAD63, 0x843100, 0x000000],
                [0xFFFFFF, 0xFFAD63, 0x843100, 0x000000],
            ],
            Self::UpA => [
                [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
                [0xFFFFFF, 0x7BFF31, 0x008400, 0x000000],
                [0xFFFFFF, 0x63A5FF, 0x0000FF, 0x000000],
            ],
            Self::UpB => [
                [0xFFE6C5, 0xCE9C84, 0x846B29, 0x5A3108],
                [0xFFFFFF, 0xFFAD63, 0x843100, 0x000000],
                [0xFFFFFF, 0xFFAD63, 0x843100, 0x000000],
            ],
            Self::Left => [
                [0xFFFFFF, 0x63A5FF, 0x0000FF, 0x000000],
                [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
                [0xFFFFFF, 0x7BFF31, 0x008400, 0x000000],
            ],
            Self::LeftA => [
                [0xFFFFFF, 0x8C8CDE, 0x52528C, 0x000000],
                [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
                [0xFFFFFF, 0xFFAD63, 0x843100, 0x000000],
            ],
            Self::LeftB => [
                [0xFFFFFF, 0xA5A5A5, 0x525252, 0x000000],
                [0xFFFFFF, 0xA5A5A5, 0x525252, 0x000000],
                [0xFFFFFF, 0xA5A5A5, 0x525252, 0x000000],
            ],
            Self::Down => [
                [0xFFFFA5, 0xFF9494, 0x9494FF, 0x000000],
                [0xFFFFA5, 0xFF9494, 0x9494FF, 0x000000],
                [0xFFFFA5, 0xFF9494, 0x9494FF, 0x000000],
            ],
            Self::DownA => [
                [0xFFFFFF, 0xFFFF00, 0xFF0000, 0x000000],
                [0xFFFFFF, 0xFFFF00, 0xFF0000, 0x000000],
                [0xFFFFFF, 0xFFFF00, 0xFF0000, 0x000000],
            ],
            Self::DownB => [
                [0xFFFFFF, 0xFFFF00, 0x7B4A00, 0x000000],
                [0xFFFFFF, 0x63A5FF, 0x0000FF, 0x000000],
                [0xFFFFFF, 0x7BFF31, 0x008400, 0x000000],
            ],
            Self::Right => [
                [0xFFFFFF, 0x52FF00, 0xFF4200, 0x000000],
                [0xFFFFFF, 0x52FF00, 0xFF4200, 0x000000],
                [0xFFFFFF, 0x52FF00, 0xFF4200, 0x000000],
            ],
            Self::RightA => [
                [0xFFFFFF, 0x7BFF31, 0x0063C5, 0x000000],
                [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
                [0xFFFFFF, 0xFF8484, 0x943A3A, 0x000000],
            ],
            Self::RightB => [
                [0x000000, 0x008484, 0xFFDE00, 0xFFFFFF],
                [0x000000, 0x008484, 0xFFDE00, 0xFFFFFF],
                [0x000000, 0x008484, 0xFFDE00, 0xFFFFFF],
            ],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cartridge(title: &[u8], licensee: (u8, &[u8; 2])) -> Cartridge {
        let mut rom = vec![0; 0x8000];
        rom[0x134..0x134 + title.len()].copy_from_slice(title);
        rom[0x14B] = licensee.0;
        rom[0x144..0x146].copy_from_slice(licensee.1);
        let sum = rom[0x134..0x14D]
            .iter()
            .fold(0u8, |sum, b| sum.wrapping_sub(*b).wrapping_sub(1));
        rom[0x14D] = sum;
        Cartridge::new(rom).unwrap()
    }

    fn nintendo(title: &[u8]) -> Cartridge {
        cartridge(title, (0x01, b"\0\0"))
    }

    #[test]
    fn widens_back_to_the_rgb555_the_boot_rom_writes() {
        // dmg-acid2's CGB reference image.
        assert_eq!(
            DEFAULT,
            [
                [0x7FFF, 0x1BEF, 0x6180, 0x0000],
                [0x7FFF, 0x421F, 0x1CF2, 0x0000],
                [0x7FFF, 0x421F, 0x1CF2, 0x0000],
            ]
        );
    }

    #[test]
    fn a_title_sum_is_in_the_table_once_unless_its_fourth_letter_tells_it() {
        let mut seen = std::collections::HashMap::new();
        let mut plain = 0;
        for (keys, _) in ASSIGNED {
            for &(sum, letter) in *keys {
                plain += letter.is_none() as usize;
                assert!(
                    seen.insert((sum, letter), ()).is_none(),
                    "{sum:#04x} {letter:?}"
                );
            }
        }
        for &(sum, letter) in seen.keys() {
            if letter.is_none() {
                assert_eq!(
                    seen.keys().filter(|(s, _)| *s == sum).count(),
                    1,
                    "{sum:#04x}"
                );
            }
        }
        // Pan Docs: the first 65 of the table's sums stand alone; TCRF: 45 sets.
        assert_eq!(plain, 65);
        assert_eq!(ASSIGNED.len(), 45);
    }

    #[test]
    fn picks_by_the_title_s_sum() {
        let pokemon_red = palettes_of(&nintendo(b"POKEMON RED"));
        assert_eq!(pokemon_red[0], [0x7FFF, 0x421F, 0x1CF2, 0x0000]);
        assert_eq!(pokemon_red[1], [0x7FFF, 0x1BEF, 0x0200, 0x0000]);
        let blue = palettes_of(&nintendo(b"POKEMON BLUE"));
        assert_eq!(blue[0], [0x7FFF, 0x7E8C, 0x7C00, 0x0000]);
        let tetris = palettes_of(&nintendo(b"TETRIS"));
        assert_eq!(tetris, [[0x7FFF, 0x03FF, 0x001F, 0x0000]; 3]);
    }

    #[test]
    fn tells_a_shared_sum_apart_by_the_fourth_letter() {
        // SUPER MARIOLAND and METROID2 both sum to $46.
        let mario = palettes_of(&nintendo(b"SUPER MARIOLAND"));
        let metroid = palettes_of(&nintendo(b"METROID2"));
        assert_eq!(mario[0][0], rgb555(0xB5B5FF));
        assert_eq!(metroid[0], [0x7FFF, 0x7E8C, 0x7C00, 0x0000]);
        // Another title summing to $46 with neither letter gets the default.
        let mut other = *b"METROID2";
        other[3] = b'Q';
        other[4] += 1;
        assert_eq!(nintendo(&other).title_sum(), 0x46);
        assert_eq!(palettes_of(&nintendo(&other)), DEFAULT);
    }

    #[test]
    fn a_title_not_in_the_table_or_not_nintendo_s_gets_the_default() {
        assert_eq!(nintendo(b"A").title_sum(), 0x41);
        assert_eq!(palettes_of(&nintendo(b"A")), DEFAULT);
        assert_eq!(palettes_of(&cartridge(b"TETRIS", (0x08, b"\0\0"))), DEFAULT);
        assert_ne!(palettes_of(&cartridge(b"TETRIS", (0x33, b"01"))), DEFAULT);
        assert_eq!(palettes_of(&cartridge(b"TETRIS", (0x33, b"08"))), DEFAULT);
    }

    #[test]
    fn right_and_a_is_the_default() {
        assert_eq!(Held::RightA.palettes(), DEFAULT);
        assert_eq!(Held::ALL.len(), 12);
    }
}
