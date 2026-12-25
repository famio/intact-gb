//! The Super Game Boy as a game sees it, from Pan Docs ("SGB Functions" and the command pages):
//! the packets a game sends through P1, the colours and screen attributes they set, the data
//! they move through the picture, the border, and the extra joypads. The SNES side is not run;
//! its sound and the commands that hand it code (DATA_SND, DATA_TRN, JUMP, SOUND, SOU_TRN,
//! OBJ_TRN) are taken and ignored.

/// The SNES screen's pixels across, with the border.
pub const BORDER_WIDTH: usize = 256;
/// The SNES screen's rows, with the border.
pub const BORDER_HEIGHT: usize = 224;
/// Where the Game Boy's picture sits inside it.
pub const SCREEN_X: usize = 48;
pub const SCREEN_Y: usize = 40;

const COLUMNS: usize = 20;
const ROWS: usize = 18;
const SYSTEM_PALETTES: usize = 512;
const ATTRIBUTE_FILES: usize = 45;
const ATTRIBUTE_FILE_LEN: usize = 90;
const BORDER_TILES: usize = 256;
const MAP_COLUMNS: usize = 32;
const MAP_ROWS: usize = 28;
// Frames from the end of the one a _TRN command came in to the one whose picture is read: the
// data must stay shown from the next frame through the fifth.
const TRANSFER_FRAMES: u8 = 3;
// Frames after power-on by which the Game Boy's picture shows even if its LCD stayed on.
const SHOWN_BY: u16 = 180;

/// The palette the SGB colours a game in until it is told otherwise (its "1-A").
pub const DEFAULT_PALETTE: [u16; 4] = [
    rgb555(0xF8, 0xE8, 0xC8),
    rgb555(0xD8, 0x90, 0x48),
    rgb555(0xA8, 0x28, 0x20),
    rgb555(0x30, 0x18, 0x50),
];

const fn rgb555(r: u8, g: u8, b: u8) -> u16 {
    (r as u16 >> 3) | (g as u16 >> 3) << 5 | (b as u16 >> 3) << 10
}

/// Whether the cartridge's header lets the SGB take its packets: SGB support marked at $0146
/// and the old licensee code $33 (Pan Docs, "The Cartridge Header").
pub fn supported(rom: &[u8]) -> bool {
    rom.get(0x146) == Some(&0x03) && rom.get(0x14B) == Some(&0x33)
}

pub(crate) struct Sgb {
    // Whether packets are taken: the header allows them and ICON_EN has not stopped them.
    pub listening: bool,
    // P1's select lines as last written, bits 4 and 5.
    lines: u8,
    // A packet coming in: its bits so far, or none between packets.
    bit: Option<u8>,
    packet: [u8; 16],
    // The packets of a command so far, and how many it has.
    command: Vec<u8>,
    // The joypads read: 1, 2 or 4, or 3 for the mode there is no use for, and which is selected,
    // from 0.
    pub players: u8,
    pub player: u8,
    // The four palettes the Game Boy's picture is drawn in, colour 0 shared by all.
    pub palettes: [[u16; 4]; 4],
    // The palette of each of the picture's 20x18 tiles.
    pub attributes: Vec<u8>,
    system_palettes: Vec<u16>,
    attribute_files: Vec<u8>,
    // 0 shows the picture, 1 keeps the last one, 2 shows black, 3 colour 0.
    pub mask: u8,
    // A _TRN command waiting for its picture: the command, its first data byte, and the frames
    // left.
    transfer: Option<[u8; 3]>,
    pub border_tiles: Vec<u8>,
    pub border_map: Vec<u16>,
    // Palettes 4-6, sixteen colours each.
    pub border_palettes: Vec<u16>,
    // Whether the game sent a border.
    pub bordered: bool,
    // Whether the Game Boy's picture shows: not from power-on until the game first turns the LCD
    // off, or SHOWN_BY frames pass, as the SNES's own start-up screen covers what the boot left
    // (the logo, written over by data the game moves through the picture).
    pub shown: bool,
    frames: u16,
    // The Game Boy's picture as the SNES last took it (a value per pixel, palette layer in bits
    // 2-3), so a mask or an LCD turned off keeps it, and it can be coloured again at any time.
    pub picture: Vec<u8>,
}

