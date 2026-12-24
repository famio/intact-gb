use std::rc::Rc;

use super::{
    Drawing, FetchStep, LAST_PIXEL_OBJECT_X, Line, ObjPixel, Regs, Sprite, WIDTH,
    sprite_row_address, tile_bits, tile_data_address, tile_pixels,
};

// Pixels from the line's end within which mode 0's interrupt is asked how far its end is.
const TAIL_PIXELS: u16 = 16;

/// What a line's mode 3 does from its start with the registers as they are throughout, which
/// a line whose timing goes by the same values does too: the pixels out after each dot, the
/// reads and object merges in order, and the drawing it ends with.
pub(in crate::ppu) struct Timeline {
    lx: Vec<u8>,
    // From dot `tail_from` on, the dots until mode 0's interrupt sees the line end; none when
    // that is where it ends.
    interrupt_ends: Vec<u8>,
    tail_from: usize,
    reads: Vec<Read>,
    // For each half of VRAM, the reads that may be the last in it, latest first, down to one
    // that surely is.
    last_reads: [Vec<Read>; 2],
    merges: Vec<u8>,
    // The map columns and objects the bytes the fetcher and the objects' fetch end with
    // came from.
    tile_from: Option<u8>,
    low_from: Option<u8>,
    high_from: Option<u8>,
    object_low_from: Option<u8>,
    object_high_from: Option<u8>,
    end: Drawing,
}

impl Timeline {
    fn dots(&self) -> usize {
        self.lx.len() - 1
    }

    #[cfg(any(debug_assertions, test))]
    pub fn same_timing(&self, other: &Timeline) -> bool {
        self.lx == other.lx
            && self.interrupt_ends == other.interrupt_ends
            && self.tail_from == other.tail_from
            && self.reads == other.reads
            && self.merges == other.merges
    }
}

/// A read that leaves something in the drawing: a tile number from a map column counted from
/// SCX's, the low or high byte of the tile there, or an object's.
#[derive(Clone, Copy, PartialEq)]
enum Read {
    Map(u8),
    Low(u8),
    High(u8),
    ObjLow(u8),
    ObjHigh(u8),
}

/// A line following a timeline `elapsed` dots into it, its drawing holding its start but for
/// the pixel count.
#[derive(Clone)]
pub(in crate::ppu) struct Plan {
    timeline: Rc<Timeline>,
    elapsed: u16,
}

impl PartialEq for Plan {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.timeline, &other.timeline) && self.elapsed == other.elapsed
    }
}

impl Plan {
    pub fn new(timeline: Rc<Timeline>) -> Self {
        Self {
            timeline,
            elapsed: 0,
        }
    }

    /// As `Drawing::pixels_left`.
    pub fn pixels_left(&self) -> u16 {
        (WIDTH - self.timeline.lx[self.elapsed as usize] as usize) as u16
    }

    fn dots_left(&self) -> u16 {
        (self.timeline.dots() - self.elapsed as usize) as u16
    }

    /// As `Drawing::dots_until_done`.
    pub fn dots_until_done(&self, limit: u16, for_interrupt: bool) -> u16 {
        if self.pixels_left() > limit {
            return limit;
        }
        let t = &self.timeline;
        let dots = if for_interrupt && !t.interrupt_ends.is_empty() {
            debug_assert!(limit <= TAIL_PIXELS);
            t.interrupt_ends[self.elapsed as usize - t.tail_from] as u16
        } else {
            self.dots_left()
        };
        dots.min(limit)
    }

    /// Whether the line's pixels to come leave one a dot.
    pub fn queued_to_end(&self) -> bool {
        self.dots_left() == self.pixels_left()
    }

    /// Passes up to `dots` dots, stopping on the first that has `pixels` out; how many.
    pub fn pass(&mut self, dots: u16, pixels: u8) -> u16 {
        let t = &self.timeline;
        let from = self.elapsed as usize;
        let last = (from + dots as usize).min(t.dots());
        let to = (from + t.lx[from..=last].partition_point(|&lx| lx < pixels)).min(last);
        self.elapsed = to as u16;
        (to - from) as u16
    }

