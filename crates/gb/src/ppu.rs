mod drawing;

// Mode 3's view of the PPU, borrowing only the fields it reads.
macro_rules! regs {
    ($ppu:expr) => {
        Regs {
            lcdc: $ppu.lcdc,
            scx: $ppu.scx,
            scy: $ppu.scy,
            wx: $ppu.wx,
            ly: $ppu.ly,
            cgb: $ppu.cgb,
            compatible: $ppu.compatible,
            slow_cgb: $ppu.cgb && !$ppu.double_speed,
            double_speed: $ppu.double_speed,
            first_line: $ppu.first_line,
            window_y_reached: $ppu.window_y_reached,
            tile_select_changing: $ppu.tile_select_changing,
            vram: &$ppu.vram,
        }
    };
}

mod timelines;

use crate::{HEIGHT, WIDTH};
use drawing::{
    BgPixel, Drawing, MAX_SPRITES_PER_LINE, ObjPixel, Plan, Regs, Sprite, Sprites, sprite_height,
};
use timelines::Timelines;

pub const INT_VBLANK: u8 = 1;
pub const INT_STAT: u8 = 2;

const DOTS_PER_LINE: u16 = 456;
const LINES: u8 = 154;
const VBLANK_LINE: u8 = 144;
const OAM_SCAN_DOTS: u16 = 80;
// VRAM closes to CPU reads this many dots before mode 3.
const VRAM_LOCK_LEAD: u16 = 4;
// A CGB closes it this much later, a dot more at normal speed, and to writes as well.
const CGB_LAG: u16 = 2;
// Every model closes it later still on the line the LCD comes on at.
const FIRST_LINE_LAG: u16 = 4;
const FIRST_LINE_LAG_DOUBLE_SPEED: u16 = 2;
// A CGB's palettes close this long after VRAM.
const PALETTE_LAG: u16 = 1;
// On that line a CGB closes OAM this long before VRAM.
const FIRST_LINE_OAM_LEAD: u16 = 2;
// The dot of every four on which a CGB compares WY, at normal speed and in double speed.
const CGB_WY_DOT: u16 = 1;
const CGB_WY_DOT_DOUBLE_SPEED: u16 = 2;
// Mode 0 begins this many dots before the pipeline's last pixel: STAT, its interrupt and reads.
const HBLANK_LEAD: u16 = 3;
// The same on the line the LCD turns on in.
const FIRST_LINE_HBLANK_LEAD: u16 = 1;
// HBlank DMA is asked for this many dots before the pipeline's last pixel.
const HDMA_REQUEST_LEAD: u16 = 1;
// From this dot a line shows the next: LY, and on lines 0-142 the mode 2 interrupt and, to a
// DMG, OAM's lock.
const NEXT_LINE_DOT: u16 = DOTS_PER_LINE - 5;
const OAM_SCAN_LAST: u16 = OAM_SCAN_DOTS - 1;
// From this dot a line no longer matches: lines 0-142 drop mode 0's source and the LY=LYC flag,
// and no line meets WY.
const MATCH_END_DOT: u16 = DOTS_PER_LINE - 4;
// From this dot a line requests the next one's LY=LYC, VBlank, mode 1 and line 0's mode 2, and
// drops its own mode 0's or mode 1's source.
const LINE_IRQ_DOT: u16 = DOTS_PER_LINE - 3;
// STAT reads mode 3 half a dot after this one, on the line the LCD comes on at two dots later.
const MODE_3_READ_DOT: u16 = OAM_SCAN_DOTS - 4;
const FIRST_LINE_MODE_3_READ_LAG: u16 = 2;
// Line 153 is LY 153 to the LY=LYC comparator for this many dots. It is LY 0 four dots later,
// requested a dot after the drop as at any line's end.
const LAST_LINE_LY_DOTS: u16 = 4;
// The dot of line 153 from which nothing more happens on it until the next line's requests.
const LAST_LINE_IDLE_DOT: u16 = LAST_LINE_LY_DOTS + 8;
// LY=LYC is compared, and a CGB at normal speed takes some register writes, every so many dots
// from a line's first.
pub const LINE_CLOCK_DOTS: u16 = 4;
// CPU writes reach OAM again from this dot, four before the scan's mode ends.
const OAM_SCAN_READ_DOTS: u16 = OAM_SCAN_DOTS - 4;
// The scan reads OAM a row of two entries at a time.
const OAM_ROWS: usize = 20;
// The line and dot the PPU is on as the boot ROM hands over.
const POST_BOOT_DMG: (u8, u16) = (153, 392);
const POST_BOOT_CGB: (u8, u16) = (144, 160);
// How many dots ahead of where they stand a STAT write takes the LY=LYC flag, the end and
// start of mode 0's source, the next line's LY=LYC request and the end of mode 1's source.
#[derive(Clone, Copy)]
struct Skew {
    flag: i16,
    mode_0_end: i16,
    mode_0_start: i16,
    next_ly: i16,
    mode_1_end: i16,
}
const SETTLED: Skew = Skew {
    flag: 0,
    mode_0_end: 0,
    mode_0_start: 0,
    next_ly: 0,
    mode_1_end: 0,
};
// A DMG's write.
const BEHIND: Skew = Skew {
    flag: -1,
    mode_0_end: -1,
    mode_0_start: -1,
    next_ly: 0,
    mode_1_end: 0,
};
// A CGB's: the line as the write finds it, which has what rises on the write's dot, at double
// and normal speed; then the value written, at normal and double speed.
const AHEAD: Skew = Skew {
    flag: 0,
    mode_0_end: 1,
    mode_0_start: 1,
    next_ly: 1,
    mode_1_end: 1,
};
const FOUND: Skew = Skew {
    mode_0_end: 0,
    mode_1_end: 0,
    ..AHEAD
};
const WRITTEN: Skew = Skew {
    flag: -1,
    mode_0_end: -1,
    mode_0_start: 0,
    next_ly: 0,
    mode_1_end: 0,
};
const WRITTEN_DOUBLE_SPEED: Skew = Skew {
    flag: -1,
    mode_0_end: 0,
    mode_0_start: 0,
    next_ly: 0,
    mode_1_end: 0,
};
// The mode 2 source that leads into a line is down again from this dot.
const MODE_2_SOURCE_END_DOT: u16 = DOTS_PER_LINE - 1;
// The dots an M-cycle takes at the most.
const DOTS_PER_CYCLE: u32 = 4;

// The line and the dot the mode 2 source next rises on after a line's dot, with it alone on the
// STAT line: as each line up to 143 ends, and line 0's later in line 153.
fn mode_2_rise_after(line: u8, dot: u16) -> (u8, u16) {
    match line {
        0..VBLANK_LINE if dot < NEXT_LINE_DOT => (line, NEXT_LINE_DOT),
        0..143 => (line + 1, NEXT_LINE_DOT),
        153 if dot >= LINE_IRQ_DOT => (0, NEXT_LINE_DOT),
        _ => (LINES - 1, LINE_IRQ_DOT),
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    HBlank = 0,
    VBlank = 1,
    OamScan = 2,
    Drawing = 3,
}

/// CGB palette RAM: eight palettes of four RGB555 colours, two bytes each, low byte first.
struct PaletteRam {
    bytes: [u8; 64],
    index: u8,
    increment: bool,
    // The palettes written since `TileRows` last took them, a bit each. A state does not hold
    // it, so one must be loaded into fresh palettes.
    stale: std::cell::Cell<u8>,
}

impl PaletteRam {
    fn new(fill: u8) -> Self {
        Self {
            bytes: [fill; 64],
            index: 0,
            increment: false,
            stale: std::cell::Cell::new(0xFF),
        }
    }

    fn of(color: u16) -> Self {
        let mut ram = Self::new(0);
        for pair in ram.bytes.as_chunks_mut::<2>().0 {
            *pair = color.to_le_bytes();
        }
        ram
    }

    fn read_index(&self) -> u8 {
        0x40 | (self.increment as u8) << 7 | self.index
    }

    fn write_index(&mut self, value: u8) {
        self.index = value & 0x3F;
        self.increment = value & 0x80 != 0;
    }

    // The index advances even when mode 3 drops the write (Pan Docs, "Palettes").
    fn write_data(&mut self, value: u8, accessible: bool) {
        if accessible {
            self.bytes[self.index as usize] = value;
            self.stale.set(self.stale.get() | 1 << (self.index >> 3));
        }
        if self.increment {
            self.index = (self.index + 1) & 0x3F;
        }
    }

    fn color(&self, palette: u8, color: u8) -> u16 {
        let at = (palette as usize * 4 + color as usize) * 2;
        u16::from_le_bytes([self.bytes[at], self.bytes[at + 1]]) & 0x7FFF
    }
}

/// What four neighbouring pixels of a tile come to on the screen by their colours, two bits
/// each, for each palette: a monochrome machine has the one. Kept from line to line, and
/// rebuilt for a palette only so often a frame: one changed line after line is mixed pixel by
/// pixel.
struct TileRows {
    rows: Box<[[[u16; 4]; 256]; 8]>,
    // What the one palette's rows were built for, and the shades the last line had.
    built_for: Option<[u16; 4]>,
    last_seen: [u16; 4],
    builds_left: u8,
}

const TILE_ROW_BUILDS_A_FRAME: u8 = 24;

impl TileRows {
    fn new() -> Self {
        Self {
            rows: Box::new([[[0; 4]; 256]; 8]),
            built_for: None,
            last_seen: [u16::MAX; 4],
            builds_left: TILE_ROW_BUILDS_A_FRAME,
        }
    }

    fn build(&mut self, palette: usize, shades: [u16; 4]) {
        for (colors, row) in self.rows[palette].iter_mut().enumerate() {
            *row = [0, 2, 4, 6].map(|shift| shades[colors >> shift & 3]);
        }
    }

    // Whether the one palette's rows stand for `shades`, building them for shades that have
    // stood for two lines.
    fn stand_for(&mut self, shades: [u16; 4]) -> bool {
        if self.built_for == Some(shades) {
            return true;
        }
        let steady = std::mem::replace(&mut self.last_seen, shades) == shades;
        if !steady || self.builds_left == 0 {
            return false;
        }
        self.builds_left -= 1;
        self.build(0, shades);
        self.built_for = Some(shades);
        true
    }
}

// Misses in a row after which a line's stretches are not looked for, for a while that doubles
// each time until one is drawn again.
const DRAWN_MISSES: u8 = 4;
const DRAWN_FIRST_REST: u8 = 15;

#[derive(Clone, PartialEq)]
struct DrawnKey {
    dot: u16,
    dots: u16,
    regs: [u8; 13],
    vram_changes: u64,
    palettes: [[u8; 64]; 2],
}

/// A stretch of mode 3 as it was drawn: the drawing it started from and left, and its pixels.
struct Drawn {
    key: DrawnKey,
    before: Drawing,
    after: Drawing,
    passed: u16,
    pixels: [u16; WIDTH],
}

#[derive(Default)]
struct DrawnLine {
    stretches: [Option<Box<Drawn>>; 2],
    older: u8,
    misses: u8,
    resting: u8,
    rest: u8,
}

/// One past the largest value a DMG's pixel takes: shade 3 of an object through OBP1.
pub const DMG_PIXELS: u16 = 12;

/// What turns a pixel leaving the queues into a colour.
struct Mixer<'a> {
    lcdc: u8,
    bgp: u8,
    obp0: u8,
    obp1: u8,
    bg_palettes: &'a PaletteRam,
    obj_palettes: &'a PaletteRam,
}

impl Mixer<'_> {
    // `old` is the three palettes ORed in with the new on the dot after a write to one lands.
    fn dmg(&self, bg: u8, obj: ObjPixel, lcdc: u8, old: [u8; 3]) -> u16 {
        let [old_bgp, old_obp0, old_obp1] = old;
        let bg = if lcdc & 0x01 != 0 { bg } else { 0 };
        let mut shade = (self.bgp | old_bgp) >> (bg * 2) & 3;
        if obj.color() != 0 && lcdc & 0x02 != 0 && !(obj.behind_bg() && bg != 0) {
            let palette = if obj.high_palette() {
                self.obp1 | old_obp1
            } else {
                self.obp0 | old_obp0
            };
            // Which palette it came through, above the shade, for a Color's colours to go by.
            let layer = 1 + obj.high_palette() as u8;
            shade = palette >> (obj.color() * 2) & 3 | layer << 2;
        }
        shade as u16
    }

    // For a CGB cartridge, LCDC bit 0 is the background's master priority rather than its switch
    // (Pan Docs, "Tile Maps": BG-to-OBJ priority).
    fn cgb(&self, bg: BgPixel, obj: ObjPixel) -> u16 {
        let obj_shown = obj.color() != 0
            && self.lcdc & 0x02 != 0
            && (bg.color() == 0 || self.lcdc & 0x01 == 0 || !(bg.priority() || obj.behind_bg()));
        if obj_shown {
            self.obj_palettes.color(obj.palette(), obj.color())
        } else {
            self.bg_palettes.color(bg.palette(), bg.color())
        }
    }

    // LCDC bit 0 and the object's own priority bit work as on a DMG (Pan Docs, "LCDC").
    fn compatible(&self, bg: BgPixel, obj: ObjPixel) -> u16 {
        let color = if self.lcdc & 0x01 != 0 { bg.color() } else { 0 };
        if obj.color() != 0 && self.lcdc & 0x02 != 0 && !(obj.behind_bg() && color != 0) {
            let (palette, shades) = if obj.high_palette() {
                (1, self.obp1)
            } else {
                (0, self.obp0)
            };
            self.obj_palettes
                .color(palette, shades >> (obj.color() * 2) & 3)
        } else {
            self.bg_palettes
                .color(bg.palette(), self.bgp >> (color * 2) & 3)
        }
    }
}

/// A line of the picture, taking its pixels mixed as outside a palette write's dot.
struct MixedLine<'a> {
    row: &'a mut [u16],
    // The shade BGP gives each of a tile's colours, with no object over it.
    shades: [u16; 4],
    tile_rows: &'a mut TileRows,
    // Whether the one palette's rows stand for `shades`.
    one_palette: bool,
    cgb: bool,
    compatible: bool,
    mixer: Mixer<'a>,
}

impl MixedLine<'_> {
    // A DMG's output goes by the LCDC the pixel left with.
    #[inline(always)]
    fn put(&mut self, pixel: drawing::Pixel) {
        self.row[pixel.x as usize] = if self.compatible {
            self.mixer.compatible(pixel.bg, pixel.obj)
        } else if self.cgb {
            self.mixer.cgb(pixel.bg, pixel.obj)
        } else {
            self.mixer
                .dmg(pixel.bg.color(), pixel.obj, pixel.lcdc, [0; 3])
        };
    }
}

impl drawing::Line for MixedLine<'_> {
    #[inline(always)]
    fn pixel(&mut self, x: usize, bg: BgPixel, obj: ObjPixel) {
        let (x, lcdc) = (x as u8, self.mixer.lcdc);
        self.put(drawing::Pixel { x, bg, obj, lcdc });
    }

    #[inline(always)]
    fn background(&mut self, x: usize, bg: BgPixel) {
        let m = &self.mixer;
        self.row[x] = if self.compatible {
            m.bg_palettes
                .color(bg.palette(), self.shades[bg.color() as usize] as u8)
        } else if self.cgb {
            m.bg_palettes.color(bg.palette(), bg.color())
        } else {
            self.shades[bg.color() as usize]
        };
    }

    #[inline(always)]
    fn eight(&mut self, x: usize, bg: [BgPixel; 8], obj: [ObjPixel; 8], under: u8) {
        let row: &mut [u16; 8] = (&mut self.row[x..x + 8]).try_into().unwrap();
        if self.cgb && !self.compatible {
            // An object's pixel of colour 0 shows the background's, as no object does.
            for place in 0..8 {
                let over = if under >> place & 1 != 0 {
                    obj[place]
                } else {
                    ObjPixel::default()
                };
                row[place] = self.mixer.cgb(bg[place], over);
            }
            return;
        }
        for place in 0..8 {
            if under >> place & 1 != 0 {
                self.pixel(x + place, bg[place], obj[place]);
            } else {
                self.background(x + place, bg[place]);
            }
        }
    }

    #[inline(always)]
    fn tile(&mut self, x: usize, low: u8, high: u8, attrs: u8) {
        let palette = (attrs & 7) as usize;
        let colors = |color: u8| self.mixer.bg_palettes.color(attrs & 7, color);
        let stale = &self.mixer.bg_palettes.stale;
        let rows = &mut *self.tile_rows;
        let built = if self.compatible {
            (self.one_palette && palette == 0).then_some(0)
        } else if !self.cgb {
            self.one_palette.then_some(0)
        } else if stale.get() >> palette & 1 == 0 {
            Some(palette)
        } else if rows.builds_left > 0 {
            rows.builds_left -= 1;
            rows.build(palette, [colors(0), colors(1), colors(2), colors(3)]);
            stale.set(stale.get() & !(1 << palette));
            Some(palette)
        } else {
            None
        };
        let row: &mut [u16; 8] = (&mut self.row[x..x + 8]).try_into().unwrap();
        if let Some(palette) = built {
            let bits = drawing::tile_bits(low, high, attrs) as usize;
            let (left, right) = row.split_at_mut(4);
            left.copy_from_slice(&rows.rows[palette][bits & 0xFF]);
            right.copy_from_slice(&rows.rows[palette][bits >> 8]);
            return;
        }
        let [a, b, c, d] = self.shades;
        let shades = if self.compatible {
            [
                colors(a as u8),
                colors(b as u8),
                colors(c as u8),
                colors(d as u8),
            ]
        } else if self.cgb {
            [colors(0), colors(1), colors(2), colors(3)]
        } else {
            self.shades
        };
        for (pixel, color) in row.iter_mut().zip(drawing::tile_colors(low, high, attrs)) {
            *pixel = shades[color as usize & 3];
        }
    }
}

/// What the CPU does to OAM's page in an M-cycle: a read with the incrementer on the same
/// address counts as a third kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OamAccess {
    Read,
    Write,
    ReadStepping,
}

pub struct Ppu {
    cgb: bool,
    double_speed: bool,
    vram: Vec<u8>,
    pub oam: Vec<u8>,
    lcdc: u8,
    stat: u8,
    scy: u8,
    scx: u8,
    ly: u8,
    lyc: u8,
    // LYC as the comparator has it, which takes a write on its own clock.
    lyc_compared: u8,
    // What a CGB's comparator had until this dot, at normal speed: it still matches through it.
    lyc_before: Option<u8>,
    bgp: u8,
    obp0: u8,
    obp1: u8,
    wy: u8,
    wx: u8,
    dot: u16,
    mode: Mode,
    stat_line: bool,
    coincidence: bool,
    held_dots: u16,
    lyc_handed_over: bool,
    line_unsettled: bool,
    first_line: bool,
    scanned: Sprites,
    oam_held: bool,
    tall_scan: bool,
    drawing: Drawing,
    window_y_reached: bool,
    tile_select_changing: bool,
    window_line: u8,
    window_drawn: bool,
    palette_glitch: [u8; 3],
    palette_glitch_fresh: bool,
    palette_glitch_live: bool,
    hdma_asked: bool,
    mode3_end: u16,
    // Dots from this one on known to be idle; see `idle_span`. A state does not hold it, so
    // one must be loaded into a fresh PPU.
    idle_dots: u16,
    // What `objects_on` found for each line; `oam_changed` forgets it.
    objects_found: std::cell::RefCell<Option<[(u8, u8); VBLANK_LINE as usize]>>,
    bg_palettes: PaletteRam,
    obj_palettes: PaletteRam,
    tile_rows: TileRows,
    // Writes that changed VRAM, counted for `drawn`.
    vram_changes: u64,
    // What each line's stretches of mode 3 drew last; see `draw_again`. A state does not hold
    // them, so one must be loaded into a fresh PPU.
    drawn: Box<[DrawnLine]>,
    // Timelines lines have run; see `plan_line`. A state does not hold them.
    timelines: Timelines,
    // The timeline this line follows. Meanwhile `drawing` holds the line's start but for its
    // pixel count: settle it before anything reads it or changes what mode 3 goes by, and
    // before a state is taken.
    plan: Option<Plan>,
    // A CGB drawing for a cartridge without CGB support.
    pub compatible: bool,
    back: Vec<u16>,
    front: Vec<u16>,
}

crate::state::snapshot_enum!(Mode {
    HBlank,
    VBlank,
    OamScan,
    Drawing
});
crate::state::snapshot!(PaletteRam {
    bytes: [u8; 64],
    index: u8,
    increment: bool
} skip { stale });
crate::state::snapshot!(Ppu {
    double_speed: bool,
    vram: Vec<u8>,
    oam: Vec<u8>,
    lcdc: u8,
    stat: u8,
    scy: u8,
    scx: u8,
    ly: u8,
    lyc: u8,
    lyc_compared: u8,
    lyc_before: Option<u8>,
    bgp: u8,
    obp0: u8,
    obp1: u8,
    wy: u8,
    wx: u8,
    dot: u16,
    mode: Mode,
    stat_line: bool,
    coincidence: bool,
    held_dots: u16,
    lyc_handed_over: bool,
    line_unsettled: bool,
    first_line: bool,
    scanned: Sprites,
    oam_held: bool,
    tall_scan: bool,
    drawing: Drawing,
    window_y_reached: bool,
    tile_select_changing: bool,
    window_line: u8,
    window_drawn: bool,
    palette_glitch: [u8; 3],
    palette_glitch_fresh: bool,
    palette_glitch_live: bool,
    hdma_asked: bool,
    mode3_end: u16,
    bg_palettes: PaletteRam,
    obj_palettes: PaletteRam,
    compatible: bool,
    back: Vec<u16>,
    front: Vec<u16>,
} skip { cgb, idle_dots, objects_found, tile_rows, vram_changes, drawn, timelines, plan });