crate::state::snapshot!(Sgb {
    listening: bool,
    lines: u8,
    bit: Option<u8>,
    packet: [u8; 16],
    command: Vec<u8>,
    players: u8,
    player: u8,
    palettes: [[u16; 4]; 4],
    attributes: Vec<u8>,
    system_palettes: Vec<u16>,
    attribute_files: Vec<u8>,
    mask: u8,
    transfer: Option<[u8; 3]>,
    border_tiles: Vec<u8>,
    border_map: Vec<u16>,
    border_palettes: Vec<u16>,
    bordered: bool,
    shown: bool,
    frames: u16,
    picture: Vec<u8>,
});

impl Default for Sgb {
    fn default() -> Self {
        Self {
            listening: false,
            lines: 0x30,
            bit: None,
            packet: [0; 16],
            command: Vec::new(),
            players: 1,
            player: 0,
            palettes: [DEFAULT_PALETTE; 4],
            attributes: vec![0; COLUMNS * ROWS],
            system_palettes: vec![0; SYSTEM_PALETTES * 4],
            attribute_files: vec![0; ATTRIBUTE_FILES * ATTRIBUTE_FILE_LEN],
            mask: 0,
            transfer: None,
            border_tiles: vec![0; BORDER_TILES * 32],
            border_map: vec![0; MAP_COLUMNS * MAP_ROWS],
            border_palettes: vec![0; 3 * 16],
            bordered: false,
            shown: true,
            frames: 0,
            picture: vec![0; crate::WIDTH * crate::HEIGHT],
        }
    }
}

impl Sgb {
    pub fn new(rom: &[u8]) -> Self {
        Self {
            listening: supported(rom),
            shown: false,
            ..Self::default()
        }
    }

    /// What P1's low nibble reads with neither group selected while several joypads are: the
    /// selected one's number, $F for the first.
    pub fn joypad_id(&self) -> Option<u8> {
        (self.players > 1).then(|| 0x0F - self.player)
    }

    /// Whether a loaded state's joypads and palettes are ones there are. Its tables are
    /// whole: a state's lists are taken at the length they have here.
    pub fn sane(&self) -> bool {
        (1..=4).contains(&self.players)
            && self.player < self.players
            && self.attributes.iter().all(|&palette| palette < 4)
    }

    /// Takes a write of P1's select lines (bits 4 and 5).
    pub fn write_lines(&mut self, value: u8) {
        let lines = value & 0x30;
        let before = std::mem::replace(&mut self.lines, lines);
        // The next joypad is selected as P15 goes high.
        if before & 0x20 == 0 && lines & 0x20 != 0 && self.players > 1 {
            self.player = (self.player + 1) & (self.players - 1);
        }
        if !self.listening || lines == before {
            return;
        }
        if lines == 0 {
            // A reset pulse starts a packet.
            self.bit = Some(0);
            self.packet = [0; 16];
            return;
        }
        // A pulse counts as it begins, from both lines high.
        if before != 0x30 || lines == 0x30 {
            return;
        }
        let Some(bit) = self.bit else {
            return;
        };
        let one = lines == 0x10;
        if bit < 128 {
            if one {
                self.packet[bit as usize / 8] |= 1 << (bit % 8);
            }
            self.bit = Some(bit + 1);
            return;
        }
        // The stop bit, a 0, ends the packet.
        self.bit = None;
        if !one {
            self.take_packet();
        }
    }