    pub fn ended(&self) -> bool {
        self.elapsed as usize == self.timeline.dots()
    }
}

impl Drawing {
    /// Runs mode 3 from its start, where this must be, to its end as `dot` does, keeping what
    /// a plan needs. The line must neither draw the window nor have its tile data select
    /// change.
    pub fn record(&self, r: &Regs) -> Timeline {
        debug_assert!(self.mode3_dots == 0);
        let mut run = self.clone();
        let tail = self.sprites.iter().any(|s| s.x == LAST_PIXEL_OBJECT_X);
        let (mut lx, mut interrupt_ends, mut tail_from) = (vec![0], Vec::new(), 0);
        let (mut reads, mut merges, mut column) = (Vec::new(), Vec::new(), 0);
        let shift = r.scx >> 3;
        loop {
            if tail && run.pixels_left() <= TAIL_PIXELS {
                if interrupt_ends.is_empty() {
                    tail_from = lx.len() - 1;
                }
                interrupt_ends.push(run.run_until_done(r, u8::MAX as u16, true) as u8);
            }
            if run.done() {
                break;
            }
            let (step, dots) = (run.fetcher.step, run.fetcher.dots);
            let (fetch, high_at) = (run.sprite_fetch, run.sprite_high_at);
            run.dot(r);
            lx.push(run.lx);
            assert!(lx.len() < 1000, "mode 3 without an end");
            // An object's bytes are read, and its pixels merged as its fetch ends, ahead of the
            // background fetch's step; a fetch given up ends with neither.
            if let Some((index, remaining)) = fetch
                && (run.sprite_fetch.is_some() || remaining == 1)
            {
                let index = index as u8;
                if remaining == high_at + 2 {
                    reads.push(Read::ObjLow(index));
                }
                if remaining == high_at {
                    reads.push(Read::ObjHigh(index));
                }
                if remaining == 1 {
                    merges.push(index);
                }
            }
            // A step reads in its first dot.
            if (run.fetcher.step, run.fetcher.dots) == (step, 1) && dots == 0 {
                reads.push(match step {
                    FetchStep::Tile => {
                        column = (run.last_read[1] as u8 & 31).wrapping_sub(shift) & 31;
                        Read::Map(column)
                    }
                    FetchStep::Low => Read::Low(column),
                    FetchStep::High => Read::High(column),
                    FetchStep::Push => unreachable!(),
                });
            }
        }
        debug_assert!(run.window_start.is_none() && !run.fetcher.window);
        let mut t = Timeline {
            lx,
            interrupt_ends,
            tail_from,
            last_reads: [0, 1].map(|half| last_reads(&reads, half, r.lcdc & 0x10 != 0)),
            reads,
            merges,
            tile_from: None,
            low_from: None,
            high_from: None,
            object_low_from: None,
            object_high_from: None,
            end: run,
        };
        for &read in &t.reads {
            match read {
                Read::Map(column) => t.tile_from = Some(column),
                Read::Low(column) => t.low_from = Some(column),
                Read::High(column) => t.high_from = Some(column),
                Read::ObjLow(index) => t.object_low_from = Some(index),
                Read::ObjHigh(index) => t.object_high_from = Some(index),
            }
        }
        t
    }

    /// Keeps a planned line's pixel count where `plan` stands, for what asks how many are left;
    /// all else holds the line's start.
    pub fn stand_at(&mut self, plan: &Plan) {
        self.lx = plan.timeline.lx[plan.elapsed as usize];
    }

    /// The drawing a planned line started with.
    #[cfg(any(debug_assertions, test))]
    pub fn start(&self) -> Drawing {
        Drawing {
            lx: 0,
            ..self.clone()
        }
    }

    pub fn at_start(&self) -> bool {
        self.mode3_dots == 0
    }

    pub fn sprites(&self) -> &super::Sprites {
        &self.sprites
    }