impl Ppu {
    /// Power-on state: LCD off. A CGB has two VRAM banks.
    pub fn new(cgb: bool) -> Self {
        Self {
            cgb,
            double_speed: false,
            vram: vec![0; if cgb { 0x4000 } else { 0x2000 }],
            oam: vec![0; 0xA0],
            lcdc: 0,
            stat: 0x80,
            scy: 0,
            scx: 0,
            ly: 0,
            lyc: 0,
            lyc_compared: 0,
            lyc_before: None,
            bgp: 0,
            obp0: 0xFF,
            obp1: 0xFF,
            wy: 0,
            wx: 0,
            dot: 0,
            mode: Mode::HBlank,
            stat_line: false,
            coincidence: false,
            held_dots: 0,
            lyc_handed_over: false,
            line_unsettled: false,
            first_line: false,
            scanned: Sprites::default(),
            oam_held: false,
            tall_scan: false,
            drawing: Drawing::new(Sprites::default(), 0, [0; 2]),
            window_y_reached: false,
            tile_select_changing: false,
            window_line: 0,
            window_drawn: false,
            palette_glitch: [0; 3],
            palette_glitch_fresh: false,
            palette_glitch_live: false,
            hdma_asked: false,
            mode3_end: 0,
            idle_dots: 0,
            objects_found: Default::default(),
            tile_rows: TileRows::new(),
            vram_changes: 0,
            drawn: (0..HEIGHT).map(|_| DrawnLine::default()).collect(),
            timelines: Timelines::new(),
            plan: None,
            bg_palettes: PaletteRam::new(0),
            obj_palettes: PaletteRam::new(0),
            compatible: false,
            back: vec![0; WIDTH * HEIGHT],
            front: vec![0; WIDTH * HEIGHT],
        }
    }

    /// The state the boot ROM hands over in: LCD on and in VBlank, a DMG late in line 153 and a
    /// CGB in line 144, and on a CGB every background colour white.
    pub fn post_boot(cgb: bool) -> Self {
        let (ly, dot) = if cgb { POST_BOOT_CGB } else { POST_BOOT_DMG };
        let mut ppu = Self {
            lcdc: 0x91,
            bgp: 0xFC,
            ly,
            dot,
            mode: Mode::VBlank,
            bg_palettes: PaletteRam::of(0x7FFF),
            ..Self::new(cgb)
        };
        ppu.coincidence = ppu.compared_ly(SETTLED) == Some(ppu.lyc);
        ppu
    }

    /// Whether a loaded state's values stay within what the PPU indexes with; a DMG's pixels
    /// are shades, with the layer above.
    pub(crate) fn sane(&self) -> bool {
        let shades = |frame: &[u16]| self.cgb || frame.iter().all(|&pixel| pixel < DMG_PIXELS);
        self.bg_palettes.index < 64
            && self.obj_palettes.index < 64
            && self.scanned.len() <= MAX_SPRITES_PER_LINE
            && shades(&self.front)
            && shades(&self.back)
            && self.drawing.sane(self.vram.len())
    }

    /// What the DMG boot ROM leaves in VRAM: the logo's tiles and the map that centres them.
    /// Matches `boot/dmg.asm`.
    pub fn draw_boot_logo(&mut self, logo: &[u8]) {
        self.unpack_boot_logo(logo);
        for column in 0..12 {
            self.vram[0x1904 + column] = 1 + column as u8;
            self.vram[0x1924 + column] = 13 + column as u8;
        }
        self.vram[0x1910] = 25;
        self.vram_changes += 1;
    }

    /// Both VRAM banks.
    pub fn vram(&self) -> &[u8] {
        &self.vram
    }

    /// Both VRAM banks, to change as a whole.
    #[cfg(test)]
    pub fn vram_mut(&mut self) -> &mut [u8] {
        self.vram_changes += 1;
        &mut self.vram
    }

    /// Writes VRAM at `at`, an offset into both banks.
    #[inline(always)]
    pub fn write_vram(&mut self, at: usize, value: u8) {
        if self.plan.is_some() {
            return self.settle_and_write_vram(at, value);
        }
        let byte = &mut self.vram[at];
        self.vram_changes += u64::from(*byte != value);
        *byte = value;
    }

    /// The cartridge's logo at twice its size from tile 1, and the registered mark as tile 25.
    pub fn unpack_boot_logo(&mut self, logo: &[u8]) {
        const MARK: [u8; 8] = [0x3C, 0x42, 0xB9, 0xA5, 0xB9, 0xA5, 0x42, 0x3C];
        let doubled = |nibble: u8| {
            (0..4)
                .filter(|bit| nibble >> (3 - bit) & 1 != 0)
                .fold(0, |row, bit| row | 0b11 << (6 - 2 * bit))
        };
        let rows = logo
            .iter()
            .flat_map(|&b| [b >> 4, b & 15])
            .flat_map(|n| [doubled(n); 2])
            .chain(MARK);
        for (i, row) in rows.enumerate() {
            self.vram[0x10 + 2 * i] = row;
        }
        self.vram_changes += 1;
    }

    /// FF68-FF6B: the palette indices, and the palette data the CPU cannot reach in mode 3.
    pub fn read_palette(&self, addr: u16) -> u8 {
        let open = self.palettes_accessible();
        match addr {
            0xFF68 => self.bg_palettes.read_index(),
            0xFF69 if open => self.bg_palettes.bytes[self.bg_palettes.index as usize],
            0xFF6A => self.obj_palettes.read_index(),
            0xFF6B if open => self.obj_palettes.bytes[self.obj_palettes.index as usize],
            _ => 0xFF,
        }
    }

    pub fn write_palette(&mut self, addr: u16, value: u8) {
        let open = self.palettes_accessible();
        if open && self.plan.is_some() && matches!(addr, 0xFF69 | 0xFF6B) {
            return self.settle_and_write_palette(addr, value);
        }
        match addr {
            0xFF68 => self.bg_palettes.write_index(value),
            0xFF69 => self.bg_palettes.write_data(value, open),
            0xFF6A => self.obj_palettes.write_index(value),
            _ => self.obj_palettes.write_data(value, open),
        }
    }

    // Kept out of `write_vram`, which games call often, so that it needs no frame.
    #[inline(never)]
    fn settle_and_write_vram(&mut self, at: usize, value: u8) {
        self.settle_drawing();
        self.write_vram(at, value);
    }

    // Kept out of `write_palette`, which games call often, so that it needs no frame.
    #[inline(never)]
    fn settle_and_write_palette(&mut self, addr: u16, value: u8) {
        self.settle_drawing();
        self.write_palette(addr, value);
    }

    /// The last completed frame: CGB RGB555 colours, or on a DMG each pixel's shade, 0
    /// (lightest) to 3, with in bits 2 and 3 where it came from: 0 the background or window, 1
    /// an object through OBP0, 2 one through OBP1. A Color running a Game Boy game colours each
    /// through its own palette, which is what those bits let a DMG's picture do too.
    pub fn frame(&self) -> &[u16] {
        &self.front
    }

    fn blank(&self) -> u16 {
        if self.cgb { 0x7FFF } else { 0 }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.lcdc & 0x80 != 0
    }

    /// Whether HBlank DMA, looking as an M-cycle ends, finds an HBlank: from the dot a block is
    /// asked for to the dot the next line's requests rise, and all the while the LCD is off.
    pub fn in_hblank(&self) -> bool {
        let asked = self.mode == Mode::Drawing && self.hdma_asked;
        let hblank = self.mode == Mode::HBlank && !self.starting();
        !self.enabled() || asked || (hblank && self.dot < LINE_IRQ_DOT)
    }

    /// Whether the next `dots` dots read no VRAM: the LCD is off, or they are all dots of this
    /// line's HBlank.
    pub fn idle_of_vram(&self, dots: u32) -> bool {
        let hblank = self.mode == Mode::HBlank && !self.starting();
        !self.enabled() || (hblank && self.dot as u32 + dots <= NEXT_LINE_DOT as u32)
    }

    /// How many dots from this one on pass before `in_hblank` can come true, from false now or
    /// after it has gone false.
    pub fn dots_to_hblank(&self) -> u32 {
        if !self.enabled() {
            return u32::MAX;
        }
        let (dot, drawn) = (self.dot as u32, WIDTH as u32);
        match self.mode {
            _ if self.first_line => 0,
            // A block is asked for a dot ahead of mode 3's end, with a pixel still to leave.
            Mode::Drawing if !self.hdma_asked => {
                (self.drawing.pixels_left() as u32).saturating_sub(4)
            }
            Mode::OamScan => OAM_SCAN_DOTS as u32 - dot + drawn,
            _ => DOTS_PER_LINE as u32 - dot + OAM_SCAN_DOTS as u32 + drawn,
        }
    }

    /// Where mode 3 has only queued pixels left and `in_hblank` is still to come true: after how
    /// many dots it does, after how many it goes false again, and after how many the next can
    /// begin.
    pub fn hblank_begins(&self) -> Option<(u32, u32, u32)> {
        let sure = self.enabled()
            && self.mode == Mode::Drawing
            && !self.hdma_asked
            && !self.first_line
            && !self.palette_glitch_fresh
            && self.line_settled()
            && self.queued_to_end();
        let dot = self.dot as u32;
        let next = DOTS_PER_LINE as u32 - dot + (OAM_SCAN_DOTS + WIDTH as u16) as u32;
        // It is asked for as the pixel before the last leaves.
        let from = (self.drawing.pixels_left() as u32).saturating_sub(HDMA_REQUEST_LEAD as u32);
        sure.then_some((from, LINE_IRQ_DOT as u32 - dot, next))
    }

    /// For how many dots from this one on `in_hblank` stays true.
    pub fn hblank_dots_left(&self) -> u32 {
        if !self.enabled() {
            u32::MAX
        } else if self.in_hblank() {
            (LINE_IRQ_DOT - self.dot) as u32
        } else {
            0
        }
    }

    /// Whether a CPU write lands. Going into mode 3 only a CGB loses writes ahead of it, as it
    /// does reads; coming out, writes open with mode 0 as reads do.
    pub fn vram_writable(&self) -> bool {
        let close = if self.cgb {
            self.vram_close_dot()
        } else {
            OAM_SCAN_DOTS
        };
        self.dot < close || self.past_mode_3()
    }

    /// For how many dots from this one on the PPU reads no VRAM and finds it open to a write on
    /// each dot it reaches.
    pub fn vram_open_dots(&self) -> u32 {
        if !self.enabled() {
            return u32::MAX;
        }
        let close = if self.cgb {
            self.vram_close_dot()
        } else {
            OAM_SCAN_DOTS
        } as u32;
        let (dot, line) = (self.dot as u32, DOTS_PER_LINE as u32);
        let lines_left = match self.mode {
            _ if self.first_line => return 0,
            Mode::Drawing => return 0,
            Mode::OamScan => return close.saturating_sub(dot + 1),
            Mode::HBlank if self.ly + 1 < VBLANK_LINE => 0,
            _ => (LINES - 1 - self.ly) as u32,
        };
        lines_left * line + line - dot + close - 1
    }

    #[cfg(any(debug_assertions, test))]
    pub fn drawing(&self) -> bool {
        self.mode == Mode::Drawing
    }

    /// The DMG's OAM corruption bug (Pan Docs, "OAM Corruption Bug"): an access to OAM's page
    /// in an M-cycle of the scan corrupts the row that cycle stands for. Called as it ends.
    pub fn corrupt_oam(&mut self, access: OamAccess) {
        self.oam_changed();
        if self.cgb || self.mode != Mode::OamScan {
            return;
        }
        // The cycle that ends on the line's first dot hits the second row. `scan_entry` reads
        // that row for selection four dots later; each timing is measured, so they do not meet.
        let row = self.dot as usize / 4 + 1;
        if access == OamAccess::ReadStepping && (4..OAM_ROWS - 1).contains(&row) {
            let (a, b, c) = (
                self.oam_word(row - 2, 0),
                self.oam_word(row - 1, 0),
                self.oam_word(row, 0),
            );
            let d = self.oam_word(row - 1, 2);
            self.set_oam_word(row - 1, 0, (b & (a | c | d)) | (a & c & d));
            for target in [row, row - 2] {
                self.oam.copy_within((row - 1) * 8..row * 8, target * 8);
            }
        }
        if row >= OAM_ROWS {
            return;
        }
        let (a, b, c) = (
            self.oam_word(row, 0),
            self.oam_word(row - 1, 0),
            self.oam_word(row - 1, 2),
        );
        let first = match access {
            OamAccess::Write => ((a ^ c) & (b ^ c)) ^ c,
            OamAccess::Read | OamAccess::ReadStepping => b | (a & c),
        };
        self.oam.copy_within((row - 1) * 8..row * 8, row * 8);
        self.set_oam_word(row, 0, first);
    }

    fn oam_word(&self, row: usize, word: usize) -> u16 {
        let at = row * 8 + word * 2;
        u16::from_le_bytes([self.oam[at], self.oam[at + 1]])
    }

    fn set_oam_word(&mut self, row: usize, word: usize, value: u16) {
        let at = row * 8 + word * 2;
        self.oam[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }

    pub fn oam_writable(&self) -> bool {
        match self.mode {
            // A CGB at normal speed has no gap at the scan's end.
            Mode::OamScan => self.dot >= OAM_SCAN_READ_DOTS && !self.slow_cgb(),
            Mode::Drawing => self.reopened(),
            // On the line the LCD comes on at, a CGB closes OAM ahead of VRAM.
            _ if self.cgb && self.starting() => {
                self.dot + FIRST_LINE_OAM_LEAD < self.vram_close_dot()
            }
            // A CGB closes OAM to writes ahead of the next line, as every model does to reads.
            _ => !(self.cgb && self.line_ending(1)),
        }
    }

    pub fn vram_accessible(&self) -> bool {
        self.dot < self.vram_close_dot() || self.past_mode_3()
    }

    /// Whether mode 3 keeps the CGB's palettes closed from this dot through `dots` on: it
    /// puts out a pixel a dot at most.
    pub fn palettes_closed_for(&self, dots: u32) -> bool {
        self.enabled()
            && self.mode == Mode::Drawing
            && !self.palettes_accessible()
            && dots < self.drawing.pixels_left() as u32
    }

    fn palettes_accessible(&self) -> bool {
        // They open again once mode 3 has ended, a dot later still at normal speed.
        let delay = u16::from(self.slow_cgb());
        let reopened = !matches!(self.mode, Mode::OamScan | Mode::Drawing)
            && !(self.mode == Mode::HBlank && self.dot < self.mode3_end + delay);
        self.dot < self.vram_close_dot() + PALETTE_LAG || reopened
    }

    // The line's first dot that finds VRAM closed to a CPU read, heading into mode 3.
    fn vram_close_dot(&self) -> u16 {
        let cgb = match (self.cgb, self.double_speed) {
            (false, _) => 0,
            (true, false) => CGB_LAG + 1,
            (true, true) => CGB_LAG,
        };
        let first_line = match (self.first_line, self.cgb && self.double_speed) {
            (false, _) => 0,
            (true, false) => FIRST_LINE_LAG,
            (true, true) => FIRST_LINE_LAG_DOUBLE_SPEED,
        };
        OAM_SCAN_DOTS - VRAM_LOCK_LEAD + cgb + first_line
    }

    fn past_mode_3(&self) -> bool {
        self.mode != Mode::OamScan && (self.mode != Mode::Drawing || self.reopened())
    }

    pub fn oam_accessible(&self) -> bool {
        // A CGB's read finds it open a dot longer ahead of the next line, two in double speed.
        let late = match (self.cgb, self.double_speed) {
            (false, _) => 0,
            (true, false) => 1,
            (true, true) => 2,
        };
        (!matches!(self.mode, Mode::OamScan | Mode::Drawing) || self.reopened())
            && !self.line_ending(late)
    }

    // Line 153 closes OAM ahead of line 0 as a visible line does ahead of the next.
    fn line_ending(&self, late: u16) -> bool {
        (self.ending_line() || self.ly == LINES - 1) && self.dot >= NEXT_LINE_DOT + late
    }

    fn ending_line(&self) -> bool {
        self.mode == Mode::HBlank && self.ly < VBLANK_LINE - 1 && self.dot >= NEXT_LINE_DOT
    }

    fn regs(&self) -> Regs<'_> {
        Regs {
            lcdc: self.lcdc,
            scx: self.scx,
            scy: self.scy,
            wx: self.wx,
            ly: self.ly,
            cgb: self.cgb,
            compatible: self.compatible,
            slow_cgb: self.slow_cgb(),
            double_speed: self.double_speed,
            first_line: self.first_line,
            window_y_reached: self.window_y_reached,
            tile_select_changing: self.tile_select_changing,
            vram: &self.vram,
        }
    }

    // Whether mode 3 has let go of VRAM and OAM. A double speed access comes half a dot ahead of
    // one at normal speed and misses a mode 0 that starts on its cycle's last dot.
    fn reopened(&self) -> bool {
        self.hblank_begun(if self.double_speed { -1 } else { 0 })
    }

    fn hblank_begun(&self, skew: i16) -> bool {
        self.mode_3_ending(skew, false)
    }

    // Found by running the pipeline ahead.
    fn mode_3_ending(&self, skew: i16, for_interrupt: bool) -> bool {
        let lead = if self.first_line {
            FIRST_LINE_HBLANK_LEAD
        } else {
            HBLANK_LEAD
        };
        let lead = (lead as i16 + skew) as u16;
        self.mode == Mode::Drawing
            && self.drawing.ends_within(lead + 1)
            && self.dots_until_done(lead + 1, for_interrupt) <= lead
    }

    fn starting(&self) -> bool {
        self.first_line && self.mode == Mode::HBlank && self.dot < OAM_SCAN_DOTS
    }

    // What reads as mode 0 before the first line's mode 3 is not an HBlank, nor what does once
    // the line's matches end. Line 143's lasts until VBlank is requested.
    fn hblank_source(&self, skew: Skew) -> bool {
        let ended = if self.ly + 1 == VBLANK_LINE {
            self.dot >= LINE_IRQ_DOT
        } else {
            self.dot as i16 + skew.mode_0_end >= MATCH_END_DOT as i16
        };
        (self.mode == Mode::HBlank && !self.starting() && !ended)
            || self.mode_3_ending(skew.mode_0_start, true)
    }

    // STAT reads a change half a dot after the dot it is tied to: a double speed read, taken a
    // dot early, sees it on that dot and any other a dot later.
    fn read_follows(&self, request_dot: u16) -> bool {
        self.enabled() && self.dot >= request_dot + !self.double_speed as u16
    }

    fn read_mode(&self) -> Mode {
        let first_line_mode_3 = MODE_3_READ_DOT + FIRST_LINE_MODE_3_READ_LAG;
        match self.mode {
            _ if self.ly == LINES - 1 && self.read_follows(MATCH_END_DOT) => Mode::OamScan,
            // Line 153 reads as mode 0 once its matches end, a dot after it closes OAM.
            _ if self.ly == LINES - 1 && self.dot >= MATCH_END_DOT => Mode::HBlank,
            Mode::HBlank if self.starting() && self.read_follows(first_line_mode_3) => {
                Mode::Drawing
            }
            Mode::HBlank if self.ly + 1 == VBLANK_LINE && self.read_follows(LINE_IRQ_DOT) => {
                Mode::VBlank
            }
            Mode::HBlank if self.ending_line() && self.read_follows(MATCH_END_DOT) => Mode::OamScan,
            Mode::OamScan if self.read_follows(MODE_3_READ_DOT) => Mode::Drawing,
            Mode::Drawing if self.hblank_begun(0) => Mode::HBlank,
            mode => mode,
        }
    }

    fn read_coincidence(&self) -> bool {
        let lag = !self.double_speed as i16;
        self.coincidence || (self.enabled() && self.next_ly_requested(lag))
    }

    // Whether LY=LYC is requested for the line to come, `lag` dots on.
    fn next_ly_requested(&self, lag: i16) -> bool {
        let dot = if self.ly == LINES - 1 {
            LAST_LINE_LY_DOTS + 1
        } else {
            LINE_IRQ_DOT
        };
        self.dot as i16 >= dot as i16 + lag && (self.ly + 1) % LINES == self.lyc_compared
    }

    fn requesting(&self, line: u8) -> bool {
        self.ly + 1 == line && self.dot >= LINE_IRQ_DOT
    }

    // The mode 2 source leads into a line and is down again a dot before it. Into line 144 it
    // gives way to mode 1's as VBlank is requested.
    fn oam_source(&self) -> bool {
        let to_vblank =
            self.ly + 1 == VBLANK_LINE && (NEXT_LINE_DOT..LINE_IRQ_DOT).contains(&self.dot);
        let leading = self.ending_line() || self.requesting(LINES);
        (leading && self.dot < MODE_2_SOURCE_END_DOT) || to_vblank
    }

    // LY as the LY=LYC comparator has it, which is none between one line's and the next's.
    fn compared_ly(&self, skew: Skew) -> Option<u8> {
        let seen = self.dot as i16 + skew.flag;
        if self.ly == LINES - 1 {
            return match self.dot {
                // No run has a DMG's write on this dot; it is left as the PPU has it.
                dot if (if self.cgb { seen } else { dot as i16 }) < LAST_LINE_LY_DOTS as i16 => {
                    Some(self.ly)
                }
                dot if dot < LAST_LINE_LY_DOTS + 4 => None,
                _ => Some(0),
            };
        }
        // LY=LYC drops a dot after LY reads the next line.
        let dropped = seen >= MATCH_END_DOT as i16;
        (!dropped).then_some(self.ly)
    }

    fn compare_lyc(&mut self, lyc: u8) {
        if self.slow_cgb() && self.enabled() && lyc != self.lyc_compared {
            self.lyc_before = Some(self.lyc_compared);
        }
        self.lyc_compared = lyc;
    }