    fn take_packet(&mut self) {
        if self.command.is_empty() && self.packet[0] & 7 == 0 {
            return;
        }
        self.command.extend_from_slice(&self.packet);
        let packets = (self.command[0] & 7) as usize;
        if self.command.len() < packets * 16 {
            return;
        }
        let command = std::mem::take(&mut self.command);
        self.run(&command);
    }

    fn run(&mut self, data: &[u8]) {
        let word = |i: usize| u16::from_le_bytes([data[i], data[i + 1]]);
        match data[0] >> 3 {
            code @ 0x00..=0x03 => {
                let [first, second] = [[0, 1], [2, 3], [0, 3], [1, 2]][code as usize];
                self.set_colour_0(word(1));
                for i in 1..4 {
                    self.palettes[first][i] = word(1 + i * 2);
                    self.palettes[second][i] = word(7 + i * 2);
                }
            }
            0x04 => self.attribute_blocks(data),
            0x05 => {
                let count = (data[1] as usize).min(data.len() - 2);
                for &set in &data[2..2 + count] {
                    let (line, palette) = ((set & 0x1F) as usize, set >> 5 & 3);
                    if set & 0x80 != 0 {
                        self.fill(|_, y| y == line, palette);
                    } else {
                        self.fill(|x, _| x == line, palette);
                    }
                }
            }
            0x06 => {
                let (set, at) = (data[1], data[2] as usize);
                let horizontal = set & 0x40 != 0;
                for y in 0..ROWS {
                    for x in 0..COLUMNS {
                        let along = if horizontal { y } else { x };
                        let shift = match along.cmp(&at) {
                            std::cmp::Ordering::Less => 2,
                            std::cmp::Ordering::Equal => 4,
                            std::cmp::Ordering::Greater => 0,
                        };
                        self.attributes[y * COLUMNS + x] = set >> shift & 3;
                    }
                }
            }
            0x07 => {
                let (mut x, mut y) = (data[1] as usize, data[2] as usize);
                let count = (word(3) as usize).min(COLUMNS * ROWS);
                let downwards = data[5] & 1 != 0;
                for i in 0..count {
                    let Some(&byte) = data.get(6 + i / 4) else {
                        break;
                    };
                    if x < COLUMNS && y < ROWS {
                        self.attributes[y * COLUMNS + x] = byte >> (6 - i % 4 * 2) & 3;
                    }
                    if downwards {
                        y += 1;
                        if y >= ROWS {
                            y = 0;
                            x += 1;
                        }
                    } else {
                        x += 1;
                        if x >= COLUMNS {
                            x = 0;
                            y += 1;
                        }
                    }
                }
            }
            0x0A => {
                let ids = [1, 3, 5, 7].map(|i| (word(i) & 0x1FF) as usize);
                for (palette, id) in self.palettes.iter_mut().zip(ids) {
                    palette.copy_from_slice(&self.system_palettes[id * 4..id * 4 + 4]);
                }
                self.set_colour_0(self.system_palettes[ids[0] * 4]);
                self.attribute_flags(data[9], data[9] & 0x80 != 0);
            }
            0x16 => self.attribute_flags(data[1], true),
            0x0B | 0x13 | 0x14 | 0x15 => self.transfer = Some([data[0] >> 3, data[1], TRANSFER_FRAMES]),
            // ICON_EN's bits are about the SNES's own menus, which are not run.
            0x11 => {
                self.players = (data[1] & 3) + 1;
                // Mode 2 only ever selects joypad 1 or 3, going by one more than the others
                // (SameSuite's command_mlt_req).
                let more = (self.players == 3) as u8;
                self.player = (self.player + more) & (self.players - 1);
            }
            0x17 => self.mask = data[1] & 3,
            _ => {}
        }
    }

    fn set_colour_0(&mut self, colour: u16) {
        for palette in &mut self.palettes {
            palette[0] = colour;
        }
    }