    /// Runs a line from its start to where `plan` stands, putting its pixels out to `line`.
    pub fn settle(&mut self, plan: &Plan, r: &Regs, line: &mut impl Line) {
        self.lx = 0;
        #[cfg(any(debug_assertions, test))]
        let mut each = self.clone();
        let mut left = plan.elapsed;
        // As `draw_fresh` runs it, short of the lead it keeps from the end.
        while left > 0 && self.pixels_left() > 2 {
            let pixels = self.pixels_left() - 2;
            let with_object = self.object_tile(r, left, pixels, line);
            if with_object > 0 {
                left -= with_object;
                continue;
            }
            if self.waiting() {
                let waited = self.waiting_dots(r, left);
                left -= waited;
                if waited > 0 {
                    continue;
                }
            }
            let plain = self.plain_dots(r, left, pixels, line);
            if plain == 0 {
                let started = self.window_start_dots(r, left);
                if started > 0 {
                    left -= started;
                    continue;
                }
                if let Some(pixel) = self.dot_not_plain(r) {
                    line.pixel(pixel.x as usize, pixel.bg, pixel.obj);
                }
                left -= 1;
            }
            left -= plain;
        }
        for _ in 0..left {
            if let Some(pixel) = self.dot(r) {
                line.pixel(pixel.x as usize, pixel.bg, pixel.obj);
            }
        }
        #[cfg(any(debug_assertions, test))]
        {
            for _ in 0..plan.elapsed {
                each.dot(r);
            }
            assert!(*self == each, "a plan settled otherwise");
        }
    }

    /// The drawing a line at its start ends with when it has followed `plan` to its end: the
    /// timeline's, with what this line's VRAM and objects put in it.
    pub fn end_plan(&mut self, plan: &Plan, r: &Regs) {
        let t = &*plan.timeline;
        let (sprites, window_line) = (self.sprites, self.window_line);
        let (mut last_read, fetcher) = (self.last_read, self.fetcher.clone());
        let (sprite_low, sprite_high) = (self.sprite_low, self.sprite_high);
        self.clone_from(&t.end);
        for (sprite, ran) in self.sprites.iter_mut().zip(sprites.iter()) {
            *sprite = Sprite {
                fetched: sprite.fetched,
                ..*ran
            };
        }
        self.window_line = window_line;
        let scene = Scene::of(r);
        let object_at = |index: u8| sprite_row_address(r, sprites[index as usize]);
        // Each half of VRAM keeps the last address read in it.
        let unsigned = r.lcdc & 0x10 != 0;
        for (half, reads) in t.last_reads.iter().enumerate() {
            let found = reads.iter().find(|read| match read {
                Read::Low(column) | Read::High(column) if !unsigned => {
                    usize::from(r.vram[scene.map_at(*column)] < 0x80) == half
                }
                _ => true,
            });
            if let Some(&read) = found {
                last_read[half] = match read {
                    Read::Map(column) => scene.map_at(column),
                    Read::Low(column) => scene.data_at(r, scene.map_at(column)),
                    Read::High(column) => scene.data_at(r, scene.map_at(column)) + 1,
                    Read::ObjLow(index) => object_at(index),
                    Read::ObjHigh(index) => object_at(index) + 1,
                };
            }
        }
        self.last_read = last_read;
        let f = &mut self.fetcher;
        (f.tile, f.attrs) = match t.tile_from {
            Some(column) => {
                let at = scene.map_at(column);
                (r.vram[at], if r.cgb { r.vram[0x2000 + at] } else { 0 })
            }
            None => (fetcher.tile, fetcher.attrs),
        };
        let data = |column: u8| scene.data_at(r, scene.map_at(column));
        f.low = t
            .low_from
            .map_or(fetcher.low, |column| r.vram[data(column)]);
        f.high = t
            .high_from
            .map_or(fetcher.high, |column| r.vram[data(column) + 1]);
        self.sprite_low = t
            .object_low_from
            .map_or(sprite_low, |i| r.vram[object_at(i)]);
        self.sprite_high = t
            .object_high_from
            .map_or(sprite_high, |i| r.vram[object_at(i) + 1]);
        // What is left in the queues stands past the line's end, the background's all of one
        // tile.
        let queued = self.bg_fifo.len();
        if queued > 0 {
            let x = WIDTH + r.scx as usize;
            let at = scene.map + (x >> 3 & 31);
            let attrs = if r.cgb { r.vram[0x2000 + at] } else { 0 };
            let data = scene.data_at(r, at);
            let pixels = tile_pixels(r.vram[data], r.vram[data + 1], attrs);
            self.bg_fifo.clear();
            for &pixel in &pixels[x & 7..(x & 7) + queued] {
                self.bg_fifo.push_back(pixel);
            }
        }
        let queued = self.obj_fifo.len();
        if queued > 0 {
            let mut past = [ObjPixel::default(); 8];
            let by_slot = r.cgb && !r.compatible;
            for &index in &t.merges {
                merge(&mut past, WIDTH, r, sprites[index as usize], by_slot);
            }
            self.obj_fifo.clear();
            for &pixel in &past[..queued] {
                self.obj_fifo.push_back(pixel);
            }
        }
    }