    fn matches_lyc(&self, skew: Skew) -> bool {
        self.compared_ly(skew)
            .is_some_and(|ly| ly == self.lyc_compared || Some(ly) == self.lyc_before)
    }

    // With the LCD off, the LY=LYC flag and the STAT line keep their last values, so turning it
    // back on raises an interrupt only if the line was low (mooneye stat_lyc_onoff).
    fn update_stat_line(&mut self, skew: Skew) -> u8 {
        if !self.enabled() {
            return 0;
        }
        // Away from the line LYC names and the one before it nothing matches or is requested,
        // and with no mode's source on the line is down.
        let next = if self.ly == LINES - 1 { 0 } else { self.ly + 1 };
        let near =
            self.lyc_compared == self.ly || self.lyc_compared == next || self.lyc_before.is_some();
        if !near && self.stat & 0x38 == 0 {
            #[cfg(any(debug_assertions, test))]
            {
                let requested = self.next_ly_requested(-skew.next_ly);
                assert!(!self.matches_lyc(skew) && !requested, "LYC is near");
            }
            self.coincidence = false;
            self.stat_line = false;
            return 0;
        }
        self.coincidence = self.matches_lyc(skew);
        let handed_over = self.dot == MATCH_END_DOT
            && self.lyc_handed_over
            && self.ly != LINES - 1
            && self.ly + 1 == self.lyc_compared;
        let lyc_requested = self.next_ly_requested(-skew.next_ly) || handed_over;
        let ended =
            self.ly == LINES - 1 && self.dot as i16 + skew.mode_1_end >= LINE_IRQ_DOT as i16;
        let vblank = (self.mode == Mode::VBlank && !ended) || self.requesting(VBLANK_LINE);
        let line = (self.stat & 0x40 != 0 && (self.coincidence || lyc_requested))
            || (self.stat & 0x08 != 0 && self.hblank_source(skew))
            || (self.stat & 0x10 != 0 && vblank)
            || (self.stat & 0x20 != 0 && self.oam_source());
        let rising = line && !self.stat_line;
        self.stat_line = line;
        if rising { INT_STAT } else { 0 }
    }

    /// Advances `dots` dots; returns interrupt request bits.
    pub fn tick(&mut self, dots: u16) -> u8 {
        if !self.enabled() {
            return 0;
        }
        let mut interrupts = 0;
        for _ in 0..dots {
            if self.held_dots > 0 {
                self.held_dots -= 1;
            } else if self.idle() {
                self.pass_idle_dot();
            } else {
                interrupts |= self.step(SETTLED);
            }
        }
        interrupts
    }

    /// Advances many dots with nothing reaching the PPU between them, the idle ones together.
    pub fn run(&mut self, mut dots: u32) -> u8 {
        if !self.enabled() {
            return 0;
        }
        let mut interrupts = 0;
        while dots > 0 {
            // Where a line's plain steps can begin, they are asked for ahead of its idle dots.
            let under = dots.min(LINE_CLOCK_DOTS as u32) as u16;
            let at_steps = matches!(
                (self.mode, self.dot),
                (Mode::OamScan, OAM_SCAN_LAST) | (Mode::HBlank, NEXT_LINE_DOT)
            );
            let steps = if at_steps && self.held_dots == 0 {
                self.plain_steps().filter(|&steps| steps as u32 <= dots)
            } else {
                None
            };
            if let Some(steps) = steps {
                self.pass_plain_steps(steps);
                dots -= steps as u32;
            } else if self.held_dots > 0 {
                self.held_dots -= 1;
                dots -= 1;
            } else if self.idle() {
                // Mode 3's idle dots outlast the count of them, which is a least.
                let idle = if self.mode == Mode::Drawing {
                    self.pass_idle_drawing(dots.min(DOTS_PER_LINE as u32) as u16)
                } else {
                    let idle = (self.idle_dots as u32).min(dots) as u16;
                    self.pass_idle_dots(idle);
                    idle
                };
                dots -= idle as u32;
            } else if self.mode == Mode::Drawing && self.ends_plainly() {
                dots -= self.pass_drawing_end(dots.min(WIDTH as u32) as u16) as u32;
            } else if let Some(rise) = self.pass_end_under_source(under, self.oam_held) {
                interrupts |= if rise == 0 { 0 } else { INT_STAT };
                dots -= under as u32;
            } else if let Some(steps) = self.plain_steps().filter(|&steps| steps as u32 <= dots) {
                self.pass_plain_steps(steps);
                dots -= steps as u32;
            } else {
                interrupts |= self.step(SETTLED);
                dots -= 1;
            }
        }
        interrupts
    }

    // How many dots from this one on do only what `take_plain_steps` does with them, if any:
    // the scan's last, with mode 1's and mode 2's sources of the STAT line off, or the five from
    // a line's `NEXT_LINE_DOT` to the next line's first where `plain_end` holds and LY=LYC has no
    // match around.
    fn plain_steps(&self) -> Option<u16> {
        if !self.line_settled() || self.stat & 0x10 != 0 {
            return None;
        }
        let far = self.lyc_compared != self.ly && self.lyc_compared != self.ly + 1;
        match self.mode {
            Mode::OamScan if self.dot == OAM_SCAN_DOTS - 1 => Some(1),
            Mode::HBlank
                if self.dot == NEXT_LINE_DOT && !self.first_line && self.plain_end() && far =>
            {
                Some(DOTS_PER_LINE - NEXT_LINE_DOT)
            }
            _ => None,
        }
    }

    // Steps through them as one.
    fn take_plain_steps(&mut self) {
        self.idle_dots = 0;
        if self.mode == Mode::OamScan {
            self.start_drawing();
            self.dot += 1;
            return;
        }
        // The line's matches end and settle with none to hand over, mode 0's source falls with
        // them, and the next line begins.
        self.lyc_handed_over = self.coincidence;
        if self.stat & 0x28 != 0 {
            self.stat_line = false;
        }
        self.dot = 0;
        self.next_line();
        if !self.cgb && self.lcdc & 0x20 != 0 && self.ly == self.wy {
            self.window_y_reached = true;
        }
    }

    fn pass_plain_steps(&mut self, steps: u16) {
        if !cfg!(any(debug_assertions, test)) {
            let _ = steps;
            return self.take_plain_steps();
        }
        #[cfg(any(debug_assertions, test))]
        {
            // What a step changes on these dots is small enough to put back by hand.
            let before = (self.dot, self.ly, self.mode, self.first_line);
            let matches = (self.lyc_handed_over, self.coincidence, self.stat_line);
            let window = (self.window_y_reached, self.window_line, self.window_drawn);
            let (scanned, drawing, asked) = (self.scanned, self.drawing_now(), self.hdma_asked);
            // Lines are seen and rest as before, so that both take a timeline up alike.
            let seen = self.timelines.seen();
            let resting: Vec<u8> = self.drawn.iter().map(|line| line.resting).collect();
            self.take_plain_steps();
            let together = (self.line_state(), self.scanned, self.drawing_now());
            (self.dot, self.ly, self.mode, self.first_line) = before;
            (self.lyc_handed_over, self.coincidence, self.stat_line) = matches;
            (self.window_y_reached, self.window_line, self.window_drawn) = window;
            (self.scanned, (self.drawing, self.plan), self.hdma_asked) = (scanned, drawing, asked);
            self.timelines.see(seen);
            for (line, resting) in self.drawn.iter_mut().zip(resting) {
                line.resting = resting;
            }
            for _ in 0..steps {
                let raised = self.step(SETTLED);
                assert!(raised == 0, "an interrupt in a plain step");
            }
            let each = (self.line_state(), self.scanned, self.drawing_now());
            assert!(each == together, "plain steps passed together differ");
        }
    }

    // Whether mode 3 has only its last pixels to put out, plain ones all queued, and nothing
    // goes by its end but HBlank DMA's request and the mode: mode 0's source is off, or the
    // only one on and up already.
    fn ends_plainly(&self) -> bool {
        let risen = || self.stat & 0x70 == 0 && self.stat_line && self.hblank_source(SETTLED);
        !self.palette_glitch_fresh
            && (self.stat & 0x08 == 0 || risen())
            && self.line_settled()
            && self.dot + self.drawing.pixels_left() < NEXT_LINE_DOT - 1
            && self.queued_to_end()
    }

    // Steps through up to `dots` of the dots of such an end as one; how many.
    fn pass_drawing_end(&mut self, dots: u16) -> u16 {
        if !cfg!(any(debug_assertions, test)) {
            let passed = self.draw_end(dots);
            if self.stat & 0x08 != 0 {
                self.coincidence = self.matches_lyc(SETTLED);
            }
            return passed;
        }
        #[cfg(any(debug_assertions, test))]
        {
            let row = self.ly as usize * WIDTH..(self.ly as usize + 1) * WIDTH;
            let before = (self.drawing_now(), self.back[row.clone()].to_vec());
            let line = (self.dot, self.mode, self.hdma_asked, self.mode3_end);
            let window = (self.window_line, self.window_drawn);
            let passed = self.draw_end(dots);
            if self.stat & 0x08 != 0 {
                self.coincidence = self.matches_lyc(SETTLED);
            }
            let together = (self.drawing_now(), self.back[row.clone()].to_vec());
            let end = self.line_state();
            (self.drawing, self.plan) = before.0;
            self.back[row.clone()].copy_from_slice(&before.1);
            (self.dot, self.mode, self.hdma_asked, self.mode3_end) = line;
            (self.window_line, self.window_drawn) = window;
            for _ in 0..passed {
                let raised = self.step(SETTLED);
                assert!(raised == 0, "an interrupt as mode 3 ends plainly");
            }
            assert!(
                self.line_state() == end && self.drawing_now() == together.0,
                "mode 3's end passed together differs"
            );
            assert!(
                self.back[row] == together.1[..],
                "pixels passed together differ"
            );
            return passed;
        }
        #[allow(unreachable_code)]
        0
    }

    // Whether a cycle's `dots` dots are mode 3's plain last ones, and its HBlank's first if it
    // ends among them, with mode 0's source of the STAT line the only one on and nothing else
    // of the line's to go by.
    fn ends_under_source(&self, dots: u16, oam_held: bool) -> bool {
        let settled = self.oam_held == oam_held && !self.tall_scan && !self.tile_select_changing;
        settled
            && self.enabled()
            && self.held_dots == 0
            && self.mode == Mode::Drawing
            && !self.first_line
            && !self.palette_glitch_fresh
            && self.stat & 0x78 == 0x08
            && self.line_settled()
            && self.dot + self.drawing.pixels_left().max(dots) < NEXT_LINE_DOT - 1
            && !self.last_pixel_window()
            && self.queued_to_end()
    }

    /// Passes a cycle's dots as one if `ends_under_source` holds for them: the dot of the cycle,
    /// from 1, on which the STAT interrupt is requested, 0 if on none.
    pub fn pass_end_under_source(&mut self, dots: u16, oam_held: bool) -> Option<u16> {
        if !self.ends_under_source(dots, oam_held) {
            return None;
        }
        if !cfg!(any(debug_assertions, test)) {
            return Some(self.end_under_source(dots));
        }
        #[cfg(any(debug_assertions, test))]
        {
            let row = self.ly as usize * WIDTH..(self.ly as usize + 1) * WIDTH;
            let before = (self.drawing_now(), self.back[row.clone()].to_vec());
            let line = (self.dot, self.mode, self.hdma_asked, self.mode3_end);
            let window = (self.window_line, self.window_drawn);
            let matches = (self.stat_line, self.coincidence);
            let rise = self.end_under_source(dots);
            let together = (self.drawing_now(), self.back[row.clone()].to_vec());
            let end = (self.line_state(), self.hdma_asked, self.mode3_end);
            let window_end = (self.window_line, self.window_drawn);
            (self.drawing, self.plan) = before.0;
            self.back[row.clone()].copy_from_slice(&before.1);
            (self.dot, self.mode, self.hdma_asked, self.mode3_end) = line;
            (self.window_line, self.window_drawn) = window;
            (self.stat_line, self.coincidence) = matches;
            let mut risen = 0;
            for dot in 1..=dots {
                let raised = self.step(SETTLED);
                assert!(raised & !INT_STAT == 0 && (raised == 0 || risen == 0));
                if raised != 0 {
                    risen = dot;
                }
            }
            assert!(risen == rise, "the STAT line rises on another dot");
            assert!(
                (self.line_state(), self.hdma_asked, self.mode3_end) == end
                    && (self.window_line, self.window_drawn) == window_end
                    && self.drawing_now() == together.0,
                "mode 3's end under its source passed together differs"
            );
            assert!(
                self.back[row] == together.1[..],
                "pixels passed together differ"
            );
            return Some(rise);
        }
        #[allow(unreachable_code)]
        None
    }

    fn end_under_source(&mut self, dots: u16) -> u16 {
        // The line is up from the dot that leaves the lead's pixels, through the HBlank.
        let up_from = self
            .drawing
            .pixels_left()
            .saturating_sub(HBLANK_LEAD)
            .max(1);
        let drawn = self.draw_end(dots);
        self.dot += dots - drawn;
        self.coincidence = self.matches_lyc(SETTLED);
        if up_from > dots {
            self.stat_line = false;
            return 0;
        }
        let rises = up_from > 1 || !self.stat_line;
        self.stat_line = true;
        if rises { up_from } else { 0 }
    }

    fn draw_end(&mut self, dots: u16) -> u16 {
        let left = self.drawing.pixels_left();
        let passed = dots.min(left);
        if self.plan.is_some() {
            let drawn = self.pass_plan(passed, u8::MAX);
            debug_assert!(drawn == passed, "a planned pixel queued did not leave");
            return self.drawn_to_end(left, passed);
        }
        let regs = Regs {
            lcdc: self.lcdc,
            scx: self.scx,
            scy: self.scy,
            wx: self.wx,
            ly: self.ly,
            cgb: self.cgb,
            compatible: self.compatible,
            slow_cgb: self.cgb && !self.double_speed,
            double_speed: self.double_speed,
            first_line: self.first_line,
            window_y_reached: self.window_y_reached,
            tile_select_changing: self.tile_select_changing,
            vram: &self.vram,
        };
        // A CGB's few pixels with no object over them need no more than the palettes.
        let plain = self.cgb && !self.compatible && {
            let (palettes, row) = (&self.bg_palettes, self.ly as usize * WIDTH);
            let back = &mut self.back;
            self.drawing.queued_dots(&regs, passed, |x, bg| {
                back[row + x] = palettes.color(bg.palette(), bg.color());
            })
        };
        if plain {
            return self.drawn_to_end(left, passed);
        }
        let mixer = Mixer {
            lcdc: self.lcdc,
            bgp: self.bgp,
            obp0: self.obp0,
            obp1: self.obp1,
            bg_palettes: &self.bg_palettes,
            obj_palettes: &self.obj_palettes,
        };
        let shown = self.lcdc & 0x01 != 0;
        let shades =
            [0, 1, 2, 3].map(|color| (self.bgp >> (if shown { color } else { 0 } * 2) & 3) as u16);
        let mut line = MixedLine {
            shades,
            tile_rows: &mut self.tile_rows,
            one_palette: false,
            row: &mut self.back[self.ly as usize * WIDTH..(self.ly as usize + 1) * WIDTH],
            cgb: self.cgb,
            compatible: self.compatible,
            mixer,
        };
        let drawn = self.drawing.plain_dots(&regs, passed, passed, &mut line);
        debug_assert!(drawn == passed, "a pixel queued did not leave");
        self.drawn_to_end(left, passed)
    }

    // What `draw_end` leaves after `passed` of the `left` pixels have gone.
    fn drawn_to_end(&mut self, left: u16, passed: u16) -> u16 {
        self.idle_dots = 0;
        self.dot += passed;
        // HBlank DMA is asked for with the last pixel to go.
        self.hdma_asked |= left - passed <= 1;
        if left == passed {
            self.mode = Mode::HBlank;
            self.mode3_end = self.dot;
            self.window_line = self.drawing.window_line;
            self.window_drawn = self.drawing.window_drawn;
        }
        passed
    }

    // Passes mode 3's idle dots from this one on, `dots` of them at most; how many.
    fn pass_idle_drawing(&mut self, dots: u16) -> u16 {
        if !cfg!(any(debug_assertions, test)) {
            return self.draw_idle_dots(dots);
        }
        #[cfg(any(debug_assertions, test))]
        {
            let row = self.ly as usize * WIDTH..(self.ly as usize + 1) * WIDTH;
            let before = (self.drawing_now(), self.back[row.clone()].to_vec());
            let (dot, fresh) = (self.dot, self.palette_glitch_fresh);
            let passed = self.draw_idle_dots(dots);
            let together = (self.drawing_now(), self.back[row.clone()].to_vec());
            let compared = self.as_run(before.0.1.is_some());
            let end = (self.dot, self.palette_glitch_fresh);
            assert!(self.mode == Mode::Drawing && !self.palette_glitch_live);
            (self.drawing, self.plan) = before.0;
            self.back[row.clone()].copy_from_slice(&before.1);
            (self.dot, self.palette_glitch_fresh) = (dot, fresh);
            self.idle_dots = 0;
            for _ in 0..passed {
                assert!(self.idle(), "a dot passed that is not idle");
                self.pass_idle_dot();
            }
            let each = (self.dot, self.palette_glitch_fresh);
            assert!(
                each == end && self.drawing_now() == compared.0,
                "mode 3 passed together differs"
            );
            assert!(
                self.back[row.clone()] == compared.1[..],
                "pixels passed together differ"
            );
            (self.drawing, self.plan) = together.0;
            self.back[row].copy_from_slice(&together.1);
            self.idle_dots = 0;
            return passed;
        }
        #[allow(unreachable_code)]
        0
    }

    // Whether a step on this dot would only move on to the next, in a scan look at an entry and
    // in mode 3 draw. It takes the STAT line as up to date: what changes one of its sources
    // outside a step must end in `update_stat_line` or leave something `idle_span` tests.
    fn idle(&mut self) -> bool {
        self.idle_next(1)
    }

    fn idle_next(&mut self, dots: u16) -> bool {
        #[cfg(any(debug_assertions, test))]
        assert!(self.idle_dots <= self.idle_span(), "a stale idle span");
        if self.idle_dots < dots {
            self.idle_dots = self.idle_span();
        }
        self.idle_dots >= dots
    }

    // How many dots from this one on are such dots, at the least. What changes anything this
    // reads, but for passing those dots, must clear `idle_dots`.
    fn idle_span(&self) -> u16 {
        if !self.line_settled() {
            return 0;
        }
        let to_line_events = (NEXT_LINE_DOT - 1).saturating_sub(self.dot);
        match self.mode {
            Mode::HBlank if self.first_line => 0,
            // Mode 2's source rises as the dot before the line's end passes and falls on the
            // line's last dot.
            Mode::HBlank if self.plain_end() && self.stat & 0x20 != 0 => match self.dot {
                dot if dot < NEXT_LINE_DOT => NEXT_LINE_DOT - 1 - dot,
                dot if dot >= LINE_IRQ_DOT => (MODE_2_SOURCE_END_DOT - 1).saturating_sub(dot),
                _ => 0,
            },
            Mode::HBlank if self.plain_end() => match self.dot {
                dot if dot < NEXT_LINE_DOT => NEXT_LINE_DOT - dot,
                dot if dot >= LINE_IRQ_DOT => DOTS_PER_LINE - 1 - dot,
                _ => 0,
            },
            Mode::VBlank if self.ly == LINES - 1 && self.dot < LAST_LINE_IDLE_DOT => 0,
            Mode::HBlank | Mode::VBlank => to_line_events,
            Mode::OamScan => (OAM_SCAN_DOTS - 1).saturating_sub(self.dot),
            // A pixel leaves in a dot at most. Mode 0's source, if it is on, goes by the end of
            // mode 3 some dots ahead of it; HBlank DMA is asked for with the last pixel to go.
            Mode::Drawing => {
                let lead = if self.stat & 0x08 != 0 {
                    HBLANK_LEAD + 1
                } else {
                    2
                };
                let pixels = self.drawing.pixels_left().saturating_sub(lead);
                pixels.min(to_line_events)
            }
        }
    }

    // Whether nothing of the line's matches or the window's Y condition is still to settle.
    fn line_settled(&self) -> bool {
        !self.line_unsettled
            && self.lyc_before.is_none()
            && self.lyc == self.lyc_compared
            && (self.window_y_reached || self.lcdc & 0x20 == 0 || self.ly != self.wy)
    }

    // Whether a visible line's end, in its HBlank, is the work of three dots only: the two its
    // matches end and settle on, and its last. So it is with mode 1's source of the STAT line
    // off, and LY=LYC's too unless the line has no match around: mode 0's falls on the dot the
    // matches settle on, and mode 2's, risen as the end began, on the last. A CGB can meet the
    // next line's WY among the other dots.
    fn plain_end(&self) -> bool {
        let meeting_wy =
            self.cgb && self.lcdc & 0x20 != 0 && !self.window_y_reached && self.ly + 1 == self.wy;
        let matching = self.lyc_compared == self.ly || self.lyc_compared == self.ly + 1;
        let sources_off = self.stat & 0x10 == 0 && (self.stat & 0x40 == 0 || !matching);
        sources_off && self.ly + 1 < VBLANK_LINE && !meeting_wy
    }

    /// Whether the next `dots` dots pass with nothing for the machine to see or do between
    /// them, DMA holding OAM or not as it did.
    pub fn idle_for(&mut self, dots: u16, oam_held: bool) -> bool {
        let settled = self.oam_held == oam_held && !self.tall_scan && !self.tile_select_changing;
        settled && self.held_dots == 0 && (!self.enabled() || self.idle_next(dots))
    }

    /// The same outside mode 3, whose dots alone read the scroll registers.
    pub fn idle_between_lines(&mut self, dots: u16, oam_held: bool) -> bool {
        self.mode != Mode::Drawing && self.idle_for(dots, oam_held)
    }