    fn fill(&mut self, at: impl Fn(usize, usize) -> bool, palette: u8) {
        for y in 0..ROWS {
            for x in 0..COLUMNS {
                if at(x, y) {
                    self.attributes[y * COLUMNS + x] = palette;
                }
            }
        }
    }

    fn attribute_blocks(&mut self, data: &[u8]) {
        let count = data[1] as usize;
        for set in data[2..].chunks_exact(6).take(count) {
            let mut control = set[0] & 7;
            // Changing only the inside or only the outside changes the line round it too.
            if control == 1 || control == 4 {
                control |= 2;
            }
            let palettes = [set[1] & 3, set[1] >> 2 & 3, set[1] >> 4 & 3];
            let (x1, y1, x2, y2) = (set[2] as usize, set[3] as usize, set[4] as usize, set[5] as usize);
            for y in 0..ROWS {
                for x in 0..COLUMNS {
                    let within = (x1..=x2).contains(&x) && (y1..=y2).contains(&y);
                    let on_line = within && (x == x1 || x == x2 || y == y1 || y == y2);
                    // Where the line is changed, it takes the inside's palette if it alone is.
                    let (bit, palette) = if on_line {
                        let palette = match set[0] & 7 {
                            1 => palettes[0],
                            4 => palettes[2],
                            _ => palettes[1],
                        };
                        (2, palette)
                    } else if within {
                        (1, palettes[0])
                    } else {
                        (4, palettes[2])
                    };
                    if control & bit != 0 {
                        self.attributes[y * COLUMNS + x] = palette;
                    }
                }
            }
        }
    }

    // ATTR_SET's byte, also PAL_SET's: the attribute file in bits 0-5, whether to cancel the
    // mask in bit 6.
    fn attribute_flags(&mut self, flags: u8, apply: bool) {
        let file = (flags & 0x3F) as usize;
        if apply && file < ATTRIBUTE_FILES {
            let bytes = &self.attribute_files[file * ATTRIBUTE_FILE_LEN..][..ATTRIBUTE_FILE_LEN];
            for (i, attribute) in self.attributes.iter_mut().enumerate() {
                *attribute = bytes[i / 4] >> (6 - i % 4 * 2) & 3;
            }
        }
        if flags & 0x40 != 0 {
            self.mask = 0;
        }
    }

    /// Ends a frame: a _TRN command whose picture is due reads it from `frame`, the Game Boy's
    /// shades (in their low two bits).
    pub fn end_frame(&mut self, frame: &[u16]) {
        if !self.shown {
            self.frames += 1;
            self.shown = self.frames >= SHOWN_BY;
        }
        let Some([command, argument, frames]) = self.transfer else {
            return;
        };
        if frames > 1 {
            self.transfer = Some([command, argument, frames - 1]);
            return;
        }
        self.transfer = None;
        let data = vram_data(frame);
        match command {
            0x0B => {
                for (colour, bytes) in self.system_palettes.iter_mut().zip(data.chunks_exact(2)) {
                    *colour = u16::from_le_bytes([bytes[0], bytes[1]]);
                }
            }
            0x13 => {
                let half = (argument & 1) as usize * 0x1000;
                self.border_tiles[half..half + 0x1000].copy_from_slice(&data);
            }
            0x14 => {
                for (entry, bytes) in self.border_map.iter_mut().zip(data.chunks_exact(2)) {
                    *entry = u16::from_le_bytes([bytes[0], bytes[1]]);
                }
                for (colour, bytes) in
                    self.border_palettes.iter_mut().zip(data[0x800..].chunks_exact(2))
                {
                    *colour = u16::from_le_bytes([bytes[0], bytes[1]]);
                }
                self.bordered = true;
            }
            0x15 => {
                let len = self.attribute_files.len();
                self.attribute_files.copy_from_slice(&data[..len]);
            }
            _ => {}
        }
    }