    /// Puts out the pixels of a line at its start that follows `plan`, as running it does.
    pub fn draw_plan(&self, plan: &Plan, r: &Regs, line: &mut impl Line) {
        let t = &*plan.timeline;
        if r.lcdc & 0x02 == 0 || t.merges.is_empty() {
            return draw_background(r, line);
        }
        let mut objects = [ObjPixel::default(); WIDTH + 8];
        let mut lit = Lit::default();
        let by_slot = r.cgb && !r.compatible;
        for &index in &t.merges {
            let sprite = self.sprites[index as usize];
            let bits = merge(&mut objects, 0, r, sprite, by_slot);
            lit.set((sprite.x as usize).saturating_sub(8), bits);
        }
        let scene = Scene::of(r);
        let fine = (r.scx & 7) as usize;
        for tile in 0..=WIDTH / 8 {
            let at = scene.map + ((scene.scx >> 3) as usize + tile & 31);
            let attrs = if r.cgb { r.vram[0x2000 + at] } else { 0 };
            let data = tile_data_address(r.lcdc, r.vram[at], attrs, scene.row);
            let (low, high) = (r.vram[data], r.vram[data + 1]);
            let left = tile * 8;
            if left >= fine && left + 8 - fine <= WIDTH {
                let x = left - fine;
                line.tile(x, low, high, attrs);
                // An object's lit pixels go over the background's.
                let mut bits = lit.get(x);
                if bits != 0 {
                    let pixels = tile_pixels(low, high, attrs);
                    while bits != 0 {
                        let place = bits.trailing_zeros() as usize;
                        line.pixel(x + place, pixels[place], objects[x + place]);
                        bits &= bits - 1;
                    }
                }
                continue;
            }
            let pixels = tile_pixels(low, high, attrs);
            let places = fine.saturating_sub(left)..8.min(WIDTH + fine - left);
            for (place, &bg) in pixels
                .iter()
                .enumerate()
                .take(places.end)
                .skip(places.start)
            {
                let x = left + place - fine;
                let obj = objects[x];
                if obj.color() != 0 {
                    line.pixel(x, bg, obj);
                } else {
                    line.background(x, bg);
                }
            }
        }
    }
}

// `draw_plan` for a line that puts out no object pixels.
fn draw_background(r: &Regs, line: &mut impl Line) {
    let scene = Scene::of(r);
    let fine = (r.scx & 7) as usize;
    for tile in 0..=WIDTH / 8 {
        let at = scene.map + ((scene.scx >> 3) as usize + tile & 31);
        let attrs = if r.cgb { r.vram[0x2000 + at] } else { 0 };
        let data = tile_data_address(r.lcdc, r.vram[at], attrs, scene.row);
        let (low, high) = (r.vram[data], r.vram[data + 1]);
        let left = tile * 8;
        if left >= fine && left + 8 - fine <= WIDTH {
            line.tile(left - fine, low, high, attrs);
            continue;
        }
        let pixels = tile_pixels(low, high, attrs);
        for place in fine.saturating_sub(left)..8.min(WIDTH + fine - left) {
            line.background(left + place - fine, pixels[place]);
        }
    }
}