    /// How many dots from this one on pass with no interrupt requested, while nothing reaches
    /// the PPU and DMA holds OAM throughout or stays off it, as `oam_held` says; and the line
    /// whose STAT line is sure to rise on the dot after them, if one is, with the count
    /// of its dots that one is.
    pub fn quiet_dots(&mut self, oam_held: bool) -> (u32, Option<(u8, u16)>) {
        if !self.idle_for(0, oam_held) {
            return (0, None);
        }
        if !self.enabled() {
            return (u32::MAX, None);
        }
        // The count kept of idle dots is a least, which mode 3's dots without a pixel leave low.
        self.idle_dots = self.idle_span();
        let idle = self.idle_dots as u32;
        let settled = !self.first_line
            && !self.line_unsettled
            && self.lyc_before.is_none()
            && self.lyc == self.lyc_compared;
        if !settled {
            return (idle, None);
        }
        const LINE: u32 = DOTS_PER_LINE as u32;
        const FRAME: u32 = LINES as u32 * LINE;
        let (dot, now) = (self.dot as u32, self.ly as u32 * LINE + self.dot as u32);
        // Dots to the first of `length` dots from a line's dot on, none from within them.
        let ahead = |line: u32, dot: u32, length: u32| {
            let to = (line * LINE + dot + FRAME - now) % FRAME;
            if to + length > FRAME { 0 } else { to }
        };
        // Line 144's own interrupt is requested as the dot before its line reaches
        // `LINE_IRQ_DOT`. Each source of the STAT line can raise it only within some dots,
        // taken here with room to spare: LY=LYC as the line before its own ends, mode 1's as
        // line 144 comes, mode 2's as each line ends, mode 0's as mode 3 does.
        let last = VBLANK_LINE as u32 - 1;
        let mut quiet = ahead(last, LINE_IRQ_DOT as u32 - 1, 1);
        let mut rise = None;
        // A match is requested as the line before its own ends and stands until its own does;
        // line 0's is requested some dots into line 153.
        if self.stat & 0x40 != 0 && self.lyc_compared < LINES {
            let (line, dots) = match self.lyc_compared as u32 {
                0 => (LINES as u32 - 2, LINE + 32),
                lyc => (lyc - 1, 32),
            };
            let before = ahead(line, LINE - 11, dots);
            if self.stat & 0x78 == 0x40 && before > 0 {
                let (line, rise_dot) = match self.lyc_compared {
                    0 => (LINES - 1, LAST_LINE_LY_DOTS + 1),
                    lyc => (lyc - 1, LINE_IRQ_DOT),
                };
                let to_rise = ahead(line as u32, rise_dot as u32 - 1, 1);
                // No other request may come in the rest of the cycle the match rises in.
                if to_rise >= idle && to_rise + DOTS_PER_CYCLE <= quiet {
                    rise = Some((line, rise_dot));
                }
                quiet = quiet.min(to_rise);
            } else {
                quiet = quiet.min(before);
            }
        }
        if self.stat & 0x10 != 0 {
            quiet = quiet.min(ahead(last, LINE - 11, 32));
        }
        if self.stat & 0x78 == 0x20 {
            let (line, rise_dot) = mode_2_rise_after(self.ly, self.dot);
            let to_rise = ahead(line as u32, rise_dot as u32 - 1, 1);
            // No other request may come in the rest of the cycle the source rises in.
            if to_rise >= idle && to_rise + DOTS_PER_CYCLE <= quiet {
                rise = Some((line, rise_dot));
            }
            quiet = quiet.min(to_rise);
        } else if self.stat & 0x20 != 0 {
            quiet = quiet.min((LINE - 12).saturating_sub(dot));
        }
        if self.stat & 0x08 != 0 {
            let drawn = self.drawn_before_rise(0, false);
            let next = self.ly + 1;
            let to_next = || LINE - dot + OAM_SCAN_DOTS as u32 + self.drawn_before_rise(next, true);
            let on_next = |to_next: u32| self.rise_sure(next).then_some((to_next, next));
            // The dots the source cannot rise in, and those it is sure to rise after on a line.
            let (to_rise, sure) = match self.mode {
                // Up already, the source stays up through the line's HBlank.
                Mode::Drawing if self.hblank_source(SETTLED) => (to_next(), on_next(to_next())),
                // With the rest of the line's pixels queued, the idle dots end where it rises.
                Mode::Drawing => {
                    let queued = !self.stat_line && self.ends_under_source(1, oam_held);
                    (0, queued.then_some((idle, self.ly)))
                }
                Mode::OamScan => {
                    let to_rise =
                        OAM_SCAN_DOTS as u32 - dot + self.drawn_before_rise(self.ly, false);
                    let sure = self.scanned.is_empty() && self.rise_sure(self.ly);
                    (to_rise, sure.then_some((to_rise, self.ly)))
                }
                Mode::HBlank => (to_next(), on_next(to_next())),
                Mode::VBlank => (LINE - dot + OAM_SCAN_DOTS as u32 + drawn, None),
            };
            rise = sure
                .filter(|&(dots, _)| (idle..quiet).contains(&dots))
                .map(|(dots, line)| (line, ((dot + dots) % LINE) as u16 + 1));
            quiet = quiet.min(to_rise);
        }
        (quiet.max(idle), rise)
    }

    /// The same from the dot after the one STAT was requested on, `line`'s `dot`th, as
    /// `quiet_dots` said it was sure to, nothing having reached the PPU since.
    pub fn quiet_dots_after_rise(&self, line: u8, dot: u16) -> (u32, Option<(u8, u16)>) {
        const LINE: u32 = DOTS_PER_LINE as u32;
        if self.stat & 0x78 == 0x20 || self.stat & 0x78 == 0x40 {
            const FRAME: u32 = LINES as u32 * LINE;
            let now = line as u32 * LINE + dot as u32;
            let to = |line: u8, dot: u16| (line as u32 * LINE + dot as u32 + FRAME - now) % FRAME;
            let to_vblank = to(VBLANK_LINE - 1, LINE_IRQ_DOT - 1);
            // A match's source rises again a frame on.
            if self.stat & 0x40 != 0 {
                return (to_vblank, None);
            }
            let (line, rise_dot) = mode_2_rise_after(line, dot);
            let to_rise = to(line, rise_dot - 1);
            let sure = to_rise + DOTS_PER_CYCLE <= to_vblank;
            return (to_vblank.min(to_rise), sure.then_some((line, rise_dot)));
        }
        let lines = (VBLANK_LINE - 1 - line) as u32;
        let to_vblank = lines * LINE + (LINE_IRQ_DOT - 1 - dot) as u32;
        let drawn = OAM_SCAN_DOTS as u32 + self.drawn_before_rise(line + 1, true);
        let to_rise = LINE - dot as u32 + drawn;
        let sure = to_rise < to_vblank && self.rise_sure(line + 1);
        (
            to_vblank.min(to_rise),
            sure.then_some((line + 1, drawn as u16 + 1)),
        )
    }

    // Whether mode 0's source requests STAT on `line` as soon as `drawn_before_rise` says it
    // can, while nothing reaches the PPU: alone on the STAT line, with neither a window nor an
    // object to hold the line's pixels up. Not on line 0, which that gives a least for only.
    fn rise_sure(&self, line: u8) -> bool {
        self.stat & 0x78 == 0x08
            && self.window_out(line)
            && (1..VBLANK_LINE).contains(&line)
            && !self.oam_held
            && self.objects_on(line).0 == 0
    }

    // How many dots at the least a line of this frame's mode 3 lasts before mode 0's source can
    // rise, while nothing reaches the PPU; for line 0, one of any frame. `unscanned` if the
    // line's scan is still to begin: OAM as it is then says which objects it takes, as it does
    // for the entries left to a scan under way.
    fn drawn_before_rise(&self, line: u8, unscanned: bool) -> u32 {
        // It leaves the lead's pixels no sooner than its start and a dot for each other. With
        // no window to come in at its first pixel, it first drops a pixel a dot for SCX's low
        // bits.
        let no_window = self.wx > 7 || (line != 0 && self.window_out(line));
        let dropped = if no_window || self.lcdc & 0x20 == 0 {
            self.scx & 7
        } else {
            0
        };
        let drawn =
            (drawing::STARTUP_DOTS + WIDTH as u16 - HBLANK_LEAD - 1) as u32 + dropped as u32;
        if line == 0 {
            return drawn;
        }
        // A window whose Y condition this frame has met starts past the first pixel on each
        // line left of it, and fetches its first tile for six dots with no pixel leaving. Each
        // object fetched well ahead of the line's end holds it up six dots or more.
        let starts =
            self.lcdc & 0x20 != 0 && self.window_y_reached && (8..=WIDTH as u8).contains(&self.wx);
        let objects = if unscanned {
            self.objects_on(line).1
        } else if self.mode == Mode::OamScan && line == self.ly {
            self.objects_scanning()
        } else {
            0
        };
        drawn + if starts { 6 } else { 0 } + 6 * objects
    }

    // How many of the objects the scan under way ends with are fetched on the screen with
    // eight pixels or more still to leave, at the least.
    fn objects_scanning(&self) -> u32 {
        if self.oam_held || self.tall_scan || !(self.cgb || self.lcdc & 0x02 != 0) {
            return 0;
        }
        let fetched = |x: u8| u32::from((8..=WIDTH as u8).contains(&x));
        let taken: u32 = self.scanned.iter().map(|sprite| fetched(sprite.x)).sum();
        if self.objects_found_on(self.ly).0 == 0 {
            return taken;
        }
        let (line, height) = (self.ly + 16, sprite_height(self.lcdc));
        let mut room = MAX_SPRITES_PER_LINE.saturating_sub(self.scanned.len());
        let mut found = taken;
        let entries = self.oam.as_chunks::<4>().0;
        for &[y, x, ..] in &entries[(self.dot.div_ceil(2) as usize).min(entries.len())..] {
            if room > 0 && line.wrapping_sub(y) < height {
                room -= 1;
                found += fetched(x);
            }
        }
        found
    }

    // Whether no window can start on `line`, this one or one after it in the frame, while
    // nothing reaches the PPU: its Y condition is met on WY's line only.
    fn window_out(&self, line: u8) -> bool {
        self.lcdc & 0x20 == 0 || (!self.window_y_reached && !(self.ly..=line).contains(&self.wy))
    }

    // Of a line's objects, the first ten on it as the scan takes them with OAM as it is: how
    // many there are, and how many of them are fetched on the screen with eight pixels or more
    // still to leave. None while DMA holds OAM, which is a least only.
    fn objects_on(&self, line: u8) -> (u32, u32) {
        if line >= VBLANK_LINE || self.oam_held || !(self.cgb || self.lcdc & 0x02 != 0) {
            return (0, 0);
        }
        let (on_line, fetched) = self.objects_found_on(line);
        (on_line as u32, fetched as u32)
    }

    // The same of a visible line whatever stands before OAM or the fetches.
    fn objects_found_on(&self, line: u8) -> (u8, u8) {
        let count = || {
            let height = sprite_height(self.lcdc) as usize;
            let (mut on_line, mut fetched) =
                ([0u8; LINES as usize + 16], [0u8; LINES as usize + 16]);
            for &[y, x, ..] in self.oam.as_chunks::<4>().0 {
                let lines =
                    (y as usize).saturating_sub(16)..(y as usize + height).saturating_sub(16);
                for line in
                    lines.start.min(VBLANK_LINE as usize)..lines.end.min(VBLANK_LINE as usize)
                {
                    if (on_line[line] as usize) < MAX_SPRITES_PER_LINE {
                        on_line[line] += 1;
                        fetched[line] += u8::from((8..=WIDTH as u8).contains(&x));
                    }
                }
            }
            let mut found = [(0, 0); VBLANK_LINE as usize];
            for (line, found) in found.iter_mut().enumerate() {
                *found = (on_line[line], fetched[line]);
            }
            found
        };
        // Tests write OAM as they like.
        if cfg!(test) {
            return count()[line as usize];
        }
        let mut found = self.objects_found.borrow_mut();
        #[cfg(debug_assertions)]
        assert!(found.is_none_or(|found| found == count()), "stale objects");
        found.get_or_insert_with(count)[line as usize]
    }

    /// Forgets what was found of OAM's objects; OAM's bytes and LCDC's bits decide it.
    pub fn oam_changed(&self) {
        *self.objects_found.borrow_mut() = None;
    }

    /// Passes dots `idle_for` answered for.
    pub fn pass_idle_dots(&mut self, dots: u16) {
        if !self.enabled() {
            return;
        }
        if cfg!(any(debug_assertions, test)) {
            #[cfg(any(debug_assertions, test))]
            self.pass_idle_dots_checked(dots);
            return;
        }
        match self.mode {
            Mode::HBlank | Mode::VBlank => {}
            Mode::OamScan => return self.scan_idle_dots(dots),
            Mode::Drawing => {
                let passed = self.draw_idle_dots(dots);
                debug_assert!(passed == dots, "fewer idle dots than counted");
                return;
            }
        }
        self.dot += dots;
        self.idle_dots -= dots;
    }

    // The entries `scan_entry` would take on the even dots among the scan's next `dots`.
    fn scan_idle_dots(&mut self, dots: u16) {
        let slots = self.dot.div_ceil(2) as usize..(self.dot + dots).div_ceil(2) as usize;
        let height = if self.tall_scan {
            16
        } else {
            sprite_height(self.lcdc) as i16
        };
        // An entry is on the line if the line is less than its height below its top.
        let line = self.ly + 16;
        // A line OAM has no entry on is most lines.
        let none = self.oam_held || (!self.tall_scan && self.objects_found_on(self.ly).0 == 0);
        let slots = if none { 0..0 } else { slots };
        let first = slots.start;
        let entries = &self.oam.as_chunks::<4>().0[slots];
        let mut room = MAX_SPRITES_PER_LINE.saturating_sub(self.scanned.len());
        for (index, &[y, x, tile, attrs]) in entries.iter().enumerate() {
            if line.wrapping_sub(y) < height as u8 {
                if room == 0 {
                    break;
                }
                room -= 1;
                self.scanned.push(Sprite {
                    slot: (first + index) as u8,
                    y,
                    x,
                    tile,
                    attrs,
                    fetched: false,
                });
            }
        }
        self.dot += dots;
        self.idle_dots -= dots;
    }

    // Passes the dots one by one, each against a step, and the scan's and mode 3's again as
    // they pass together.
    #[cfg(any(debug_assertions, test))]
    fn pass_idle_dots_checked(&mut self, dots: u16) {
        if self.mode == Mode::OamScan {
            let before = (self.scanned, self.dot, self.idle_dots);
            self.scan_idle_dots(dots);
            let together = (self.scanned, self.dot, self.idle_dots);
            (self.scanned, self.dot, self.idle_dots) = before;
            (0..dots).for_each(|_| self.pass_idle_dot());
            let each = (self.scanned, self.dot, self.idle_dots);
            assert!(each == together, "a scan passed together differs");
            return;
        }
        if self.mode != Mode::Drawing {
            return (0..dots).for_each(|_| self.pass_idle_dot());
        }
        let row = self.ly as usize * WIDTH..(self.ly as usize + 1) * WIDTH;
        let before = (self.drawing_now(), self.back[row.clone()].to_vec());
        let (dot, idle_dots, fresh) = (self.dot, self.idle_dots, self.palette_glitch_fresh);
        let passed = self.draw_idle_dots(dots);
        assert!(passed == dots, "fewer idle dots than counted");
        let together = (self.drawing_now(), self.back[row.clone()].to_vec());
        let compared = self.as_run(before.0.1.is_some());
        let end = (self.dot, self.idle_dots, self.palette_glitch_fresh);
        assert!(self.mode == Mode::Drawing && !self.palette_glitch_live);
        (self.drawing, self.plan) = before.0;
        self.back[row.clone()].copy_from_slice(&before.1);
        (self.dot, self.idle_dots, self.palette_glitch_fresh) = (dot, idle_dots, fresh);
        (0..dots).for_each(|_| self.pass_idle_dot());
        let each = (self.dot, self.idle_dots, self.palette_glitch_fresh);
        assert!(
            each == end && self.drawing_now() == compared.0,
            "mode 3 passed together differs"
        );
        assert!(
            self.back[row.clone()] == compared.1[..],
            "pixels passed together differ"
        );
        (self.drawing, self.plan) = together.0;
        self.back[row].copy_from_slice(&together.1);
    }

    // Draws idle dots of mode 3, `dots` of them at most and as many as are idle, runs of plain
    // pixels a tile at a time; how many. Such a dot neither ends mode 3 nor comes within
    // HBlank DMA's lead of its end, nor of mode 0's source if that is on: `idle_span`'s count
    // of them falls no faster than they pass.
    fn draw_idle_dots(&mut self, dots: u16) -> u16 {
        let lead = if self.stat & 0x08 != 0 {
            HBLANK_LEAD + 1
        } else {
            2
        };
        let dots = dots.min((NEXT_LINE_DOT - 1).saturating_sub(self.dot));
        if dots == 0 || self.drawing.pixels_left() <= lead {
            return 0;
        }
        let line = &mut self.drawn[self.ly as usize];
        if self.plan.is_some() {
            line.resting = line.resting.saturating_sub(1);
            return self.pass_plan_idle(dots, lead);
        }
        if self.palette_glitch_fresh || line.resting > 0 {
            line.resting = line.resting.saturating_sub(1);
            if self.drawing.at_start() && self.plan_line() {
                return self.pass_plan_idle(dots, lead);
            }
            return self.draw_fresh(dots, lead);
        }
        let key = self.drawn_key(dots);
        if let Some(passed) = self.draw_again(&key) {
            return passed;
        }
        let before = self.drawing;
        let passed = self.draw_fresh(dots, lead);
        self.remember_drawn(key, before, passed);
        passed
    }

    // What a stretch of mode 3 from this dot goes by besides the drawing.
    fn drawn_key(&self, dots: u16) -> DrawnKey {
        DrawnKey {
            dot: self.dot,
            dots,
            regs: [
                self.lcdc,
                self.scx,
                self.scy,
                self.wx,
                self.stat & 0x08,
                self.bgp,
                self.obp0,
                self.obp1,
                self.window_y_reached as u8,
                self.tile_select_changing as u8,
                self.first_line as u8,
                self.double_speed as u8,
                self.compatible as u8,
            ],
            vram_changes: self.vram_changes,
            palettes: [self.bg_palettes.bytes, self.obj_palettes.bytes],
        }
    }

    // Draws the stretch again as this line last drew it from the same drawing under `key`, if it
    // did; how many dots it ran.
    #[inline(never)]
    fn draw_again(&mut self, key: &DrawnKey) -> Option<u16> {
        let line = &mut self.drawn[self.ly as usize];
        let found = line
            .stretches
            .iter()
            .flatten()
            .find(|drawn| drawn.key == *key && drawn.before == self.drawing);
        let Some(drawn) = found else {
            line.misses += 1;
            if line.misses >= DRAWN_MISSES {
                line.rest = line.rest.clamp(DRAWN_FIRST_REST, u8::MAX / 2) * 2;
                (line.misses, line.resting) = (0, line.rest);
            }
            return None;
        };
        let from = WIDTH - drawn.before.pixels_left() as usize;
        let to = WIDTH - drawn.after.pixels_left() as usize;
        let row = self.ly as usize * WIDTH;
        self.back[row + from..row + to].copy_from_slice(&drawn.pixels[from..to]);
        self.drawing = drawn.after;
        let passed = drawn.passed;
        (line.misses, line.rest) = (0, 0);
        self.dot += passed;
        self.idle_dots = self.idle_dots.saturating_sub(passed);
        Some(passed)
    }

    #[inline(never)]
    fn remember_drawn(&mut self, key: DrawnKey, before: Drawing, passed: u16) {
        let from = WIDTH - before.pixels_left() as usize;
        let to = WIDTH - self.drawing.pixels_left() as usize;
        let row = self.ly as usize * WIDTH;
        let pixels = &self.back[row + from..row + to];
        let line = &mut self.drawn[self.ly as usize];
        // A stretch from the same dot gives way, or the one written longer ago.
        let slot = line
            .stretches
            .iter()
            .position(|drawn| drawn.as_ref().is_some_and(|drawn| drawn.key.dot == key.dot))
            .unwrap_or_else(|| {
                line.older ^= 1;
                line.older as usize
            });
        let drawn = line.stretches[slot].get_or_insert_with(|| {
            Box::new(Drawn {
                key: key.clone(),
                before,
                after: before,
                passed: 0,
                pixels: [0; WIDTH],
            })
        });
        drawn.key = key;
        drawn.before = before;
        drawn.after = self.drawing;
        drawn.passed = passed;
        drawn.pixels[from..to].copy_from_slice(pixels);
    }