    /// The colour of a Game Boy pixel of `shade` at (`x`, `y`) in the 160x144 picture.
    pub fn colour(&self, x: usize, y: usize, shade: u16) -> u16 {
        let palette = self.attributes[y / 8 * COLUMNS + x / 8] as usize;
        self.palettes[palette][shade as usize & 3]
    }

    /// The border's colour at (`x`, `y`) of the 256x224 picture, none where it shows through.
    pub fn border(&self, x: usize, y: usize) -> Option<u16> {
        if !self.bordered {
            return None;
        }
        let entry = self.border_map[y / 8 * MAP_COLUMNS + x / 8];
        let tile = &self.border_tiles[(entry & 0xFF) as usize * 32..][..32];
        let (mut column, mut row) = (x % 8, y % 8);
        if entry & 0x4000 != 0 {
            column = 7 - column;
        }
        if entry & 0x8000 != 0 {
            row = 7 - row;
        }
        let bit = |byte: u8| (byte >> (7 - column) & 1) as usize;
        let index = bit(tile[row * 2])
            | bit(tile[row * 2 + 1]) << 1
            | bit(tile[16 + row * 2]) << 2
            | bit(tile[17 + row * 2]) << 3;
        if index == 0 {
            return None;
        }
        let palette = ((entry >> 10 & 7) as usize).clamp(4, 6) - 4;
        Some(self.border_palettes[palette * 16 + index])
    }
}