// The object pixels lit on a line, a bit each by X.
#[derive(Default)]
struct Lit([u64; 3]);

impl Lit {
    fn set(&mut self, x: usize, bits: u8) {
        let (word, shift) = (x / 64, x % 64);
        self.0[word] |= (bits as u64) << shift;
        if shift > 56 {
            self.0[word + 1] |= (bits as u64) >> (64 - shift);
        }
    }

    fn get(&self, x: usize) -> u8 {
        let (word, shift) = (x / 64, x % 64);
        let mut bits = self.0[word] >> shift;
        if shift > 56 {
            bits |= self.0[word + 1] << (64 - shift);
        }
        bits as u8
    }
}

// Where a line's background comes from.
struct Scene {
    map: usize,
    row: u8,
    scx: u8,
}

impl Scene {
    fn of(r: &Regs) -> Self {
        let row = r.ly.wrapping_add(r.scy);
        let map = if r.lcdc & 0x08 != 0 { 0x1C00 } else { 0x1800 } + (row >> 3) as usize * 32;
        Self {
            map,
            row: row & 7,
            scx: r.scx,
        }
    }

    // The map entry `column` tiles on from SCX's.
    fn map_at(&self, column: u8) -> usize {
        self.map + (column.wrapping_add(self.scx >> 3) & 31) as usize
    }

    fn data_at(&self, r: &Regs, at: usize) -> usize {
        let attrs = if r.cgb { r.vram[0x2000 + at] } else { 0 };
        tile_data_address(r.lcdc, r.vram[at], attrs, self.row)
    }
}

// The reads, latest first, that may be the last in a half of VRAM, down to one that surely is:
// maps lie in its upper half and objects in its lower, a tile's data with $8800 addressing in
// either, as its number has it.
fn last_reads(reads: &[Read], half: usize, unsigned: bool) -> Vec<Read> {
    let mut found: Vec<Read> = Vec::new();
    for &read in reads.iter().rev() {
        let surely = match read {
            Read::Map(_) => half == 1,
            Read::ObjLow(_) | Read::ObjHigh(_) => half == 0,
            Read::Low(_) | Read::High(_) if unsigned => half == 0,
            Read::Low(column) | Read::High(column) => {
                // A column's earlier read is in the same half as its later one.
                let seen = found
                    .iter()
                    .any(|&known| matches!(known, Read::Low(c) | Read::High(c) if c == column));
                if !seen {
                    found.push(read);
                }
                continue;
            }
        };
        if surely {
            found.push(read);
            break;
        }
    }
    found
}

// An object's fetch merged into the pixels before it, `row` standing from `from` on: the first
// fetched keeps a pixel, or for a CGB cartridge the lowest OAM slot. Which of the eight from
// its left edge it lit.
fn merge(row: &mut [ObjPixel], from: usize, r: &Regs, sprite: Sprite, by_slot: bool) -> u8 {
    let left = (sprite.x as usize).saturating_sub(8);
    let mut lit = 0;
    if left + 8 <= from || left >= from + row.len() {
        return lit;
    }
    let at = sprite_row_address(r, sprite);
    let skip = 8u32.saturating_sub(sprite.x as u32);
    let colors = tile_bits(r.vram[at], r.vram[at + 1], sprite.attrs) as u32 >> (2 * skip);
    let (high_palette, behind_bg) = (sprite.attrs & 0x10 != 0, sprite.attrs & 0x80 != 0);
    let blank = ObjPixel::new(0, high_palette, behind_bg, sprite.attrs, sprite.slot).0;
    for place in 0..8 {
        let Some(pixel) = (left + place)
            .checked_sub(from)
            .and_then(|x| row.get_mut(x))
        else {
            continue;
        };
        let color = colors >> (2 * place) & 3;
        let wins = pixel.color() == 0 || (by_slot && sprite.slot < pixel.slot());
        if color != 0 && wins {
            *pixel = ObjPixel(blank | color as u16);
            lit |= 1 << place;
        }
    }
    lit
}