    // `draw_idle_dots` for dots that cannot be drawn again.
    #[inline(always)]
    fn draw_fresh(&mut self, dots: u16, lead: u16) -> u16 {
        let mut left = dots;
        // The dot after a palette write lands mixes its pixel with the old palette too.
        if self.palette_glitch_fresh {
            self.draw();
            left -= 1;
        }
        let regs = Regs {
            lcdc: self.lcdc,
            scx: self.scx,
            scy: self.scy,
            wx: self.wx,
            ly: self.ly,
            cgb: self.cgb,
            compatible: self.compatible,
            slow_cgb: self.cgb && !self.double_speed,
            double_speed: self.double_speed,
            first_line: self.first_line,
            window_y_reached: self.window_y_reached,
            tile_select_changing: self.tile_select_changing,
            vram: &self.vram,
        };
        let mixer = Mixer {
            lcdc: self.lcdc,
            bgp: self.bgp,
            obp0: self.obp0,
            obp1: self.obp1,
            bg_palettes: &self.bg_palettes,
            obj_palettes: &self.obj_palettes,
        };
        let shown = self.lcdc & 0x01 != 0;
        let shades =
            [0, 1, 2, 3].map(|color| (self.bgp >> (if shown { color } else { 0 } * 2) & 3) as u16);
        // A CGB without CGB support colours BGP's shades through its first palette.
        let one_palette = if self.compatible {
            let colors = shades.map(|shade| self.bg_palettes.color(0, shade as u8));
            self.tile_rows.stand_for(colors)
        } else {
            !self.cgb && self.tile_rows.stand_for(shades)
        };
        let mut line = MixedLine {
            shades,
            tile_rows: &mut self.tile_rows,
            one_palette,
            row: &mut self.back[self.ly as usize * WIDTH..(self.ly as usize + 1) * WIDTH],
            cgb: self.cgb,
            compatible: self.compatible,
            mixer,
        };
        while left > 0 {
            let pixels = self.drawing.pixels_left().saturating_sub(lead);
            if pixels == 0 {
                break;
            }
            let with_object = self.drawing.object_tile(&regs, left, pixels, &mut line);
            if with_object > 0 {
                left -= with_object;
                continue;
            }
            if self.drawing.waiting() {
                let waited = self.drawing.waiting_dots(&regs, left);
                left -= waited;
                if waited > 0 {
                    continue;
                }
            }
            let plain = self.drawing.plain_dots(&regs, left, pixels, &mut line);
            if plain == 0 {
                let started = self.drawing.window_start_dots(&regs, left);
                if started > 0 {
                    left -= started;
                    continue;
                }
                if let Some(pixel) = self.drawing.dot_not_plain(&regs) {
                    line.put(pixel);
                }
                left -= 1;
            }
            left -= plain;
        }
        let passed = dots - left;
        self.dot += passed;
        self.idle_dots = self.idle_dots.saturating_sub(passed);
        passed
    }

    fn pass_idle_dot(&mut self) {
        #[cfg(any(debug_assertions, test))]
        {
            let entries = self.scanned.len();
            let before = self.line_state();
            let idle_dots = self.idle_dots;
            let raised = self.step(SETTLED);
            self.idle_dots = idle_dots;
            let after = self.line_state();
            self.dot -= 1;
            self.scanned.truncate(entries);
            let passed = raised == 0 && after.0 == before.0 + 1 && after.1 == before.1;
            assert!(passed, "{before:?} is not idle");
            // The step has drawn the dot, which cannot be drawn again.
            if self.mode == Mode::Drawing {
                self.dot += 1;
                self.idle_dots -= 1;
                return;
            }
        }
        match self.mode {
            Mode::OamScan if self.dot.is_multiple_of(2) => self.scan_entry((self.dot / 2) as usize),
            Mode::Drawing => self.draw(),
            _ => {}
        }
        self.dot += 1;
        self.idle_dots -= 1;
    }

    // What a step can change besides the dot, the scan's entries and what mode 3 draws with.
    #[cfg(any(debug_assertions, test))]
    fn line_state(&self) -> (u16, impl PartialEq + std::fmt::Debug + use<>) {
        let line = (
            self.ly,
            self.mode,
            self.stat_line,
            self.coincidence,
            self.lyc_compared,
        );
        let flags = (
            self.lyc_before,
            self.lyc_handed_over,
            self.line_unsettled,
            self.first_line,
        );
        let window = (self.window_y_reached, self.window_line, self.window_drawn);
        let rest = (self.held_dots, self.hdma_asked, self.mode3_end);
        (self.dot, (line, flags, window, rest))
    }

    /// Advances the dot a write to STAT lands on. A DMG takes the write after the dot's line
    /// events and ahead of mode 0's source changing on it. A CGB takes it ahead of the dot: the
    /// line as it stood has mode 0's source a dot ahead, the value written finds what ends on
    /// the dot still up.
    pub fn tick_writing_stat(&mut self, value: u8) -> u8 {
        self.idle_dots = 0;
        if self.cgb {
            let found = if self.double_speed { AHEAD } else { FOUND };
            let interrupts = self.settle_line() | self.update_stat_line(found);
            self.stat = value & 0x78;
            if !self.enabled() {
                return self.stat_line_written(SETTLED);
            }
            let written = if self.double_speed {
                WRITTEN_DOUBLE_SPEED
            } else {
                WRITTEN
            };
            // Writing back what STAT holds changes nothing: the line ends as it stands.
            let raised = self.step(written) | self.settle_line_as(written);
            return interrupts | raised | self.update_stat_line(SETTLED);
        }
        let mut interrupts = if self.enabled() { self.step(BEHIND) } else { 0 };
        interrupts |= self.write_stat(value, BEHIND);
        interrupts | self.update_stat_line(SETTLED)
    }

    fn write_stat(&mut self, value: u8, skew: Skew) -> u8 {
        // A DMG enables every source for a moment as STAT is written.
        let glitch = if self.cgb {
            0
        } else {
            self.stat = 0x78;
            self.stat_line_written(skew)
        };
        self.stat = value & 0x78;
        glitch | self.stat_line_written(skew)
    }

    // Only a STAT write moves the line with the LCD off, by the LY=LYC flag as it was left.
    fn stat_line_written(&mut self, skew: Skew) -> u8 {
        if self.enabled() {
            return self.update_stat_line(skew);
        }
        let line = self.stat & 0x40 != 0 && self.coincidence;
        let rising = line && !self.stat_line;
        self.stat_line = line;
        if rising { INT_STAT } else { 0 }
    }

    fn settle_line(&mut self) -> u8 {
        self.settle_line_as(SETTLED)
    }

    fn settle_line_as(&mut self, skew: Skew) -> u8 {
        if std::mem::take(&mut self.line_unsettled) {
            self.update_stat_line(skew)
        } else {
            0
        }
    }

    // A dot this does more on than `pass_idle_dot` does must fail `idle_span`.
    fn step(&mut self, skew: Skew) -> u8 {
        self.idle_dots = 0;
        let mut interrupts = 0;
        interrupts |= self.settle_line();
        match self.mode {
            Mode::OamScan => {
                // The scan looks at an entry every other dot.
                if self.dot.is_multiple_of(2) {
                    self.scan_entry((self.dot / 2) as usize);
                }
                if self.dot == OAM_SCAN_DOTS - 1 {
                    self.start_drawing();
                }
            }
            // The line the LCD comes on at has no scan, and so no objects.
            Mode::HBlank if self.first_line && self.dot == OAM_SCAN_DOTS - 1 => {
                self.start_drawing()
            }
            Mode::Drawing => self.draw(),
            _ => {}
        }
        self.dot += 1;
        if self.ly + 1 == VBLANK_LINE && self.dot == LINE_IRQ_DOT {
            interrupts |= INT_VBLANK;
        }
        if self.dot == DOTS_PER_LINE {
            self.dot = 0;
            self.next_line();
        }
        // The window's Y condition is met on any dot WY equals LY with the window enabled. A CGB
        // compares every fourth dot, from the dot a line's matches end with the next line's number.
        let met = if self.cgb {
            let clock = if self.double_speed {
                CGB_WY_DOT_DOUBLE_SPEED
            } else {
                CGB_WY_DOT
            };
            let line = self.ly + u8::from(self.dot >= MATCH_END_DOT);
            self.dot % LINE_CLOCK_DOTS == clock && line == self.wy
        } else {
            self.ly == self.wy && self.dot < MATCH_END_DOT
        };
        if self.lcdc & 0x20 != 0 && met {
            self.window_y_reached = true;
        }
        self.lyc_before = None;
        if self.dot.is_multiple_of(LINE_CLOCK_DOTS) {
            self.compare_lyc(self.lyc);
        }
        // On the dot a line's matches end, the STAT line settles after a write landing on it: LYC
        // going from this line's number to the next's there keeps the line up.
        if self.dot == MATCH_END_DOT && self.ly != LINES - 1 && self.enabled() {
            self.lyc_handed_over = self.coincidence;
            self.coincidence = self.matches_lyc(skew);
            self.line_unsettled = true;
            return interrupts;
        }
        interrupts | self.update_stat_line(skew)
    }

    fn draw(&mut self) {
        self.palette_glitch_live = self.palette_glitch_fresh;
        self.palette_glitch_fresh = false;
        self.draw_dot();
        self.palette_glitch_live = false;
    }

    fn next_line(&mut self) {
        self.first_line = false;
        if self.window_drawn {
            self.window_line = self.window_line.wrapping_add(1);
            self.window_drawn = false;
        }
        self.ly = (self.ly + 1) % LINES;
        if self.ly == VBLANK_LINE {
            self.mode = Mode::VBlank;
            std::mem::swap(&mut self.back, &mut self.front);
            self.tile_rows.builds_left = TILE_ROW_BUILDS_A_FRAME;
            return;
        }
        if self.ly == 0 {
            self.window_y_reached = false;
            self.window_line = 0;
        }
        if self.ly < VBLANK_LINE {
            self.mode = Mode::OamScan;
            self.scanned.clear();
        }
    }

    // Takes an entry for the line if it is on it, by OAM and the object size as they are now.
    // While DMA has OAM the scan finds no entry.
    fn scan_entry(&mut self, slot: usize) {
        if self.oam_held {
            return;
        }
        let entry = &self.oam[slot * 4..slot * 4 + 4];
        let (y, x) = (entry[0], entry[1]);
        let top = y as i16 - 16;
        let height = if self.tall_scan {
            16
        } else {
            sprite_height(self.lcdc) as i16
        };
        if self.scanned.len() < MAX_SPRITES_PER_LINE
            && (top..top + height).contains(&(self.ly as i16))
        {
            self.scanned.push(Sprite {
                slot: slot as u8,
                y,
                x,
                tile: entry[2],
                attrs: entry[3],
                fetched: false,
            });
        }
    }

    fn start_drawing(&mut self) {
        let sprites = std::mem::take(&mut self.scanned);
        self.hdma_asked = false;
        self.mode = Mode::Drawing;
        self.drawing = Drawing::new(sprites, self.window_line, self.drawing.last_read);
    }

    /// Tells the scan whether DMA has OAM in this M-cycle.
    pub fn hold_oam(&mut self, held: bool) {
        self.oam_held = held;
    }

    /// Tells the PPU the CPU's speed: a CGB sees it some dots later at normal speed.
    pub fn set_double_speed(&mut self, double_speed: bool) {
        self.idle_dots = 0;
        self.settle_drawing();
        self.double_speed = double_speed;
    }

    fn slow_cgb(&self) -> bool {
        self.cgb && !self.double_speed
    }

    /// The dot of the line the PPU is on.
    pub fn line_dot(&self) -> u16 {
        self.dot
    }

    /// Keeps the PPU where it is for so many dots.
    pub fn hold(&mut self, dots: u16) {
        self.idle_dots = 0;
        // Kept past an LCD-off it would put the next frame out of step.
        if self.enabled() {
            self.held_dots = dots;
        }
    }

    /// Marks the dot at whose end LCDC's tile data select bit changes.
    pub fn change_tile_select(&mut self, changing: bool) {
        if changing != self.tile_select_changing {
            self.settle_drawing();
        }
        self.tile_select_changing = changing;
    }

    /// Has the scan take objects as tall whatever LCDC says.
    pub fn hold_tall_scan(&mut self, held: bool) {
        self.tall_scan = held;
    }

    fn draw_dot(&mut self) {
        let regs = Regs {
            lcdc: self.lcdc,
            scx: self.scx,
            scy: self.scy,
            wx: self.wx,
            ly: self.ly,
            cgb: self.cgb,
            compatible: self.compatible,
            slow_cgb: self.slow_cgb(),
            double_speed: self.double_speed,
            first_line: self.first_line,
            window_y_reached: self.window_y_reached,
            tile_select_changing: self.tile_select_changing,
            vram: &self.vram,
        };
        if self.plan.is_some() {
            self.pass_plan(1, u8::MAX);
        } else if let Some(pixel) = self.drawing.dot(&regs) {
            let shade = if self.compatible {
                self.mix_compatible(pixel.bg, pixel.obj)
            } else if self.cgb {
                self.mix_cgb(pixel.bg, pixel.obj)
            } else {
                self.mix_dmg(pixel.bg.color(), pixel.obj, pixel.lcdc)
            };
            self.back[self.ly as usize * WIDTH + pixel.x as usize] = shade;
        }
        // HBlank DMA is asked for a dot ahead of mode 0.
        let lead = HDMA_REQUEST_LEAD;
        if !self.hdma_asked
            && self.drawing.ends_within(lead + 1)
            && self.dots_until_done(lead + 1, false) <= lead
        {
            self.hdma_asked = true;
        }
        if self.drawing.done() {
            self.mode = Mode::HBlank;
            self.mode3_end = self.dot + 1;
            self.window_line = self.drawing.window_line;
            self.window_drawn = self.drawing.window_drawn;
        }
    }