/// The 4 KiB a VRAM transfer moves, read back from the picture as the tiles $00-$FF it shows
/// row by row, twenty to a row.
fn vram_data(frame: &[u16]) -> Vec<u8> {
    let mut data = vec![0; 0x1000];
    for (tile, bytes) in data.chunks_exact_mut(16).enumerate() {
        let (left, top) = (tile % COLUMNS * 8, tile / COLUMNS * 8);
        for row in 0..8 {
            for column in 0..8 {
                let shade = frame[(top + row) * crate::WIDTH + left + column] & 3;
                let mask = 0x80 >> column;
                if shade & 1 != 0 {
                    bytes[row * 2] |= mask;
                }
                if shade & 2 != 0 {
                    bytes[row * 2 + 1] |= mask;
                }
            }
        }
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    // Sends `bytes` (16 per packet) as a game does through P1.
    fn send(sgb: &mut Sgb, bytes: &[u8]) {
        for packet in bytes.chunks(16) {
            sgb.write_lines(0x00);
            sgb.write_lines(0x30);
            for i in 0..128 {
                let one = packet[i / 8] >> (i % 8) & 1 != 0;
                sgb.write_lines(if one { 0x10 } else { 0x20 });
                sgb.write_lines(0x30);
            }
            sgb.write_lines(0x20);
            sgb.write_lines(0x30);
        }
    }

    fn listening() -> Sgb {
        Sgb {
            listening: true,
            ..Sgb::default()
        }
    }

    #[test]
    fn the_picture_shows_from_the_frames_given_on() {
        let mut sgb = Sgb::new(&[0; 0x150]);
        assert!(!sgb.shown);
        let frame = vec![0u16; crate::WIDTH * crate::HEIGHT];
        for _ in 1..SHOWN_BY {
            sgb.end_frame(&frame);
        }
        assert!(!sgb.shown);
        sgb.end_frame(&frame);
        assert!(sgb.shown);
    }

    #[test]
    fn the_header_decides_whether_packets_are_taken() {
        let mut rom = vec![0; 0x150];
        assert!(!supported(&rom));
        rom[0x146] = 3;
        assert!(!supported(&rom));
        rom[0x14B] = 0x33;
        assert!(supported(&rom));
        let mut sgb = Sgb::new(&[0; 0x150]);
        send(&mut sgb, &[0x11 << 3 | 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(sgb.joypad_id(), None);
    }

    #[test]
    fn pal01_sets_two_palettes_and_the_shared_colour_0() {
        let mut sgb = listening();
        // ICON_EN, every bit set, is about the SNES's menus: packets still come in.
        send(&mut sgb, &[0x0E << 3 | 1, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let mut packet = [0u8; 16];
        packet[0] = 1;
        for i in 0..7 {
            packet[1 + i * 2..3 + i * 2].copy_from_slice(&(0x100 + i as u16).to_le_bytes());
        }
        send(&mut sgb, &packet);
        assert_eq!(sgb.palettes[0], [0x100, 0x101, 0x102, 0x103]);
        assert_eq!(sgb.palettes[1], [0x100, 0x104, 0x105, 0x106]);
        assert_eq!(sgb.palettes[2][0], 0x100);
        assert_eq!(sgb.palettes[2][1], DEFAULT_PALETTE[1]);
    }

    #[test]
    fn a_packet_without_its_stop_bit_is_dropped() {
        let mut sgb = listening();
        sgb.write_lines(0x00);
        sgb.write_lines(0x30);
        for _ in 0..128 {
            sgb.write_lines(0x10);
            sgb.write_lines(0x30);
        }
        sgb.write_lines(0x10);
        sgb.write_lines(0x30);
        assert_eq!(sgb.palettes[0], DEFAULT_PALETTE);
    }

    #[test]
    fn mlt_req_steps_the_joypads_as_p15_rises() {
        let mut sgb = listening();
        send(&mut sgb, &[0x11 << 3 | 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(sgb.players, 2);
        let first = sgb.joypad_id().unwrap();
        sgb.write_lines(0x20);
        sgb.write_lines(0x30);
        sgb.write_lines(0x10);
        sgb.write_lines(0x30);
        let second = sgb.joypad_id().unwrap();
        assert_ne!(first, second);
        assert!(matches!(first, 0x0E | 0x0F) && matches!(second, 0x0E | 0x0F));
    }

    // The rest is SameSuite's command_mlt_req.
    #[test]
    fn mlt_req_2_only_selects_the_first_joypad_or_the_third() {
        let id = |steps: u8| {
            let mut sgb = listening();
            sgb.players = 4;
            sgb.player = steps;
            send(&mut sgb, &[0x11 << 3 | 1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            let id = sgb.joypad_id().unwrap();
            sgb.write_lines(0x10);
            sgb.write_lines(0x30);
            assert_eq!(sgb.joypad_id(), Some(id));
            id
        };
        assert_eq!([0, 1, 2, 3].map(id), [0x0D, 0x0D, 0x0F, 0x0F]);
    }

    #[test]
    fn attr_blk_colours_inside_line_and_outside() {
        let mut sgb = listening();
        // Inside palette 1, line 2, outside 3, round tiles 2..=5 x 3..=6.
        let packet = [0x04 << 3 | 1, 1, 7, 1 | 2 << 2 | 3 << 4, 2, 3, 5, 6, 0, 0, 0, 0, 0, 0, 0, 0];
        send(&mut sgb, &packet);
        let at = |x: usize, y: usize| sgb.attributes[y * COLUMNS + x];
        assert_eq!(at(3, 4), 1);
        assert_eq!(at(2, 4), 2);
        assert_eq!(at(5, 6), 2);
        assert_eq!(at(0, 0), 3);
        assert_eq!(at(19, 17), 3);
    }

    #[test]
    fn attr_chr_writes_tiles_left_to_right_and_wraps() {
        let mut sgb = listening();
        let packet = [0x07 << 3 | 1, 18, 0, 4, 0, 0, 0b01_10_11_01, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        send(&mut sgb, &packet);
        assert_eq!(&sgb.attributes[18..22], &[1, 2, 3, 1]);
    }

    #[test]
    fn attr_div_and_lin_split_the_screen() {
        let mut sgb = listening();
        send(&mut sgb, &[0x06 << 3 | 1, 0x40 | 1 << 4 | 2 << 2 | 3, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(sgb.attributes[8 * COLUMNS], 2);
        assert_eq!(sgb.attributes[9 * COLUMNS], 1);
        assert_eq!(sgb.attributes[10 * COLUMNS], 3);
        send(&mut sgb, &[0x05 << 3 | 1, 1, 4 | 0 << 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(sgb.attributes[9 * COLUMNS + 4], 0);
    }

    // A picture that shows `data` as VRAM transfers expect it.
    fn picture_of(data: &[u8]) -> Vec<u16> {
        let mut frame = vec![0u16; crate::WIDTH * crate::HEIGHT];
        for (tile, bytes) in data.chunks_exact(16).enumerate() {
            let (left, top) = (tile % COLUMNS * 8, tile / COLUMNS * 8);
            for row in 0..8 {
                for column in 0..8 {
                    let low = bytes[row * 2] >> (7 - column) & 1;
                    let high = bytes[row * 2 + 1] >> (7 - column) & 1;
                    frame[(top + row) * crate::WIDTH + left + column] = (high << 1 | low) as u16;
                }
            }
        }
        frame
    }

    #[test]
    fn a_transfer_reads_the_picture_back_into_vram_order() {
        let data: Vec<u8> = (0..0x1000).map(|i| (i * 7 + i / 256) as u8).collect();
        assert_eq!(vram_data(&picture_of(&data)), data);
    }

    #[test]
    fn pal_trn_then_pal_set_with_an_attribute_file() {
        let mut sgb = listening();
        let mut data = vec![0u8; 0x1000];
        for (i, colour) in data.chunks_exact_mut(2).enumerate() {
            colour.copy_from_slice(&(i as u16).to_le_bytes());
        }
        send(&mut sgb, &[0x0B << 3 | 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let picture = picture_of(&data);
        for _ in 0..TRANSFER_FRAMES {
            sgb.end_frame(&picture);
        }
        let mut files = vec![0u8; 0x1000];
        files[ATTRIBUTE_FILE_LEN] = 0b11_00_00_00;
        send(&mut sgb, &[0x15 << 3 | 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let picture = picture_of(&files);
        for _ in 0..TRANSFER_FRAMES {
            sgb.end_frame(&picture);
        }
        sgb.mask = 1;
        send(&mut sgb, &[0x0A << 3 | 1, 2, 0, 5, 0, 7, 0, 9, 0, 0xC1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(sgb.palettes[1], [8, 21, 22, 23]);
        assert_eq!(sgb.palettes[3], [8, 37, 38, 39]);
        assert_eq!(sgb.attributes[0], 3);
        assert_eq!(sgb.attributes[1], 0);
        assert_eq!(sgb.mask, 0);
    }

    #[test]
    fn a_border_from_chr_trn_and_pct_trn() {
        let mut sgb = listening();
        let mut tiles = vec![0u8; 0x1000];
        // Tile 1: pixel (0, 0) colour 5 (planes 0 and 2).
        tiles[32] = 0x80;
        tiles[32 + 16] = 0x80;
        send(&mut sgb, &[0x13 << 3 | 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        for _ in 0..TRANSFER_FRAMES {
            sgb.end_frame(&picture_of(&tiles));
        }
        let mut map = vec![0u8; 0x1000];
        // Map entry (1, 0): tile 1, palette 5, flipped across.
        map[2..4].copy_from_slice(&(1u16 | 5 << 10 | 0x4000).to_le_bytes());
        map[0x800 + (16 + 5) * 2..][..2].copy_from_slice(&0x1234u16.to_le_bytes());
        send(&mut sgb, &[0x14 << 3 | 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        for _ in 0..TRANSFER_FRAMES {
            sgb.end_frame(&picture_of(&map));
        }
        assert!(sgb.bordered);
        assert_eq!(sgb.border(15, 0), Some(0x1234));
        assert_eq!(sgb.border(8, 0), None);
        assert_eq!(sgb.border(0, 0), None);
    }
}