    fn mixer(&self) -> Mixer<'_> {
        Mixer {
            lcdc: self.lcdc,
            bgp: self.bgp,
            obp0: self.obp0,
            obp1: self.obp1,
            bg_palettes: &self.bg_palettes,
            obj_palettes: &self.obj_palettes,
        }
    }

    fn mix_dmg(&self, bg: u8, obj: ObjPixel, lcdc: u8) -> u16 {
        // In the dot after a palette write lands, a DMG draws with the old and new values ORed,
        // unless the write landed on a dot that dropped a pixel the scroll hides.
        let glitch = if self.palette_glitch_live {
            self.palette_glitch
        } else {
            [0; 3]
        };
        self.mixer().dmg(bg, obj, lcdc, glitch)
    }

    fn mix_cgb(&self, bg: BgPixel, obj: ObjPixel) -> u16 {
        self.mixer().cgb(bg, obj)
    }

    fn mix_compatible(&self, bg: BgPixel, obj: ObjPixel) -> u16 {
        self.mixer().compatible(bg, obj)
    }

    /// Takes the three palettes a CGB's boot ROM writes for a cartridge without CGB support:
    /// the background's, then the two the objects use.
    pub fn load_compatibility_palettes(&mut self, palettes: &[[u16; 4]; 3]) {
        let bytes = |colors: &[[u16; 4]]| -> Vec<u8> {
            colors
                .iter()
                .flatten()
                .flat_map(|c| c.to_le_bytes())
                .collect()
        };
        self.bg_palettes.write_index(0x80);
        for byte in bytes(&palettes[..1]) {
            self.bg_palettes.write_data(byte, true);
        }
        self.obj_palettes.write_index(0x80);
        for byte in bytes(&palettes[1..]) {
            self.obj_palettes.write_data(byte, true);
        }
    }

    pub fn read(&self, addr: u16) -> u8 {
        match addr {
            0xFF40 => self.lcdc,
            0xFF41 => {
                let mode = if self.enabled() {
                    self.read_mode() as u8
                } else {
                    0
                };
                0x80 | (self.stat & 0x78) | (self.read_coincidence() as u8) << 2 | mode
            }
            0xFF42 => self.scy,
            0xFF43 => self.scx,
            // Line 153 reads 0 throughout.
            0xFF44 if self.ly == LINES - 1 => 0,
            // On the dot before LY reads the next line it reads the bits the two have in common.
            0xFF44 if self.dot + 1 == NEXT_LINE_DOT => self.ly & (self.ly + 1),
            // A CGB's read at normal speed still finds them a dot on.
            0xFF44 if self.dot == NEXT_LINE_DOT && self.slow_cgb() => self.ly & (self.ly + 1),
            0xFF44 => self.ly + (self.dot >= NEXT_LINE_DOT) as u8,
            0xFF45 => self.lyc,
            0xFF47 => self.bgp,
            0xFF48 => self.obp0,
            0xFF49 => self.obp1,
            0xFF4A => self.wy,
            _ => self.wx,
        }
    }

    /// For how many dots from this one on STAT or LY, whichever `addr` is, reads as it does now
    /// while nothing reaches the PPU: short of the dots a mode, a line or a match begins or
    /// ends on.
    pub fn read_holds_for(&self, addr: u16) -> u32 {
        if !self.enabled() {
            return u32::MAX;
        }
        let settled = !self.first_line
            && !self.line_unsettled
            && self.lyc_before.is_none()
            && self.lyc == self.lyc_compared
            && self.held_dots == 0
            && self.ly != LINES - 1
            && self.dot >= 8;
        if !settled {
            return 0;
        }
        let in_line = (DOTS_PER_LINE - 16).saturating_sub(self.dot);
        let in_mode = match self.mode {
            Mode::OamScan => (OAM_SCAN_DOTS - 10).saturating_sub(self.dot),
            Mode::Drawing => self.drawing.pixels_left().saturating_sub(8),
            Mode::HBlank | Mode::VBlank => in_line,
        };
        (if addr == 0xFF44 {
            in_line
        } else {
            in_mode.min(in_line)
        }) as u32
    }

    /// What STAT or LY, whichever `addr` is, reads `ahead` dots from this one while nothing
    /// reaches the PPU, and for how many dots more, where that goes by the line's dot alone:
    /// LY on this line or the next, and STAT in a scan, in the mode 3 no line can have ended
    /// yet or this one's pixels still hold up, in the HBlank this dot is in, or on a VBlank's
    /// line, with no match of LYC near.
    pub fn read_held_ahead(&self, addr: u16, ahead: u32) -> Option<(u8, u32)> {
        let settled = self.enabled()
            && !self.first_line
            && !self.line_unsettled
            && self.lyc_before.is_none()
            && self.lyc == self.lyc_compared
            && self.held_dots == 0
            && (self.mode != Mode::VBlank || self.ly + 2 < LINES);
        let at = self.dot as u32 + ahead;
        if !settled || at >= 2 * DOTS_PER_LINE as u32 {
            return None;
        }
        let (line, dot) = if at < DOTS_PER_LINE as u32 {
            (self.ly, at as u16)
        } else {
            (self.ly + 1, (at - DOTS_PER_LINE as u32) as u16)
        };
        if self.lyc_compared.abs_diff(line) <= 1 {
            return None;
        }
        // The last line drawn is answered for short of its end, where VBlank comes in.
        let last = self.mode != Mode::VBlank && line == VBLANK_LINE - 1;
        if (self.mode != Mode::VBlank && line >= VBLANK_LINE) || (last && dot > DOTS_PER_LINE - 16)
        {
            return None;
        }
        if self.mode == Mode::VBlank {
            let within = (8..=DOTS_PER_LINE - 16).contains(&dot);
            let held = (DOTS_PER_LINE - 16).saturating_sub(dot) as u32;
            let value = if addr == 0xFF44 {
                line
            } else {
                0x80 | (self.stat & 0x78) | Mode::VBlank as u8
            };
            return within.then_some((value, held));
        }
        if addr == 0xFF44 {
            // A line reads as itself up to the dot ahead of the one the next shows from, on
            // which it reads the bits the two have in common, as a CGB at normal speed still
            // does a dot on.
            let between = dot + 1 == NEXT_LINE_DOT || (dot == NEXT_LINE_DOT && self.slow_cgb());
            return Some(if dot + 1 < NEXT_LINE_DOT {
                (line, (NEXT_LINE_DOT - 2 - dot) as u32)
            } else if between {
                (line & (line + 1), 0)
            } else {
                (line + 1, (DOTS_PER_LINE - 1 - dot) as u32)
            });
        }
        // The mode the PPU is in on that dot, and the last dot it surely still is: mode 3 lasts
        // 172 dots at the least, and while this line's pixels hold up.
        let pixels = self.drawing.pixels_left().saturating_sub(8) as u32;
        let last_drawn = OAM_SCAN_DOTS + WIDTH as u16;
        let by_dot = if dot < OAM_SCAN_DOTS {
            Some((Mode::OamScan, OAM_SCAN_DOTS - 1))
        } else if dot <= last_drawn {
            Some((Mode::Drawing, last_drawn))
        } else {
            // Past those, by what holds the line's mode 3 up, two dots short of its source.
            // A line under way counts on no window: its Y condition may have come too late.
            let line = if line == self.ly && self.mode == Mode::Drawing {
                0
            } else {
                line
            };
            let sure = OAM_SCAN_DOTS + self.drawn_before_rise(line, line != self.ly) as u16 - 2;
            (dot <= sure).then_some((Mode::Drawing, sure))
        };
        let (mode, last) = if line != self.ly {
            by_dot?
        } else {
            match self.mode {
                Mode::HBlank => (Mode::HBlank, DOTS_PER_LINE - 1),
                Mode::Drawing if ahead < pixels => {
                    (Mode::Drawing, dot + (pixels - 1 - ahead) as u16)
                }
                Mode::Drawing => by_dot.filter(|by_dot| by_dot.0 == Mode::Drawing)?,
                _ => by_dot?,
            }
        };
        // What `read_mode` makes of it: a change reads half a dot after the dot it is tied to.
        let lag = !self.double_speed as u16;
        let (reads, until) = match mode {
            Mode::OamScan if dot >= MODE_3_READ_DOT + lag => (Mode::Drawing, last),
            Mode::OamScan => (Mode::OamScan, MODE_3_READ_DOT + lag - 1),
            Mode::HBlank if dot >= MATCH_END_DOT + lag => (Mode::OamScan, last),
            Mode::HBlank => (Mode::HBlank, MATCH_END_DOT + lag - 1),
            mode => (mode, last),
        };
        Some((
            0x80 | (self.stat & 0x78) | reads as u8,
            (until - dot) as u32,
        ))
    }

    /// Returns interrupt request bits a register write raised.
    pub fn write(&mut self, addr: u16, value: u8) -> u8 {
        self.idle_dots = 0;
        if self.plan.is_some() && matches!(addr, 0xFF40 | 0xFF42 | 0xFF43 | 0xFF47..=0xFF4B) {
            self.settle_drawing();
        }
        if addr == 0xFF40 {
            self.oam_changed();
        }
        // Only an LYC write is taken ahead of the line settling on the dot the matches end.
        let settled = if addr == 0xFF45 {
            0
        } else {
            self.settle_line()
        };
        settled | self.write_register(addr, value)
    }

    fn write_register(&mut self, addr: u16, value: u8) -> u8 {
        match addr {
            0xFF40 => {
                let was_enabled = self.enabled();
                self.lcdc = value;
                if was_enabled && !self.enabled() {
                    self.ly = 0;
                    self.dot = 0;
                    self.mode = Mode::HBlank;
                    // No dot comes to clear it with the LCD off.
                    self.lyc_before = None;
                    self.scanned.clear();
                    let blank = self.blank();
                    self.front.fill(blank);
                } else if !was_enabled && self.enabled() {
                    self.ly = 0;
                    self.dot = 0;
                    self.mode = Mode::HBlank;
                    self.first_line = true;
                    self.window_y_reached = false;
                    self.window_line = 0;
                    self.window_drawn = false;
                }
            }
            0xFF41 => return self.write_stat(value, SETTLED),
            0xFF42 => self.scy = value,
            0xFF43 => self.scx = value,
            0xFF44 => {}
            0xFF45 => {
                self.lyc = value;
                if self.dot.is_multiple_of(LINE_CLOCK_DOTS) || !self.enabled() {
                    self.compare_lyc(value);
                }
            }
            0xFF47 => {
                self.palette_glitch = [self.bgp, self.obp0, self.obp1];
                self.palette_glitch_fresh = !self.drawing.dropped;
                self.bgp = value;
            }
            0xFF48 => {
                self.palette_glitch = [self.bgp, self.obp0, self.obp1];
                self.palette_glitch_fresh = !self.drawing.dropped;
                self.obp0 = value;
            }
            0xFF49 => {
                self.palette_glitch = [self.bgp, self.obp0, self.obp1];
                self.palette_glitch_fresh = !self.drawing.dropped;
                self.obp1 = value;
            }
            0xFF4A => self.wy = value,
            _ => self.wx = value,
        }
        self.update_stat_line(SETTLED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDENTITY_PALETTE: u8 = 0b11_10_01_00;

    fn solid_tile(ppu: &mut Ppu, tile: usize, color: u8) {
        for row in 0..8 {
            ppu.write_vram(tile * 16 + row * 2, if color & 1 != 0 { 0xFF } else { 0 });
            ppu.write_vram(
                tile * 16 + row * 2 + 1,
                if color & 2 != 0 { 0xFF } else { 0 },
            );
        }
    }

    fn render(ppu: &mut Ppu) -> Vec<u16> {
        ppu.write(0xFF47, IDENTITY_PALETTE);
        ppu.write(0xFF48, IDENTITY_PALETTE);
        for _ in 0..LINES {
            ppu.tick(DOTS_PER_LINE);
        }
        ppu.frame()[..WIDTH].to_vec()
    }

    #[test]
    fn lower_x_wins_among_sprites_off_the_left_edge() {
        let mut ppu = Ppu::new(false);
        solid_tile(&mut ppu, 1, 3);
        solid_tile(&mut ppu, 2, 1);
        ppu.oam[..8].copy_from_slice(&[17, 8, 2, 0, 17, 2, 1, 0]);
        ppu.write(0xFF40, 0x93);
        render(&mut ppu);
        // Objects through OBP0, so each shade carries 1 above it.
        assert_eq!(ppu.frame()[WIDTH..WIDTH + 8], [3, 3, 1, 1, 1, 1, 1, 1].map(|s| s | 1 << 2));
    }

    #[test]
    fn a_dmg_s_pixel_says_which_palette_it_came_through() {
        let mut ppu = Ppu::new(false);
        solid_tile(&mut ppu, 1, 2);
        // One object through OBP0 at x 0, one through OBP1 at x 8.
        ppu.oam[..8].copy_from_slice(&[17, 8, 1, 0, 17, 16, 1, 0x10]);
        ppu.write(0xFF49, IDENTITY_PALETTE);
        ppu.write(0xFF40, 0x93);
        render(&mut ppu);
        let line = &ppu.frame()[WIDTH..WIDTH + 24];
        assert_eq!(line[..8], [2 | 1 << 2; 8]);
        assert_eq!(line[8..16], [2 | 2 << 2; 8]);
        assert_eq!(line[16..], [0; 8]);
    }

    // OAM's first object lies four pixels right of its second and overlaps it.
    #[test]
    fn overlapping_objects_rank_by_x_for_a_cartridge_without_cgb_support() {
        let front = |compatible| {
            let mut ppu = Ppu::new(true);
            ppu.compatible = compatible;
            ppu.load_compatibility_palettes(&[[0; 4], [0, 1, 2, 3], [0, 1, 2, 3]]);
            solid_tile(&mut ppu, 1, 3);
            solid_tile(&mut ppu, 2, 1);
            ppu.oam[..8].copy_from_slice(&[17, 12, 1, 0, 17, 8, 2, 0]);
            ppu.write(0xFF40, 0x93);
            render(&mut ppu);
            ppu.frame()[WIDTH + 4]
        };
        assert_eq!((front(true), front(false)), (1, 3));
    }

    // Dots from line 1's mode 3 to STAT showing mode 0.
    fn mode3_seen(oam: &[u8], lcdc: u8) -> u32 {
        mode3_seen_on(&mut Ppu::new(false), oam, lcdc)
    }

    fn mode3_seen_on(ppu: &mut Ppu, oam: &[u8], lcdc: u8) -> u32 {
        ppu.oam[..oam.len()].copy_from_slice(oam);
        ppu.write(0xFF40, lcdc);
        while ppu.read(0xFF44) != 1 || ppu.read(0xFF41) & 3 != 3 {
            ppu.tick(1);
        }
        let mut dots = 0;
        while ppu.read(0xFF41) & 3 == 3 {
            ppu.tick(1);
            dots += 1;
        }
        dots
    }

    #[test]
    fn objects_on_a_tile_already_waited_for_take_six_dots() {
        let mode3 = |oam: &[u8]| {
            let mut ppu = Ppu::new(false);
            ppu.write(0xFF43, 3);
            mode3_seen_on(&mut ppu, oam, 0x93)
        };
        let hanging = [17, 5, 0, 0];
        let both = [17, 5, 0, 0, 17, 8, 0, 0];
        assert_eq!(mode3(&both), mode3(&hanging) + 6);
    }

    // Objects 16 lines tall from line 1's dot 2: entry 1, looked at on that dot, is still 8 tall
    // and off the line; entry 2 is on it.
    #[test]
    fn the_scan_takes_each_entry_by_the_object_size_on_its_own_dots() {
        let mode3 = |slot: usize| {
            let mut ppu = Ppu::new(false);
            ppu.oam[slot * 4..slot * 4 + 2].copy_from_slice(&[9, 40]);
            ppu.write(0xFF40, 0x93);
            ppu.tick(DOTS_PER_LINE + 3);
            ppu.write(0xFF40, 0x97);
            let mut dots = 0;
            while ppu.read(0xFF44) != 1 || ppu.read(0xFF41) & 3 != 3 {
                ppu.tick(1);
            }
            while ppu.read(0xFF41) & 3 == 3 {
                ppu.tick(1);
                dots += 1;
            }
            dots
        };
        assert!(mode3(2) > mode3(1));
    }

    // Entry 0 is not on line 0; the LCD goes off after line 1's scan has taken it.
    #[test]
    fn turning_the_lcd_off_drops_what_the_scan_had_taken() {
        let first_line_mode3 = |oam: &[u8]| {
            let mut ppu = Ppu::new(false);
            ppu.oam[..oam.len()].copy_from_slice(oam);
            ppu.write(0xFF40, 0x93);
            ppu.tick(DOTS_PER_LINE + 10);
            ppu.write(0xFF40, 0x13);
            ppu.write(0xFF40, 0x93);
            while ppu.mode != Mode::Drawing {
                ppu.tick(1);
            }
            let mut dots = 0;
            while ppu.mode == Mode::Drawing {
                ppu.tick(1);
                dots += 1;
            }
            dots
        };
        assert_eq!(first_line_mode3(&[17, 40, 0, 0]), first_line_mode3(&[]));
    }

    // The LCD goes off on line 2 with LY=LYC set; LYC then changes, which the flag ignores.
    #[test]
    fn a_stat_write_with_the_lcd_off_goes_by_the_flag_it_was_left_with() {
        for (cgb, lyc, stat_writes, raised) in [
            (false, 2, [0x00, 0x40], INT_STAT),
            (true, 2, [0x00, 0x40], INT_STAT),
            (false, 2, [0x40, 0x40], 0),
            (false, 2, [0x00, 0x00], INT_STAT),
            (true, 2, [0x00, 0x00], 0),
            (false, 3, [0x00, 0x40], 0),
        ] {
            let mut ppu = Ppu::new(cgb);
            ppu.write(0xFF45, lyc);
            ppu.write(0xFF41, 0x40);
            ppu.write(0xFF40, 0x91);
            ppu.tick(2 * DOTS_PER_LINE + 100);
            ppu.write(0xFF40, 0x11);
            ppu.write(0xFF45, 0xFF);
            ppu.tick_writing_stat(stat_writes[0]);
            let got = ppu.tick_writing_stat(stat_writes[1]);
            assert_eq!(got, raised, "cgb={cgb} lyc={lyc} {stat_writes:02x?}");
        }
    }

    // Mode 1's source holds the line up as the LCD goes off in VBlank, so LY=LYC on line 0 as
    // it comes back is no rising edge.
    #[test]
    fn turning_the_lcd_off_leaves_the_stat_line_as_it_was() {
        let mut ppu = Ppu::new(false);
        ppu.write(0xFF45, 0);
        ppu.write(0xFF41, 0x50);
        ppu.write(0xFF40, 0x91);
        for _ in 0..146 {
            ppu.tick(DOTS_PER_LINE);
        }
        assert_eq!(ppu.write(0xFF40, 0x11), 0);
        assert_eq!(ppu.write(0xFF40, 0x91), 0);
    }

    // Line 2's mode 3 with WY written to 2 on one of the line's dots, against no window.
    #[test]
    fn a_cgb_at_normal_speed_sees_the_window_s_y_match_a_dot_later() {
        let in_time = |cgb, double_speed| {
            let mode3 = |write_at: Option<u16>| {
                let mut ppu = Ppu::new(cgb);
                ppu.set_double_speed(double_speed);
                ppu.write(0xFF4A, 0xFF);
                ppu.write(0xFF4B, 47);
                ppu.write(0xFF40, 0xB1);
                ppu.tick(2 * DOTS_PER_LINE);
                let mut dots = 0;
                for dot in 0..DOTS_PER_LINE {
                    if write_at == Some(dot) {
                        ppu.write(0xFF4A, 2);
                    }
                    ppu.tick(1);
                    dots += u32::from(ppu.mode == Mode::Drawing);
                }
                dots
            };
            let plain = mode3(None);
            (60..160).filter(|&dot| mode3(Some(dot)) > plain).count()
        };
        assert_eq!(in_time(true, false) + 1, in_time(false, false));
        assert_eq!(in_time(true, true), in_time(false, false));
    }

    // The last dot of line 1 on which a write moving WX away still keeps the window from starting.
    #[test]
    fn a_cgb_at_normal_speed_sees_wx_a_dot_later() {
        let last_in_time = |cgb, double_speed| {
            let mode3 = |moved_at: Option<u16>| {
                let mut ppu = Ppu::new(cgb);
                ppu.set_double_speed(double_speed);
                ppu.write(0xFF4B, 47);
                ppu.write(0xFF40, 0xB1);
                ppu.tick(DOTS_PER_LINE);
                let mut drawn = 0;
                for dot in 0..DOTS_PER_LINE {
                    if moved_at == Some(dot) {
                        ppu.write(0xFF4B, 0xFF);
                    }
                    ppu.tick(1);
                    drawn += u32::from(ppu.mode == Mode::Drawing);
                }
                drawn
            };
            (100..160).rev().find(|&dot| mode3(Some(dot)) < mode3(None))
        };
        let dmg = last_in_time(false, false);
        assert_eq!(last_in_time(true, true), dmg);
        assert_eq!(last_in_time(true, false).map(|dot| dot + 1), dmg);
    }

    // The last dot of line 1 on which a write switching the window back on still shows it.
    #[test]
    fn a_cgb_in_double_speed_starts_a_window_by_the_enable_of_two_dots_before() {
        let last_in_time = |cgb, double_speed| {
            let mode3 = |on_at: Option<u16>| {
                let mut ppu = Ppu::new(cgb);
                ppu.set_double_speed(double_speed);
                ppu.write(0xFF4B, 47);
                ppu.write(0xFF40, 0xB1);
                ppu.tick(DOTS_PER_LINE);
                ppu.write(0xFF40, 0x91);
                let mut drawn = 0;
                for dot in 0..DOTS_PER_LINE {
                    if on_at == Some(dot) {
                        ppu.write(0xFF40, 0xB1);
                    }
                    ppu.tick(1);
                    drawn += u32::from(ppu.mode == Mode::Drawing);
                }
                drawn
            };
            (100..160).rev().find(|&dot| mode3(Some(dot)) > mode3(None))
        };
        let normal = last_in_time(true, false);
        assert_eq!(last_in_time(false, false), normal);
        assert_eq!(last_in_time(true, true).map(|dot| dot + 2), normal);
    }

    // WY is set for `dots` dots from line 2's dot `from`; the window then shows on line 3 or not.
    #[test]
    fn a_cgb_compares_wy_every_fourth_dot() {
        let window_after = |double_speed: bool, from: u16, dots: u16, wy: u8| {
            let mode3 = |wy| {
                let mut ppu = Ppu::new(true);
                ppu.set_double_speed(double_speed);
                let from = from - u16::from(!double_speed);
                ppu.write(0xFF4A, 0xFF);
                ppu.write(0xFF4B, 47);
                ppu.write(0xFF40, 0xB1);
                ppu.tick(2 * DOTS_PER_LINE + from);
                ppu.write(0xFF4A, wy);
                ppu.tick(dots);
                ppu.write(0xFF4A, 0xFF);
                ppu.tick(DOTS_PER_LINE - from - dots);
                let mut drawn = 0;
                for _ in 0..DOTS_PER_LINE {
                    ppu.tick(1);
                    drawn += u32::from(ppu.mode == Mode::Drawing);
                }
                drawn
            };
            mode3(wy) > mode3(0xFF)
        };
        // At normal speed it is a dot earlier in every four.
        for double_speed in [true, false] {
            assert!(!window_after(double_speed, 98, 3, 2));
            assert!(window_after(double_speed, 99, 3, 2));
            // From the dot the line's matches end it is the next line's number that is compared.
            assert!(!window_after(double_speed, 449, 1, 3));
            assert!(window_after(double_speed, 453, 1, 3));
            assert!(!window_after(double_speed, 453, 1, 2));
        }
    }

    // WY is 0 from line 0's dot 1 for so many dots; the window then shows on line 1 or not.
    #[test]
    fn a_cgb_first_compares_wy_on_line_0_on_its_clock_s_dot() {
        let window_on_line_1 = |cgb, double_speed, dots: u16| {
            let mode3 = |wy| {
                let mut ppu = Ppu::new(cgb);
                ppu.set_double_speed(double_speed);
                ppu.write(0xFF4A, 0xFF);
                ppu.write(0xFF4B, 47);
                ppu.write(0xFF40, 0xB1);
                for _ in 0..LINES {
                    ppu.tick(DOTS_PER_LINE);
                }
                ppu.write(0xFF4A, wy);
                ppu.tick(dots);
                ppu.write(0xFF4A, 0xFF);
                ppu.tick(DOTS_PER_LINE - dots);
                let mut drawn = 0;
                for _ in 0..DOTS_PER_LINE {
                    ppu.tick(1);
                    drawn += u32::from(ppu.mode == Mode::Drawing);
                }
                drawn
            };
            mode3(0) > mode3(0xFF)
        };
        assert!(window_on_line_1(false, false, 1));
        assert!(!window_on_line_1(true, true, 1));
        assert!(window_on_line_1(true, true, 2));
        assert!(window_on_line_1(true, false, 1));
    }

    // The first dot of a line, from 60 on, that each kind of access finds closed, on the line
    // the LCD comes on at and on the next; then the first dot OAM takes a write ahead of mode 3,
    // and whether it takes one on line 1's dot 452.
    #[test]
    fn memory_closes_ahead_of_mode_3_by_model_speed_and_line() {
        let closing = |cgb, double_speed| {
            let first = |line: u16, holds: fn(&Ppu) -> bool| {
                let mut ppu = Ppu::new(cgb);
                ppu.set_double_speed(double_speed);
                ppu.write(0xFF40, 0x91);
                ppu.tick(line * DOTS_PER_LINE + 60);
                (60..120).find(|_| {
                    let held = holds(&ppu);
                    ppu.tick(1);
                    held
                })
            };
            let both = |holds: fn(&Ppu) -> bool| [first(0, holds), first(1, holds)];
            let mut ppu = Ppu::new(cgb);
            ppu.set_double_speed(double_speed);
            ppu.write(0xFF40, 0x91);
            ppu.tick(DOTS_PER_LINE + 452);
            (
                both(|ppu| !ppu.vram_accessible()),
                both(|ppu| !ppu.vram_writable()),
                both(|ppu| !ppu.palettes_accessible()),
                [
                    first(0, |ppu| !ppu.oam_writable()),
                    first(1, Ppu::oam_writable),
                ],
                ppu.oam_writable(),
            )
        };
        let (vram_reads, vram_writes, _, oam_writes, late_oam_write) = closing(false, false);
        assert_eq!(vram_reads, [Some(80), Some(76)]);
        assert_eq!(vram_writes, [Some(80), Some(80)]);
        assert_eq!((oam_writes, late_oam_write), ([Some(80), Some(76)], true));
        assert_eq!(
            closing(true, true),
            (
                [Some(80), Some(78)],
                [Some(80), Some(78)],
                [Some(81), Some(79)],
                [Some(78), Some(76)],
                false
            )
        );
        assert_eq!(
            closing(true, false),
            (
                [Some(83), Some(79)],
                [Some(83), Some(79)],
                [Some(84), Some(80)],
                [Some(80), None],
                false
            )
        );
    }

    #[test]
    fn a_cgb_at_normal_speed_keeps_its_palettes_closed_a_dot_past_mode_3() {
        let opened_after_mode_3 = |double_speed| {
            let mut ppu = Ppu::new(true);
            ppu.set_double_speed(double_speed);
            ppu.write(0xFF40, 0x91);
            ppu.tick(DOTS_PER_LINE + 100);
            while ppu.mode == Mode::Drawing {
                ppu.tick(1);
            }
            (0..8).find(|_| {
                let open = ppu.palettes_accessible();
                ppu.tick(1);
                open
            })
        };
        assert_eq!(opened_after_mode_3(false), Some(1));
        assert_eq!(opened_after_mode_3(true), Some(0));
    }

    // Mode 3's lengths on line 1 as a write switching the window off lands on each dot from 100
    // on, against the lengths with no window and with all of it.
    #[test]
    fn a_window_switched_off_as_it_starts_is_kept_or_given_up_by_model() {
        let lengths = |cgb, double_speed| {
            let mode3 = |lcdc: u8, off_at: Option<u16>| {
                let mut ppu = Ppu::new(cgb);
                ppu.set_double_speed(double_speed);
                ppu.write(0xFF4B, 47);
                ppu.write(0xFF40, lcdc);
                ppu.tick(DOTS_PER_LINE);
                let mut drawn = 0;
                for dot in 0..DOTS_PER_LINE {
                    if off_at == Some(dot) {
                        ppu.write(0xFF40, 0x91);
                    }
                    ppu.tick(1);
                    drawn += u32::from(ppu.mode == Mode::Drawing);
                }
                drawn
            };
            let (plain, whole) = (mode3(0x91, None), mode3(0xB1, None));
            let mut extra: Vec<u32> = (100..160)
                .map(|dot| mode3(0xB1, Some(dot)) - plain)
                .collect();
            let first = extra.iter().position(|&dots| dots > 0);
            extra.dedup();
            (extra, whole - plain, first)
        };
        let (dmg, double_speed, normal) = (
            lengths(false, false),
            lengths(true, true),
            lengths(true, false),
        );
        assert_eq!((dmg.0, dmg.1), (vec![0, 6], 6));
        assert_eq!((normal.0, normal.1), (vec![0, 2, 3, 4, 5, 6], 6));
        // In double speed going back takes a dot less. At normal speed a window switched off
        // two dots ahead of its start still starts, a dot more than in double speed.
        assert_eq!(
            (double_speed.0, double_speed.1),
            (vec![0, 1, 2, 3, 4, 5, 6], 6)
        );
        assert_eq!(normal.2.map(|first| first + 1), double_speed.2);
    }

    // Line 1's dots on which the mode 0 interrupt comes and STAT first reads mode 0.
    #[test]
    fn an_object_on_the_last_pixel_holds_up_mode_3_but_not_its_interrupt() {
        let mode_0 = |oam: &[u8]| {
            let mut ppu = Ppu::new(false);
            ppu.oam[..oam.len()].copy_from_slice(oam);
            ppu.write(0xFF41, 0x08);
            ppu.write(0xFF40, 0x93);
            ppu.tick(DOTS_PER_LINE + 100);
            let (mut interrupt, mut read) = (None, None);
            for dot in 101..DOTS_PER_LINE {
                if ppu.tick(1) & INT_STAT != 0 {
                    assert_eq!(interrupt.replace(dot), None);
                }
                if ppu.read(0xFF41) & 3 == 0 {
                    read = read.or(Some(dot));
                }
            }
            (interrupt, read)
        };
        let (plain, _) = mode_0(&[]);
        let (inside, inside_read) = mode_0(&[17, 166, 0, 0]);
        let (last, last_read) = mode_0(&[17, 167, 0, 0]);
        assert_eq!(inside, inside_read);
        assert!(inside > plain);
        assert_eq!(last, plain);
        assert!(last_read > last);
    }

    // How many of the line's dots a write of SCX=7 can land on and still lengthen mode 3.
    #[test]
    fn scx_s_low_bits_are_matched_from_a_dot_set_by_model_and_line() {
        let taking = |cgb, first_line: bool, scx| {
            let mode3 = |write_at: Option<u16>| {
                let mut ppu = Ppu::new(cgb);
                ppu.write(0xFF43, scx);
                ppu.write(0xFF40, 0x91);
                ppu.tick(if first_line { 0 } else { DOTS_PER_LINE });
                let mut dots = 0;
                for dot in 0..DOTS_PER_LINE {
                    if write_at == Some(dot) {
                        ppu.write(0xFF43, 7);
                    }
                    ppu.tick(1);
                    dots += u32::from(ppu.mode == Mode::Drawing);
                }
                dots
            };
            let unscrolled = mode3(None);
            (60..120)
                .filter(|&dot| mode3(Some(dot)) > unscrolled)
                .count()
        };
        for cgb in [false, true] {
            assert_eq!(taking(cgb, true, 0), taking(cgb, false, 0) + 2, "{cgb}");
            assert_eq!(taking(cgb, false, 3), taking(cgb, false, 0) + 3, "{cgb}");
        }
        assert_eq!(taking(false, false, 0), taking(true, false, 0) + 1);
    }

    // SCX's low bits go from 7 to 5 on one of mode 3's first dots.
    #[test]
    fn scx_written_past_its_match_waits_for_the_counter_to_come_round() {
        let mode3 = |scx, rewrite: Option<u16>| {
            let mut ppu = Ppu::new(false);
            ppu.write(0xFF43, scx);
            ppu.write(0xFF40, 0x91);
            ppu.tick(DOTS_PER_LINE);
            let mut dots = 0;
            for dot in 0..DOTS_PER_LINE {
                if rewrite == Some(dot) {
                    ppu.write(0xFF43, 5);
                }
                ppu.tick(1);
                dots += u32::from(ppu.mode == Mode::Drawing);
            }
            dots
        };
        let lengths: Vec<u32> = (80..100).map(|dot| mode3(7, Some(dot))).collect();
        assert_eq!(lengths[0], mode3(5, None));
        assert_eq!(lengths[19], mode3(7, None));
        assert_eq!(lengths.iter().max(), Some(&(mode3(5, None) + 8)));
    }

    #[test]
    fn the_line_the_lcd_comes_on_at_has_no_objects() {
        let mode3 = |line: u16, oam: &[u8]| {
            let mut ppu = Ppu::new(false);
            ppu.oam[..oam.len()].copy_from_slice(oam);
            ppu.write(0xFF40, 0x93);
            ppu.tick(line * DOTS_PER_LINE);
            let mut dots = 0;
            for _ in 0..DOTS_PER_LINE {
                ppu.tick(1);
                dots += u32::from(ppu.mode == Mode::Drawing);
            }
            dots
        };
        assert_eq!(mode3(0, &[16, 40, 0, 0]), mode3(0, &[]));
        assert!(mode3(1, &[17, 40, 0, 0]) > mode3(1, &[]));
    }

    #[test]
    fn a_window_left_of_the_screen_takes_mode_3_no_longer_than_one_at_its_edge() {
        let mode3 = |wx| {
            let mut ppu = Ppu::new(false);
            ppu.write(0xFF4B, wx);
            ppu.write(0xFF40, 0xB1);
            ppu.tick(DOTS_PER_LINE);
            let mut dots = 0;
            for _ in 0..DOTS_PER_LINE {
                ppu.tick(1);
                dots += u32::from(ppu.mode == Mode::Drawing);
            }
            dots
        };
        for wx in 2..7 {
            assert_eq!(mode3(wx), mode3(7), "WX={wx}");
        }
    }

    // How many of line 2's dots, from 60 on, a write making WY the line can land on and still
    // get a window at WX=0.
    #[test]
    fn a_window_at_wx_0_can_be_met_until_scx_s_low_bits_are() {
        let in_time = |scx| {
            let mode3 = |write_at: Option<u16>| {
                let mut ppu = Ppu::new(false);
                ppu.write(0xFF43, scx);
                ppu.write(0xFF4A, 0xFF);
                ppu.write(0xFF4B, 0);
                ppu.write(0xFF40, 0xB1);
                ppu.tick(2 * DOTS_PER_LINE);
                let mut dots = 0;
                for dot in 0..DOTS_PER_LINE {
                    if write_at == Some(dot) {
                        ppu.write(0xFF4A, 2);
                    }
                    ppu.tick(1);
                    dots += u32::from(ppu.mode == Mode::Drawing);
                }
                dots
            };
            let plain = mode3(None);
            (60..120).filter(|&dot| mode3(Some(dot)) > plain).count()
        };
        assert_eq!(in_time(4), in_time(0) + 4);
    }

    // Line 1's dots on which the mode 0 interrupt comes and STAT first reads mode 0, on a CGB.
    #[test]
    fn a_window_on_the_last_pixel_holds_up_mode_3_but_not_its_interrupt() {
        let mode_0 = |wx| {
            let mut ppu = Ppu::new(true);
            ppu.write(0xFF4B, wx);
            ppu.write(0xFF41, 0x08);
            ppu.write(0xFF40, 0xB1);
            ppu.tick(DOTS_PER_LINE + 100);
            let (mut interrupt, mut read) = (None, None);
            for dot in 101..DOTS_PER_LINE {
                if ppu.tick(1) & INT_STAT != 0 {
                    assert_eq!(interrupt.replace(dot), None);
                }
                if ppu.read(0xFF41) & 3 == 0 {
                    read = read.or(Some(dot));
                }
            }
            (interrupt, read)
        };
        let (plain, _) = mode_0(167);
        let (last, last_read) = mode_0(166);
        assert_eq!(last, plain);
        assert!(last_read > last);
    }

    // The window at WX=0 takes the line's first fetch and is then switched off, early or late
    // in the dots SCX's low bits take.
    #[test]
    fn a_window_at_wx_0_starts_once_on_a_line() {
        let mode3 = |off_at: u16| {
            let mut ppu = Ppu::new(false);
            ppu.write(0xFF43, 7);
            ppu.write(0xFF4B, 0);
            ppu.write(0xFF40, 0xB1);
            ppu.tick(DOTS_PER_LINE);
            let mut dots = 0;
            for dot in 0..DOTS_PER_LINE {
                if dot == off_at {
                    ppu.write(0xFF40, 0x91);
                }
                ppu.tick(1);
                dots += u32::from(ppu.mode == Mode::Drawing);
            }
            dots
        };
        assert_eq!(mode3(95), mode3(105));
    }

    // Line 1 matches LYC; LYC then goes to 2 on one of its last dots or on line 2's first.
    #[test]
    fn lyc_handed_to_the_next_line_as_the_matches_end_raises_nothing() {
        let raised = |line: u16, dot: u16| {
            let mut ppu = Ppu::new(false);
            ppu.write(0xFF45, 1);
            ppu.write(0xFF41, 0x40);
            ppu.write(0xFF40, 0x91);
            ppu.tick(line * DOTS_PER_LINE + dot);
            let mut interrupts = ppu.write(0xFF45, 2);
            for _ in 0..DOTS_PER_LINE / 2 {
                interrupts |= ppu.tick(1);
            }
            interrupts & INT_STAT != 0
        };
        assert!(raised(1, MATCH_END_DOT - 4));
        assert!(!raised(1, MATCH_END_DOT - 2));
        assert!(!raised(1, MATCH_END_DOT));
        assert!(raised(2, 0));
    }

    // LYC is written to the line's number on one of line 1's dots.
    #[test]
    fn the_ly_lyc_comparator_takes_a_write_on_every_fourth_dot() {
        let dots_until_raised = |dot: u16| {
            let mut ppu = Ppu::new(false);
            ppu.write(0xFF45, 0xFF);
            ppu.write(0xFF41, 0x40);
            ppu.write(0xFF40, 0x91);
            ppu.tick(DOTS_PER_LINE + dot);
            let mut raised = ppu.write(0xFF45, 1);
            let mut dots = 0;
            while raised & INT_STAT == 0 {
                raised = ppu.tick(1);
                dots += 1;
            }
            dots
        };
        assert_eq!(
            [100, 101, 102, 103, 104].map(dots_until_raised),
            [0, 3, 2, 1, 0]
        );
    }

    // LYC leaves the line's number on one of line 1's dots, with the LY=LYC and mode 0 sources
    // on: whether the line falls, so that mode 0 raises an interrupt of its own.
    #[test]
    fn a_cgb_s_comparator_still_matches_the_old_lyc_on_the_dot_it_takes_a_new_one() {
        let mode_0_interrupts = |cgb: bool, dot: u16| {
            let mut ppu = Ppu::new(cgb);
            ppu.write(0xFF45, 1);
            ppu.write(0xFF41, 0x48);
            ppu.write(0xFF40, 0x91);
            ppu.tick(DOTS_PER_LINE + dot);
            let mut raised = ppu.write(0xFF45, 0xFF);
            for _ in dot..300 {
                raised |= ppu.tick(1);
            }
            raised & INT_STAT != 0
        };
        // The comparator takes the write on dot 248 and mode 0's source rises on 249.
        let dots = [244, 245, 248, 249];
        assert_eq!(
            dots.map(|dot| mode_0_interrupts(false, dot)),
            [true, true, true, false]
        );
        assert_eq!(
            dots.map(|dot| mode_0_interrupts(true, dot)),
            [true, false, false, false]
        );
    }

    fn scrambled_oam() -> Vec<u8> {
        (0..160u32)
            .map(|i| ((i * 53 + 19) ^ (i >> 2)) as u8)
            .collect()
    }

    // The CPU touches OAM's page in the M-cycle that ends on a dot of line 1.
    fn oam_after(access: OamAccess, dot: u16) -> Vec<u8> {
        let mut ppu = Ppu::new(false);
        ppu.oam = scrambled_oam();
        ppu.write(0xFF40, 0x80);
        ppu.tick(DOTS_PER_LINE + dot);
        ppu.corrupt_oam(access);
        ppu.oam
    }

    fn rows_changed(oam: &[u8]) -> Vec<usize> {
        let before = scrambled_oam();
        (0..OAM_ROWS)
            .filter(|&row| oam[row * 8..row * 8 + 8] != before[row * 8..row * 8 + 8])
            .collect()
    }

    #[test]
    fn a_dmg_s_scan_has_a_row_corrupted_when_the_cpu_touches_oam() {
        // The cycle to the line's first dot corrupts the second row, the cycle to dot 72 the
        // last.
        assert_eq!(rows_changed(&oam_after(OamAccess::Write, 0)), [1]);
        assert_eq!(rows_changed(&oam_after(OamAccess::Write, 72)), [19]);
        assert_eq!(rows_changed(&oam_after(OamAccess::Write, 76)), []);
        assert_eq!(rows_changed(&oam_after(OamAccess::Write, 252)), []);
        // Row 5's first word is mixed from its own (a) and the row before's first (b) and third
        // (c), one way for a write and another for a read; the rest is the row before's.
        let before = scrambled_oam();
        let mixed = |mix: fn(u8, u8, u8) -> u8| {
            let mut row = before[32..40].to_vec();
            for i in 0..2 {
                row[i] = mix(before[40 + i], before[32 + i], before[36 + i]);
            }
            row
        };
        let written = oam_after(OamAccess::Write, 16);
        assert_eq!(
            written[40..48],
            mixed(|a, b, c| ((a ^ c) & (b ^ c)) ^ c)[..]
        );
        let read = oam_after(OamAccess::Read, 16);
        assert_eq!(read[40..48], mixed(|a, b, c| b | (a & c))[..]);
        assert_ne!(written, read);
        // A read with the incrementer on the address first mixes the row before's first word
        // with those of the rows around it and leaves all three rows alike, from the fifth row
        // to the last but one.
        let stepping = |dot| oam_after(OamAccess::ReadStepping, dot);
        let alike = |oam: &[u8], row: usize| {
            oam[row * 8 - 16..row * 8 - 8] == oam[row * 8 - 8..row * 8]
                && oam[row * 8 - 8..row * 8] == oam[row * 8..row * 8 + 8]
        };
        assert_eq!(stepping(8), oam_after(OamAccess::Read, 8));
        assert!(alike(&stepping(12), 4));
        assert!(alike(&stepping(68), 18));
        assert_eq!(stepping(72), oam_after(OamAccess::Read, 72));
        let stepped = stepping(16);
        for i in 0..2 {
            let [a, b, c, d] = [24, 32, 40, 36].map(|at| before[at + i]);
            assert_eq!(stepped[32 + i], (b & (a | c | d)) | (a & c & d));
        }
        assert!(alike(&stepped, 5));
    }

    #[test]
    fn a_cgb_colours_a_cartridge_without_cgb_support_through_bgp_and_obp() {
        let mut ppu = Ppu::new(true);
        ppu.compatible = true;
        ppu.load_compatibility_palettes(&[[1, 2, 3, 4], [5, 6, 7, 8], [9, 10, 11, 12]]);
        assert_eq!(
            [0xFF68, 0xFF6A].map(|addr| ppu.read_palette(addr)),
            [0xC8, 0xD0]
        );
        ppu.lcdc = 0x83;
        ppu.bgp = 0b00_01_10_11;
        ppu.obp0 = 0b11_10_01_00;
        ppu.obp1 = 0b01_11_10_00;
        let bg = |color| BgPixel::new(color, 0, false);
        let obj =
            |color, high_palette, behind_bg| ObjPixel::new(color, high_palette, behind_bg, 0, 0);
        let none = ObjPixel::default();
        assert_eq!(
            [0, 1, 2, 3].map(|c| ppu.mix_compatible(bg(c), none)),
            [4, 3, 2, 1]
        );
        assert_eq!(ppu.mix_compatible(bg(1), obj(2, false, false)), 7);
        assert_eq!(ppu.mix_compatible(bg(1), obj(2, true, false)), 12);
        // An object behind the background shows over its colour 0 only.
        assert_eq!(ppu.mix_compatible(bg(1), obj(2, false, true)), 3);
        assert_eq!(ppu.mix_compatible(bg(0), obj(2, false, true)), 7);
        // LCDC bit 0 blanks the background to its colour 0, as on a DMG.
        ppu.lcdc = 0x82;
        assert_eq!(ppu.mix_compatible(bg(3), none), 4);
        assert_eq!(ppu.mix_compatible(bg(3), obj(1, false, true)), 6);
        ppu.lcdc = 0x81;
        assert_eq!(ppu.mix_compatible(bg(1), obj(2, false, false)), 3);
    }

    #[test]
    fn a_cgb_s_scan_corrupts_nothing() {
        let mut ppu = Ppu::new(true);
        ppu.oam[8..16].fill(1);
        ppu.write(0xFF40, 0x80);
        ppu.tick(DOTS_PER_LINE + 4);
        let before = ppu.oam.clone();
        ppu.corrupt_oam(OamAccess::Write);
        assert_eq!(ppu.oam, before);
    }

    // LYC leaves 0 on a comparator dot and the LCD goes off before the next dot.
    #[test]
    fn a_cgb_s_old_lyc_does_not_outlive_the_lcd_going_off() {
        let mut ppu = Ppu::new(true);
        ppu.write(0xFF45, 0);
        ppu.write(0xFF41, 0x40);
        ppu.write(0xFF40, 0x91);
        ppu.tick(5 * DOTS_PER_LINE + 101);
        ppu.write(0xFF45, 0x40);
        ppu.tick(3);
        ppu.write(0xFF40, 0x11);
        assert_eq!(ppu.write(0xFF40, 0x91) & INT_STAT, 0);
    }

    #[test]
    fn a_cgb_closes_oam_to_writes_ahead_of_line_0() {
        let writable = |cgb, double_speed| {
            let mut ppu = Ppu::new(cgb);
            ppu.set_double_speed(double_speed);
            ppu.write(0xFF40, 0x91);
            for _ in 0..LINES - 1 {
                ppu.tick(DOTS_PER_LINE);
            }
            ppu.tick(NEXT_LINE_DOT);
            let before = ppu.oam_writable();
            ppu.tick(1);
            (before, ppu.oam_writable())
        };
        assert_eq!(writable(true, false), (true, false));
        assert_eq!(writable(true, true), (true, false));
        assert_eq!(writable(false, false), (true, true));
    }

    // The LCD goes off on the dot line 0's match ends, and comes back on with LY=LYC.
    #[test]
    fn the_lcd_going_off_as_a_match_ends_leaves_the_line_down() {
        let mut ppu = Ppu::new(false);
        ppu.write(0xFF45, 0);
        ppu.write(0xFF41, 0x40);
        ppu.write(0xFF40, 0x91);
        ppu.tick(MATCH_END_DOT);
        assert_eq!(ppu.write(0xFF40, 0x11), 0);
        assert_eq!(ppu.write(0xFF40, 0x91), INT_STAT);
    }

    // The first dot of line 1, from 440 on, that finds OAM closed to a read and to a write.
    #[test]
    fn oam_closes_ahead_of_the_next_line_by_model_and_speed() {
        let closing = |cgb, double_speed| {
            let first = |holds: fn(&Ppu) -> bool| {
                let mut ppu = Ppu::new(cgb);
                ppu.set_double_speed(double_speed);
                ppu.write(0xFF40, 0x91);
                ppu.tick(DOTS_PER_LINE + 440);
                (440..DOTS_PER_LINE).find(|_| {
                    let held = holds(&ppu);
                    ppu.tick(1);
                    held
                })
            };
            (
                first(|ppu| !ppu.oam_accessible()),
                first(|ppu| !ppu.oam_writable()),
            )
        };
        assert_eq!(closing(false, false), (Some(451), None));
        assert_eq!(closing(true, false), (Some(452), Some(452)));
        assert_eq!(closing(true, true), (Some(453), Some(452)));
    }

    #[test]
    fn vram_stays_open_for_the_dots_counted_on() {
        for (cgb, double_speed) in [(false, false), (true, false), (true, true)] {
            let mut ppu = Ppu::new(cgb);
            ppu.set_double_speed(double_speed);
            ppu.write(0xFF40, 0x93);
            ppu.write(0xFF4B, 0x50);
            let frame = DOTS_PER_LINE as usize * LINES as usize;
            let (mut closed, mut open) = (vec![], vec![]);
            for _ in 0..2 * frame {
                closed.push(ppu.drawing() || !ppu.vram_writable());
                open.push(ppu.vram_open_dots());
                ppu.tick(1);
            }
            for dot in 0..frame {
                let end = (dot + open[dot] as usize).min(closed.len() - 1);
                assert!(
                    !closed[dot + 1..=end].contains(&true),
                    "{cgb} {double_speed} {dot}"
                );
            }
            assert!(open[frame + 144 * DOTS_PER_LINE as usize] > 10 * DOTS_PER_LINE as u32);
        }
    }

    // What an object at the screen's left edge adds to mode 3 with the window at each WX.
    #[test]
    fn an_object_behind_a_window_s_hidden_pixels_waits_by_the_window_s_tiles() {
        for (cgb, double_speed) in [(false, false), (true, false), (true, true)] {
            let mode3 = |wx: u8, oam: &[u8]| {
                let mut ppu = Ppu::new(cgb);
                ppu.set_double_speed(double_speed);
                ppu.oam[..oam.len()].copy_from_slice(oam);
                ppu.write(0xFF4B, wx);
                ppu.write(0xFF40, 0xB3);
                ppu.tick(DOTS_PER_LINE);
                let mut dots = 0;
                for _ in 0..DOTS_PER_LINE {
                    ppu.tick(1);
                    dots += u32::from(ppu.mode == Mode::Drawing);
                }
                dots
            };
            let added = |wx| mode3(wx, &[17, 8, 0, 0]) - mode3(wx, &[]);
            assert_eq!([7, 6, 5, 4, 3, 2].map(added), [11, 10, 9, 8, 7, 6]);
            // One that took the line's first fetch has no hidden pixels left to wait for.
            assert_eq!([0, 1].map(added), [6, 6]);
            // One hanging off the left edge adds the same at each of them.
            let hanging = |wx| mode3(wx, &[17, 4, 0, 0]) - mode3(wx, &[]);
            assert_eq!(hanging(1), hanging(0));
        }
    }

    // What SCX's low bits add to mode 3 with the window on from the left edge.
    #[test]
    fn a_scrolled_line_costs_a_window_at_wx_0_a_dot_more() {
        let mode3 = |wx: u8, scx: u8| {
            let mut ppu = Ppu::new(false);
            ppu.write(0xFF4B, wx);
            ppu.write(0xFF43, scx);
            ppu.write(0xFF40, 0xB1);
            ppu.tick(DOTS_PER_LINE);
            let mut dots = 0;
            for _ in 0..DOTS_PER_LINE {
                ppu.tick(1);
                dots += u32::from(ppu.mode == Mode::Drawing);
            }
            dots
        };
        let scrolled = |wx| [1, 3, 7].map(|scx| mode3(wx, scx) - mode3(wx, 0));
        assert_eq!(scrolled(0), [2, 4, 8]);
        assert_eq!(scrolled(1), [1, 3, 7]);
        assert_eq!(scrolled(2), [1, 3, 7]);
    }

    // WX goes from 0 to 250 on one of mode 3's first dots, around the one the window settles on.
    #[test]
    fn a_window_s_held_first_pixel_goes_by_the_wx_it_settled_with() {
        for dot in 80..96 {
            let mut ppu = Ppu::new(true);
            ppu.write(0xFF4B, 0);
            ppu.write(0xFF40, 0xB1);
            ppu.tick(DOTS_PER_LINE + dot);
            ppu.write(0xFF4B, 250);
            let mut drawing = 0;
            for _ in dot..DOTS_PER_LINE {
                ppu.tick(1);
                drawing += u32::from(ppu.mode == Mode::Drawing);
            }
            assert!(drawing < 200, "mode 3 runs {drawing} dots from dot {dot}");
        }
    }

    #[test]
    fn hidden_objects_do_not_hold_up_mode_3() {
        let object = [17, 165, 0, 0];
        assert_eq!(mode3_seen(&object, 0x91), mode3_seen(&[], 0x91));
        assert!(mode3_seen(&object, 0x93) > mode3_seen(&[], 0x93));
    }

    // Entry 1 is scanned on line 1's dot 2. Mode 3 is longer if the scan took it.
    #[test]
    fn the_scan_finds_no_entry_while_dma_has_oam() {
        let mode3 = |y: u8, held_from: Option<u16>| {
            let mut ppu = Ppu::new(false);
            ppu.oam[4..6].copy_from_slice(&[y, 80]);
            ppu.write(0xFF40, 0x93);
            ppu.tick(DOTS_PER_LINE);
            let mut drawn = 0;
            for dot in 0..DOTS_PER_LINE {
                if held_from == Some(dot) {
                    ppu.hold_oam(true);
                }
                if dot == 20 {
                    ppu.hold_oam(false);
                }
                ppu.tick(1);
                drawn += u32::from(ppu.mode == Mode::Drawing);
            }
            drawn
        };
        let (without, with) = (mode3(0, None), mode3(17, None));
        assert!(with > without);
        assert_eq!(mode3(17, Some(2)), without);
        assert_eq!(mode3(17, Some(3)), with);
    }

    #[test]
    fn a_cgb_fetches_objects_that_are_switched_off() {
        let object = [17, 80, 0, 0];
        let mode3 = |cgb, oam: &[u8], lcdc| mode3_seen_on(&mut Ppu::new(cgb), oam, lcdc);
        assert_eq!(mode3(true, &object, 0x91), mode3(true, &object, 0x93));
        assert_eq!(mode3(false, &object, 0x91), mode3(false, &[], 0x91));
    }

    // STAT's mode 0 against the PPU's own, on line 1: how many dots early it shows.
    fn mode_0_lead(oam: &[u8], lcdc: u8, wx: u8) -> u32 {
        let mut ppu = Ppu::new(false);
        ppu.oam[..oam.len()].copy_from_slice(oam);
        ppu.write(0xFF4B, wx);
        ppu.write(0xFF40, lcdc);
        while ppu.ly != 1 || ppu.mode != Mode::Drawing {
            ppu.tick(1);
        }
        let mut lead = 0;
        while ppu.mode == Mode::Drawing {
            lead = if ppu.read(0xFF41) & 3 == 0 {
                lead + 1
            } else {
                0
            };
            ppu.tick(1);
        }
        lead
    }

    #[test]
    fn stat_shows_mode_0_three_dots_before_mode_3_ends() {
        let object = [17, 165, 0, 0];
        for (oam, lcdc, wx) in [
            (&[][..], 0x91, 0),
            (&object[..], 0x93, 0),
            (&object[..], 0x91, 0),
            (&[][..], 0xB1, 166),
        ] {
            assert_eq!(mode_0_lead(oam, lcdc, wx), 3, "LCDC={lcdc:#04x} WX={wx}");
        }
    }

    #[test]
    fn writes_open_as_stat_shows_mode_0() {
        let mut ppu = Ppu::new(false);
        ppu.write(0xFF40, 0x91);
        while ppu.ly != 1 || ppu.mode != Mode::Drawing {
            ppu.tick(1);
        }
        while ppu.read(0xFF41) & 3 == 3 {
            assert!(!ppu.vram_writable() && !ppu.oam_writable());
            ppu.tick(1);
        }
        assert_eq!(ppu.mode, Mode::Drawing);
        assert!(ppu.vram_writable() && ppu.oam_writable());
    }

    #[test]
    fn a_window_on_the_last_pixel_lengthens_mode_3_on_a_cgb_only() {
        for cgb in [false, true] {
            let mode3 = |wx| {
                let mut ppu = Ppu::new(cgb);
                ppu.write(0xFF4B, wx);
                mode3_seen_on(&mut ppu, &[], 0xB1)
            };
            assert_eq!(mode3(166) > mode3(167), cgb, "cgb={cgb}");
        }
    }

    // WY is 0: a window enabled once line 0 no longer meets it is not drawn on line 1.
    #[test]
    fn the_window_needs_wy_to_meet_ly_while_it_is_enabled() {
        let mode3 = |enabled_at| {
            let mut ppu = Ppu::new(false);
            ppu.write(0xFF4B, 7);
            ppu.write(0xFF40, 0x91);
            ppu.tick(enabled_at);
            mode3_seen_on(&mut ppu, &[], 0xB1)
        };
        assert!(mode3(MATCH_END_DOT - 12) > mode3(MATCH_END_DOT + 1));
    }

    // WY set to the line being drawn, on the last dot that still starts the window at WX=7 and
    // on the next.
    #[test]
    fn the_y_condition_reaches_the_window_two_dots_late() {
        let mode_3_end = |written_at: u16| {
            let mut ppu = Ppu::new(false);
            ppu.write(0xFF4A, 0xFF);
            ppu.write(0xFF4B, 7);
            ppu.write(0xFF40, 0xB1);
            ppu.tick(2 * DOTS_PER_LINE + written_at);
            ppu.write(0xFF4A, 2);
            let mut dot = written_at;
            while ppu.read(0xFF41) & 3 == 3 {
                ppu.tick(1);
                dot += 1;
            }
            dot
        };
        assert!(mode_3_end(OAM_SCAN_DOTS + 9) > mode_3_end(OAM_SCAN_DOTS + 10));
    }

    fn stat_interrupts(ppu: &mut Ppu, dots: u16) -> u32 {
        (0..dots).filter(|_| ppu.tick(1) & INT_STAT != 0).count() as u32
    }

    #[test]
    fn mode_0_before_the_first_mode_3_is_not_an_hblank() {
        let mut ppu = Ppu::new(false);
        ppu.write(0xFF45, 0xFF);
        ppu.write(0xFF41, 0x08);
        assert_eq!(ppu.write(0xFF40, 0x91), 0);
        assert_eq!(stat_interrupts(&mut ppu, OAM_SCAN_DOTS), 0);
        assert_eq!(stat_interrupts(&mut ppu, DOTS_PER_LINE - OAM_SCAN_DOTS), 1);
    }

    #[test]
    fn mode_2_source_is_down_during_the_scan() {
        let mut ppu = Ppu::new(false);
        ppu.write(0xFF45, 0xFF);
        ppu.write(0xFF40, 0x91);
        ppu.tick(DOTS_PER_LINE + 20);
        assert_eq!(ppu.read(0xFF41) & 3, 2);
        assert_eq!(ppu.write(0xFF41, 0x20), 0);
        assert_eq!(stat_interrupts(&mut ppu, DOTS_PER_LINE), 1);
    }

    #[test]
    fn writing_stat_in_hblank_raises_an_interrupt_on_a_dmg_only() {
        for (cgb, raised) in [(false, INT_STAT), (true, 0)] {
            let mut ppu = Ppu::new(cgb);
            ppu.write(0xFF45, 0xFF);
            ppu.write(0xFF40, 0x91);
            ppu.tick(DOTS_PER_LINE + 300);
            assert_eq!(ppu.read(0xFF41) & 3, 0);
            assert_eq!(ppu.write(0xFF41, 0x00), raised, "cgb={cgb}");
        }
    }

    // Disabling the mode 0 interrupt on the dot mode 0 begins, and a dot later.
    #[test]
    fn a_dmg_takes_a_stat_write_ahead_of_a_mode_0_beginning_on_its_dot() {
        let lcd_on = |cgb| {
            let mut ppu = Ppu::new(cgb);
            ppu.write(0xFF45, 0xFF);
            ppu.write(0xFF41, 0x08);
            ppu.write(0xFF40, 0x91);
            ppu.tick(DOTS_PER_LINE + OAM_SCAN_DOTS);
            ppu
        };
        let mut probe = lcd_on(false);
        let mut mode_3_dots = 0;
        while probe.read(0xFF41) & 3 == 3 {
            probe.tick(1);
            mode_3_dots += 1;
        }
        for (cgb, late, raised) in [(false, 0, 0), (false, 1, 1), (true, 0, 1), (true, 1, 1)] {
            let mut ppu = lcd_on(cgb);
            let before = stat_interrupts(&mut ppu, mode_3_dots - 1 + late);
            let on_write = (ppu.tick_writing_stat(0x00) & INT_STAT != 0) as u32;
            assert_eq!(before + on_write, raised, "cgb={cgb} late={late}");
        }
    }

    // The LCD turned on with STAT and LYC set, stopped as line `line`'s dot `dot` is next.
    fn stopped_before(cgb: bool, stat: u8, lyc: u8, line: u16, dot: u16) -> Ppu {
        let mut ppu = Ppu::new(cgb);
        ppu.write(0xFF45, lyc);
        ppu.write(0xFF41, stat);
        ppu.write(0xFF40, 0x91);
        for _ in 0..line {
            ppu.tick(DOTS_PER_LINE);
        }
        ppu.tick(dot - 1);
        ppu
    }

    #[test]
    fn a_double_speed_access_finds_mode_3_over_a_dot_later() {
        let opens = |double_speed, open: fn(&Ppu) -> bool| {
            let mut ppu = Ppu::new(true);
            ppu.set_double_speed(double_speed);
            ppu.write(0xFF40, 0x91);
            ppu.tick(DOTS_PER_LINE + 100);
            let mut dot = 100;
            while !open(&ppu) {
                ppu.tick(1);
                dot += 1;
            }
            dot
        };
        let accesses: [fn(&Ppu) -> bool; 4] = [
            Ppu::vram_accessible,
            Ppu::vram_writable,
            Ppu::oam_accessible,
            Ppu::oam_writable,
        ];
        for open in accesses {
            assert_eq!(opens(true, open), opens(false, open) + 1);
        }
    }

    // The last dot of line 1 on which a CGB's write enabling one source raises its interrupt.
    #[test]
    fn a_cgb_s_stat_write_finds_a_source_up_on_the_dot_it_ends() {
        let last = |double_speed, source: u8| {
            (440..DOTS_PER_LINE).rev().find(|&dot| {
                let mut ppu = Ppu::new(true);
                ppu.set_double_speed(double_speed);
                ppu.write(0xFF45, 1);
                ppu.write(0xFF40, 0x91);
                ppu.tick(DOTS_PER_LINE + dot - 1);
                ppu.tick_writing_stat(source) != 0
            })
        };
        assert_eq!([false, true].map(|speed| last(speed, 0x40)), [Some(452); 2]);
        assert_eq!(
            [false, true].map(|speed| last(speed, 0x08)),
            [Some(452), Some(451)]
        );
        assert_eq!([false, true].map(|speed| last(speed, 0x20)), [Some(454); 2]);
    }

    // LY=LYC is on for line 2 and switched off by a write landing on line 1's dot 452 or 453.
    #[test]
    fn a_cgb_s_stat_write_comes_after_what_is_requested_on_its_dot() {
        let raised = |dot: u16| {
            let mut ppu = Ppu::new(true);
            ppu.write(0xFF45, 2);
            ppu.write(0xFF41, 0x40);
            ppu.write(0xFF40, 0x91);
            ppu.tick(DOTS_PER_LINE + dot - 1);
            (ppu.tick_writing_stat(0) | ppu.tick(8)) & INT_STAT != 0
        };
        assert_eq!([452, 453].map(raised), [false, true]);
    }

    // LY=LYC is added to mode 1's source by a write landing on line 153's dots, with LYC 0: an
    // interrupt comes only once mode 1's source is down.
    #[test]
    fn a_cgb_s_stat_write_in_double_speed_finds_mode_1_ended_a_dot_ahead() {
        let raised = |double_speed, dot: u16| {
            let mut ppu = Ppu::new(true);
            ppu.set_double_speed(double_speed);
            ppu.write(0xFF45, 0);
            ppu.write(0xFF41, 0x10);
            ppu.write(0xFF40, 0x91);
            for _ in 0..LINES - 1 {
                ppu.tick(DOTS_PER_LINE);
            }
            ppu.tick(dot - 1);
            ppu.tick_writing_stat(0x50) & INT_STAT != 0
        };
        assert_eq!([452, 453].map(|dot| raised(true, dot)), [false, true]);
        assert_eq!([453, 454].map(|dot| raised(false, dot)), [false, true]);
    }

    // STAT is written with the value it holds on each dot of a line and its neighbours' ends.
    #[test]
    fn a_cgb_s_stat_write_of_the_value_it_holds_changes_nothing() {
        for (double_speed, stat, line) in [(true, 0x50, 143), (false, 0x08, 1), (false, 0x60, 2)] {
            let interrupts = |rewritten: Option<u16>| {
                let mut ppu = Ppu::new(true);
                ppu.set_double_speed(double_speed);
                ppu.write(0xFF45, line as u8);
                ppu.write(0xFF41, stat);
                ppu.write(0xFF40, 0x91);
                ppu.tick(line * DOTS_PER_LINE - 20);
                let mut raised = Vec::new();
                for dot in 0..DOTS_PER_LINE + 40 {
                    let stat_raised = if rewritten == Some(dot) {
                        ppu.tick_writing_stat(stat)
                    } else {
                        ppu.tick(1)
                    };
                    if stat_raised & INT_STAT != 0 {
                        raised.push(dot);
                    }
                }
                raised
            };
            for dot in 0..DOTS_PER_LINE + 40 {
                assert_eq!(interrupts(Some(dot)), interrupts(None), "{stat:02x} {dot}");
            }
        }
    }

    // The LCD goes off between a line's request for HBlank DMA and its mode 0.
    #[test]
    fn an_hblank_dma_request_does_not_outlast_the_lcd_going_off() {
        let mut ppu = Ppu::new(true);
        ppu.write(0xFF40, 0x91);
        ppu.tick(DOTS_PER_LINE);
        while !ppu.in_hblank() {
            ppu.tick(1);
        }
        assert!(ppu.mode == Mode::Drawing);
        ppu.write(0xFF40, 0x11);
        ppu.write(0xFF40, 0x91);
        while ppu.mode != Mode::Drawing {
            ppu.tick(1);
        }
        assert!(!ppu.in_hblank());
    }

    #[test]
    fn a_hold_with_the_lcd_off_does_not_delay_the_next_frame() {
        let mut ppu = Ppu::new(true);
        ppu.hold(3);
        ppu.write(0xFF40, 0x91);
        ppu.tick(4);
        assert_eq!(ppu.line_dot(), 4);
    }

    // STAT's low three bits and LY on the dots where they change, with LYC set to the line to
    // come. In double speed the dot is the one a read is taken on, one before its cycle ends.
    #[test]
    fn stat_and_ly_read_the_line_to_come_ahead_of_it() {
        let at = |double_speed, line: u16, dot: u16| {
            let mut ppu = Ppu::new(true);
            ppu.set_double_speed(double_speed);
            ppu.write(0xFF45, line as u8 + 1);
            ppu.write(0xFF40, 0x91);
            for _ in 0..line {
                ppu.tick(DOTS_PER_LINE);
            }
            ppu.tick(dot);
            ppu
        };
        let stat = |double_speed, line, dot| at(double_speed, line, dot).read(0xFF41) & 7;
        assert_eq!([452, 453, 454].map(|dot| stat(false, 1, dot)), [0, 2, 6]);
        assert_eq!([451, 452, 453].map(|dot| stat(true, 1, dot)), [0, 2, 6]);
        assert_eq!([453, 454].map(|dot| stat(false, 143, dot)), [0, 5]);
        assert_eq!([453, 454].map(|dot| stat(false, 152, dot)), [1, 5]);
        assert_eq!([452, 453].map(|dot| stat(false, 153, dot)), [0, 2]);
        assert_eq!([76, 77].map(|dot| stat(false, 1, dot) & 3), [2, 3]);
        assert_eq!([75, 76].map(|dot| stat(true, 1, dot) & 3), [2, 3]);
        assert_eq!([78, 79].map(|dot| stat(false, 0, dot) & 3), [0, 3]);
        assert_eq!([77, 78].map(|dot| stat(true, 0, dot) & 3), [0, 3]);
        let ly = |double_speed, dot| at(double_speed, 5, dot).read(0xFF44);
        // At normal speed the bits the two lines share are read a dot longer.
        assert_eq!([449, 450, 451, 452].map(|dot| ly(false, dot)), [5, 4, 4, 6]);
        assert_eq!([449, 450, 451].map(|dot| ly(true, dot)), [5, 4, 6]);
    }

    // STAT and LY as read on line 153's dots, with LYC 153 and with LYC 0.
    #[test]
    fn line_153_is_ly_153_for_four_dots_and_reads_as_ly_0_from_its_sixth() {
        let read = |lyc, dot: u16, addr| stopped_before(false, 0x00, lyc, 153, dot + 1).read(addr);
        let flag = |lyc, dot| read(lyc, dot, 0xFF41) & 4 != 0;
        assert_eq!(read(0xFF, 0, 0xFF44), 0);
        assert_eq!([0, 3, 4].map(|dot| flag(153, dot)), [true, true, false]);
        assert_eq!(
            [4, 5, 6, 455].map(|dot| flag(0, dot)),
            [false, false, true, true]
        );
        assert_eq!(read(0xFF, MATCH_END_DOT - 1, 0xFF41) & 3, 1);
        assert_eq!(read(0xFF, MATCH_END_DOT, 0xFF41) & 3, 0);
    }

    #[test]
    fn ly_lyc_drops_at_a_vblank_line_s_end_too() {
        let flag = |dot: u16| stopped_before(false, 0x00, 146, 146, dot + 1).read(0xFF41) & 4 != 0;
        assert_eq!([MATCH_END_DOT - 1, MATCH_END_DOT].map(flag), [true, false]);
    }

    #[test]
    fn line_153_requests_ly_0_a_dot_after_it_stops_being_ly_153() {
        let mut ppu = stopped_before(false, 0x40, 0, 153, 1);
        assert_eq!(stat_interrupts(&mut ppu, LAST_LINE_LY_DOTS), 0);
        assert_eq!(stat_interrupts(&mut ppu, 1), 1);
        assert_eq!(stat_interrupts(&mut ppu, 2 * DOTS_PER_LINE), 0);
    }

    #[test]
    fn mode_2_source_leads_into_line_144_and_hands_over_to_mode_1() {
        for cgb in [false, true] {
            let mut ppu = stopped_before(cgb, 0x20, 0xFF, 143, NEXT_LINE_DOT);
            assert_eq!(stat_interrupts(&mut ppu, 1), 1, "cgb={cgb}");
            let mut ppu = stopped_before(cgb, 0x30, 0xFF, 143, NEXT_LINE_DOT);
            assert_eq!(stat_interrupts(&mut ppu, DOTS_PER_LINE), 1, "cgb={cgb}");
        }
        let mut ppu = stopped_before(true, 0x00, 0xFF, 143, LINE_IRQ_DOT);
        assert_eq!(ppu.tick_writing_stat(0x20) & INT_STAT, 0);
    }

    #[test]
    fn mode_0_source_falls_before_the_next_line_is_requested() {
        let mut ppu = stopped_before(false, 0x48, 2, 1, OAM_SCAN_DOTS);
        assert_eq!(stat_interrupts(&mut ppu, DOTS_PER_LINE - OAM_SCAN_DOTS), 2);
    }

    // Swapping the LY=LYC interrupt for mode 2's on the dot the flag drops.
    #[test]
    fn a_dmg_takes_a_stat_write_ahead_of_ly_lyc_dropping_on_its_dot() {
        let mut ppu = stopped_before(false, 0x40, 1, 1, MATCH_END_DOT);
        assert_eq!(ppu.tick_writing_stat(0x20) & INT_STAT, 0);
        assert_eq!(stat_interrupts(&mut ppu, 8), 0);
    }

    #[test]
    fn line_143_hands_mode_0_source_over_to_mode_1() {
        let mut ppu = stopped_before(false, 0x18, 0xFF, 143, OAM_SCAN_DOTS);
        assert_eq!(stat_interrupts(&mut ppu, DOTS_PER_LINE), 1);
    }

    // Enabling the mode 1 interrupt on the dot line 0 is requested.
    #[test]
    fn mode_1_source_falls_as_line_0_is_requested() {
        let mut ppu = stopped_before(true, 0x00, 0xFF, 153, LINE_IRQ_DOT);
        assert_eq!(ppu.tick_writing_stat(0x10) & INT_STAT, 0);
        assert_eq!(stat_interrupts(&mut ppu, DOTS_PER_LINE), 0);
    }

    // The write lands on the dot mode 1 is requested: taken with it, there is no edge.
    #[test]
    fn a_cgb_takes_a_stat_write_together_with_its_dot_line_events() {
        for (stat, value) in [(0x10, 0x00), (0x18, 0x10)] {
            let mut ppu = stopped_before(true, stat, 0xFF, 143, LINE_IRQ_DOT);
            let on_write = ppu.tick_writing_stat(value) & INT_STAT;
            assert_eq!(on_write, 0, "STAT {stat:#04x} to {value:#04x}");
            assert_eq!(stat_interrupts(&mut ppu, DOTS_PER_LINE), 0);
        }
    }

    #[test]
    fn window_left_of_wx_7_is_clipped() {
        for (wx, first_lit) in [(7, 0), (0, 1), (3, 4)] {
            let mut ppu = Ppu::new(false);
            ppu.write_vram(3 * 16, 0x80);
            ppu.vram_mut()[0x1C00..0x2000].fill(3);
            ppu.write(0xFF4B, wx);
            ppu.write(0xFF40, 0xF1);
            let line = render(&mut ppu);
            assert_eq!(
                line.iter().position(|&s| s != 0),
                Some(first_lit),
                "WX={wx}"
            );
        }
    }
}
