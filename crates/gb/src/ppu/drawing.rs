use crate::WIDTH;
use crate::fifo::{Few, Fifo};
use crate::state::{Layout, Reader, Snapshot, StateError};

mod plan;
pub(super) use plan::{Plan, Timeline};

pub(super) const MAX_SPRITES_PER_LINE: usize = 10;
/// The objects the scan took for a line, in OAM's order.
pub(super) type Sprites = Few<Sprite, MAX_SPRITES_PER_LINE>;
const FETCH_STEP_DOTS: u8 = 2;
// Mode 3 starts with twice this many dots before a pixel can leave.
const STARTUP_FETCH_DOTS: u8 = 6;
/// Mode 3's first dots, on which no pixel leaves.
pub(super) const STARTUP_DOTS: u16 = 2 * STARTUP_FETCH_DOTS as u16;
// A CGB gives up a window switched off within so many dots of its start, and takes so many to
// go back to the background. In double speed the first is a dot more and the second a dot less.
const WINDOW_ABORT_WITHIN: u8 = 4;
const WINDOW_ABORT_DOTS: u8 = 2;
const LAST_PIXEL_OBJECT_X: u8 = WIDTH as u8 + 7;
// The dot of mode 3 from which a CGB at normal speed matches SCX's low bits; the others start
// a dot later, and all two dots later on the line the LCD comes on at.
const SCROLL_START_DOT: u16 = 2;
const FIRST_LINE_SCX_DOTS: u16 = 2;
// The WX that puts the window's first pixel on the line's last.
const LAST_PIXEL_WX: u8 = WIDTH as u8 + 6;

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Sprite {
    pub slot: u8,
    pub y: u8,
    pub x: u8,
    pub tile: u8,
    pub attrs: u8,
    pub fetched: bool,
}

/// A background pixel in a byte: its colour in the low two bits and, from a CGB's attribute
/// map, the tile's palette in the next three and its claim over objects in the top one. A
/// state holds the three apart, as `saved::BgPixel`.
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct BgPixel(u8);

impl BgPixel {
    pub fn new(color: u8, palette: u8, priority: bool) -> Self {
        Self(color & 3 | (palette & 7) << 2 | (priority as u8) << 7)
    }

    #[inline(always)]
    pub fn color(self) -> u8 {
        self.0 & 3
    }

    #[inline(always)]
    pub fn palette(self) -> u8 {
        self.0 >> 2 & 7
    }

    #[inline(always)]
    pub fn priority(self) -> bool {
        self.0 & 0x80 != 0
    }
}

/// An object's pixel in two bytes: its colour in the low two bits, then whether OBP1 colours
/// it and whether it goes behind the background, a bit each. For a CGB cartridge only, the
/// object's palette in the next three bits and from bit 8 its OAM slot, which decides
/// overlaps. A state holds the five apart, as `saved::ObjPixel`.
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct ObjPixel(u16);

impl ObjPixel {
    pub fn new(color: u8, high_palette: bool, behind_bg: bool, palette: u8, slot: u8) -> Self {
        let flags = (high_palette as u16) << 2 | (behind_bg as u16) << 3;
        Self((color & 3) as u16 | flags | ((palette & 7) as u16) << 4 | (slot as u16) << 8)
    }

    #[inline(always)]
    pub fn color(self) -> u8 {
        self.0 as u8 & 3
    }

    #[inline(always)]
    pub fn high_palette(self) -> bool {
        self.0 & 4 != 0
    }

    #[inline(always)]
    pub fn behind_bg(self) -> bool {
        self.0 & 8 != 0
    }

    #[inline(always)]
    pub fn palette(self) -> u8 {
        (self.0 >> 4) as u8 & 7
    }

    #[inline(always)]
    pub fn slot(self) -> u8 {
        (self.0 >> 8) as u8
    }
}

// The pixels as a state holds them, under the names it knows them by.
mod saved {
    #[derive(Default)]
    pub struct BgPixel {
        pub color: u8,
        pub palette: u8,
        pub priority: bool,
    }

    #[derive(Default)]
    pub struct ObjPixel {
        pub color: u8,
        pub high_palette: bool,
        pub behind_bg: bool,
        pub palette: u8,
        pub slot: u8,
    }

    crate::state::snapshot!(BgPixel {
        color: u8,
        palette: u8,
        priority: bool
    });
    crate::state::snapshot!(ObjPixel {
        color: u8,
        high_palette: bool,
        behind_bg: bool,
        palette: u8,
        slot: u8
    });
}

impl BgPixel {
    fn apart(self) -> saved::BgPixel {
        saved::BgPixel {
            color: self.color(),
            palette: self.palette(),
            priority: self.priority(),
        }
    }
}

impl ObjPixel {
    fn apart(self) -> saved::ObjPixel {
        saved::ObjPixel {
            color: self.color(),
            high_palette: self.high_palette(),
            behind_bg: self.behind_bg(),
            palette: self.palette(),
            slot: self.slot(),
        }
    }
}

impl Snapshot for BgPixel {
    fn layout(out: &mut String) {
        saved::BgPixel::layout(out);
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        self.apart().save_to(out);
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        let mut apart = self.apart();
        apart.load_from(r, from)?;
        // What would not fit its bits is no pixel.
        if apart.color > 3 || apart.palette > 7 {
            return Err(StateError::Corrupt);
        }
        *self = Self::new(apart.color, apart.palette, apart.priority);
        Ok(())
    }
}

impl Snapshot for ObjPixel {
    fn layout(out: &mut String) {
        saved::ObjPixel::layout(out);
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        self.apart().save_to(out);
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        let mut apart = self.apart();
        apart.load_from(r, from)?;
        if apart.color > 3 || apart.palette > 7 {
            return Err(StateError::Corrupt);
        }
        let s = apart;
        *self = Self::new(s.color, s.high_palette, s.behind_bg, s.palette, s.slot);
        Ok(())
    }
}

/// What mode 3 reads from the rest of the PPU in a dot.
pub(super) struct Regs<'a> {
    pub lcdc: u8,
    pub scx: u8,
    pub scy: u8,
    pub wx: u8,
    pub ly: u8,
    pub cgb: bool,
    /// A CGB drawing for a cartridge without CGB support.
    pub compatible: bool,
    /// A CGB at normal speed.
    pub slow_cgb: bool,
    pub double_speed: bool,
    pub first_line: bool,
    pub window_y_reached: bool,
    /// LCDC's tile data select bit changes at the end of this dot.
    pub tile_select_changing: bool,
    pub vram: &'a [u8],
}

/// A pixel leaving the FIFOs at `x`, with the LCDC the DMG's output sees for it.
#[derive(PartialEq)]
pub(super) struct Pixel {
    pub x: u8,
    pub bg: BgPixel,
    pub obj: ObjPixel,
    pub lcdc: u8,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum FetchStep {
    #[default]
    Tile,
    Low,
    High,
    Push,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct BeforeWindow {
    bg_fifo: Fifo<BgPixel>,
    fetcher: Fetcher,
    window_line: u8,
    window_drawn: bool,
    dots_left: u8,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Fetcher {
    step: FetchStep,
    dots: u8,
    column: u8,
    window: bool,
    tile: u8,
    attrs: u8,
    low: u8,
    high: u8,
}

impl Fetcher {
    fn dots_to_push(&self) -> u8 {
        let steps = match self.step {
            FetchStep::Tile => 3,
            FetchStep::Low => 2,
            FetchStep::High => 1,
            FetchStep::Push => 0,
        };
        steps * FETCH_STEP_DOTS - self.dots
    }

    fn new(window: bool) -> Self {
        Self {
            step: FetchStep::Tile,
            dots: 0,
            column: 0,
            window,
            tile: 0,
            attrs: 0,
            low: 0,
            high: 0,
        }
    }
}

// Something found from the rest when first asked for, which two that are otherwise equal may
// or may not have found yet.
#[derive(Clone, Copy)]
struct Found<T>(Option<T>);

impl<T> PartialEq for Found<T> {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// One line's mode 3: the background fetcher, the pixel FIFOs and the line's objects.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Drawing {
    /// Whether the last dot dropped a pixel the scroll hides.
    pub dropped: bool,
    /// The last tile number or tile data address read below $9000 and the last from $9000 up,
    /// as offsets into VRAM. It outlives the line.
    pub last_read: [usize; 2],
    sprites: Sprites,
    bg_fifo: Fifo<BgPixel>,
    obj_fifo: Fifo<ObjPixel>,
    fetcher: Fetcher,
    startup: u8,
    lx: u8,
    discard: u8,
    scroll_counter: u8,
    scroll_met: bool,
    mode3_dots: u16,
    sprite_fetch: Option<(usize, u8)>,
    sprite_high_at: u8,
    sprite_low: u8,
    sprite_high: u8,
    // Tiles (by position on the line) an earlier hanging object already waited for.
    penalized_tiles: Few<i16, MAX_SPRITES_PER_LINE>,
    window_clip: u8,
    lcdc_two_dots_ago: u8,
    // What an aborted window gives back, kept until its first tile is in.
    before_window: Option<BeforeWindow>,
    stalled: u8,
    window_hold: u8,
    for_interrupt: bool,
    left_window: Option<u8>,
    early_window: Option<u8>,
    window_start: Option<u8>,
    window_early: bool,
    window_deferred: bool,
    window_seen: bool,
    last_dot_lcdc: u8,
    past_wx: [u8; 3],
    past_y_reached: [bool; 3],
    /// The window row its fetches read, carried across lines.
    pub window_line: u8,
    /// Whether this line drew the window.
    pub window_drawn: bool,
    // Pixels from this one on that `plain_span` answered for, with the LCDC, Y condition and WX
    // it answered under. A state does not hold them, so one must be loaded into a fresh `Drawing`.
    plain_run: u8,
    plain_under: (u8, bool, u8),
    // The X of each of `sprites` as a bit, found when first asked for. A state does not hold
    // it, so one must be loaded into a fresh `Drawing`.
    object_columns: Found<[u64; 4]>,
    // Each of the line's objects' X while it is still to be fetched, then 0.
    object_xs: Found<[u8; 16]>,
}

crate::state::snapshot!(Sprite {
    slot: u8,
    y: u8,
    x: u8,
    tile: u8,
    attrs: u8,
    fetched: bool
});
crate::state::snapshot_enum!(FetchStep {
    Tile,
    Low,
    High,
    Push
});
crate::state::snapshot!(Fetcher {
    step: FetchStep,
    dots: u8,
    column: u8,
    window: bool,
    tile: u8,
    attrs: u8,
    low: u8,
    high: u8,
});
crate::state::snapshot!(BeforeWindow {
    bg_fifo: Fifo<BgPixel>,
    fetcher: Fetcher,
    window_line: u8,
    window_drawn: bool,
    dots_left: u8,
});
crate::state::snapshot!(Drawing {
    dropped: bool,
    last_read: [usize; 2],
    sprites: Sprites,
    bg_fifo: Fifo<BgPixel>,
    obj_fifo: Fifo<ObjPixel>,
    fetcher: Fetcher,
    startup: u8,
    lx: u8,
    discard: u8,
    scroll_counter: u8,
    scroll_met: bool,
    mode3_dots: u16,
    sprite_fetch: Option<(usize, u8)>,
    sprite_high_at: u8,
    sprite_low: u8,
    sprite_high: u8,
    penalized_tiles: Few<i16, MAX_SPRITES_PER_LINE>,
    window_clip: u8,
    lcdc_two_dots_ago: u8,
    before_window: Option<BeforeWindow>,
    stalled: u8,
    window_hold: u8,
    for_interrupt: bool,
    left_window: Option<u8>,
    early_window: Option<u8>,
    window_start: Option<u8>,
    window_early: bool,
    window_deferred: bool,
    window_seen: bool,
    last_dot_lcdc: u8,
    past_wx: [u8; 3],
    past_y_reached: [bool; 3],
    window_line: u8,
    window_drawn: bool,
} skip { plain_run, plain_under, object_columns, object_xs });

impl Drawing {
    pub fn new(sprites: Sprites, window_line: u8, last_read: [usize; 2]) -> Self {
        Self {
            dropped: false,
            last_read,
            sprites,
            bg_fifo: Fifo::default(),
            obj_fifo: Fifo::default(),
            fetcher: Fetcher::new(false),
            startup: 2 * STARTUP_FETCH_DOTS,
            lx: 0,
            discard: 0,
            scroll_counter: 0,
            scroll_met: false,
            mode3_dots: 0,
            sprite_fetch: None,
            sprite_high_at: 0,
            sprite_low: 0,
            sprite_high: 0,
            penalized_tiles: Few::default(),
            window_clip: 0,
            lcdc_two_dots_ago: 0,
            before_window: None,
            stalled: 0,
            window_hold: 0,
            for_interrupt: false,
            left_window: None,
            early_window: None,
            window_start: None,
            window_early: false,
            window_deferred: false,
            window_seen: false,
            last_dot_lcdc: 0,
            past_wx: [0; 3],
            past_y_reached: [false; 3],
            window_line,
            window_drawn: false,
            plain_run: 0,
            plain_under: (0, false, 0),
            object_columns: Found(None),
            object_xs: Found(None),
        }
    }

    pub fn sane(&self, vram: usize) -> bool {
        let bg = |_: &BgPixel| true;
        let obj = |p: &ObjPixel| p.slot() < 40;
        let before = self
            .before_window
            .as_ref()
            .is_none_or(|b| b.bg_fifo.iter().all(bg));
        self.sprites.len() <= MAX_SPRITES_PER_LINE
            && self.sprites.iter().all(|s| s.slot < 40)
            && self
                .sprite_fetch
                .is_none_or(|(index, _)| index < self.sprites.len())
            && self.last_read.iter().all(|&at| at < vram)
            && self.bg_fifo.iter().all(bg)
            && self.obj_fifo.iter().all(obj)
            && before
    }

    pub fn done(&self) -> bool {
        self.lx as usize == WIDTH
    }

    /// Pixels the line has yet to put out; one leaves in a dot at most.
    pub fn pixels_left(&self) -> u16 {
        (WIDTH - self.lx as usize) as u16
    }

    /// Whether mode 3 can end in `dots` dots.
    pub fn ends_within(&self, dots: u16) -> bool {
        self.pixels_left() <= dots
    }

    /// Dots until mode 3 ends, found by running a copy ahead with the registers as they are;
    /// `limit` when it ends later than that. The mode 0 interrupt goes by the end there would be
    /// without the objects and the window on the last pixel alone.
    pub fn dots_until_done(&self, r: &Regs, limit: u16, for_interrupt: bool) -> u16 {
        if !self.ends_within(limit) {
            return limit;
        }
        let last_pixel_window = self.window_start == Some(LAST_PIXEL_WX - 7);
        if for_interrupt && last_pixel_window {
            return 0;
        }
        let left = self.pixels_left();
        if self.queued_to_end(r) {
            #[cfg(any(debug_assertions, test))]
            assert!(self.run_until_done(r, limit, for_interrupt) == left);
            return left;
        }
        self.run_until_done(r, limit, for_interrupt)
    }

    /// Whether a window is to start on the line's last pixel, which mode 0's interrupt goes
    /// ahead of.
    pub fn last_pixel_window(&self) -> bool {
        self.window_start == Some(LAST_PIXEL_WX - 7)
    }

    /// Whether the line's pixels to come are plain and leave one a dot: all queued, or the
    /// tile after the queue's fetched in time to follow it.
    pub fn queued_to_end(&self, r: &Regs) -> bool {
        let left = self.pixels_left();
        // The fetch ahead is done by the dot the queue's last pixel leaves on, as each one
        // after it then is: it takes six dots to the queue's eight.
        let in_time = self.fetcher.dots_to_push() as usize <= self.bg_fifo.len();
        let queued = self.bg_fifo.len() as u16 >= left || (!self.bg_fifo.is_empty() && in_time);
        self.plain_under == (r.lcdc, r.window_y_reached, r.wx)
            && self.plain_run as u16 >= left
            && queued
            && (r.wx < 7 || r.wx - 7 < self.lx)
    }

    fn run_until_done(&self, r: &Regs, limit: u16, for_interrupt: bool) -> u16 {
        let mut ahead = self.clone();
        if for_interrupt {
            ahead.for_interrupt = true;
            for sprite in ahead.sprites.iter_mut() {
                sprite.fetched |= sprite.x == LAST_PIXEL_OBJECT_X;
            }
            ahead.object_columns = Found(None);
            ahead.object_xs = Found(None);
            ahead.sprite_fetch = ahead
                .sprite_fetch
                .filter(|&(index, _)| ahead.sprites[index].x != LAST_PIXEL_OBJECT_X);
        }
        for dots in 0..limit {
            if ahead.done() {
                return dots;
            }
            ahead.dot(r);
        }
        limit
    }

    fn abort_window(&mut self, r: &Regs) {
        if let Some(before) = self.before_window.take() {
            self.bg_fifo = before.bg_fifo;
            self.fetcher = before.fetcher;
            self.window_line = before.window_line;
            self.window_drawn = before.window_drawn;
            self.stalled = WINDOW_ABORT_DOTS - 1 - u8::from(r.double_speed);
        }
    }

    fn scrolled(&self) -> bool {
        self.scroll_met && self.discard == 0
    }

    /// Runs one dot of mode 3; the pixel that left, if one did.
    pub fn dot(&mut self, r: &Regs) -> Option<Pixel> {
        self.dropped = false;
        self.window_seen |= r.lcdc & 0x20 != 0;
        let pixel = self.dot_body(r);
        self.end_dot(r);
        pixel
    }

    /// A dot `plain_dots` has just answered for with none.
    pub fn dot_not_plain(&mut self, r: &Regs) -> Option<Pixel> {
        self.dropped = false;
        self.window_seen |= r.lcdc & 0x20 != 0;
        let pixel = self.full_dot(r);
        self.end_dot(r);
        pixel
    }

    /// Whether `waiting_dots` may have dots to run, and `plain_dots` then none.
    pub fn waiting(&mut self) -> bool {
        let object = |drawing: &mut Self| drawing.lx > 0 && drawing.objects_stand_at(drawing.lx);
        let window = self.before_window.is_some() && self.bg_fifo.is_empty();
        self.startup > 0
            || self.sprite_fetch.is_some()
            || !self.scrolled()
            || object(self)
            || window
    }

    /// Runs up to `dots` dots of mode 3's start, of an object's fetch or of dropping the pixels
    /// SCX hides as `full_dot` does, those on which no pixel leaves and no window can come in;
    /// how many it ran. For a dot `plain_dots` answers for with none.
    pub fn waiting_dots(&mut self, r: &Regs, dots: u16) -> u16 {
        debug_assert!(
            self.plain_run == 0 || self.plain_under != (r.lcdc, r.window_y_reached, r.wx)
        );
        let left_window = self.left_window.is_some()
            || self.early_window.is_some()
            || (r.lcdc & 0x20 != 0 && r.window_y_reached && r.wx < 7);
        let (mut ran, mut started) = (0, false);
        // The dots of `ran` already in the history.
        let mut kept = 0;
        if self.startup > 0 && !left_window {
            let scroll_start = SCROLL_START_DOT
                + u16::from(!r.slow_cgb)
                + if r.first_line { FIRST_LINE_SCX_DOTS } else { 0 };
            // The whole start as one: the scroll's count goes on under the fetch, which reads
            // by it only on its first dot, the start's fifth.
            let first_fetch = 2 * STARTUP_FETCH_DOTS - 4;
            if self.startup == 2 * STARTUP_FETCH_DOTS && dots >= self.startup as u16 {
                // The scroll's count over so many dots: it goes up a dot until it meets SCX's
                // low bits, from the dot it starts on.
                let count = |drawing: &mut Self, dots: u8| {
                    let counted = (drawing.mode3_dots + dots as u16).saturating_sub(scroll_start);
                    let counted = counted.min(dots as u16) as u8;
                    drawing.mode3_dots += dots as u16;
                    if drawing.scroll_met || counted == 0 {
                        return;
                    }
                    let short = (r.scx.wrapping_sub(drawing.scroll_counter)) & 7;
                    let steps = short.min(counted);
                    drawing.scroll_met = counted > short;
                    drawing.scroll_counter = (drawing.scroll_counter + steps) & 7;
                    drawing.discard = drawing.discard.saturating_add(steps);
                };
                count(self, self.startup - first_fetch + 1);
                for step in [FetchStep::Tile, FetchStep::Low, FetchStep::High] {
                    self.fetcher.step = step;
                    self.fetch_step(r);
                }
                self.fetcher.step = FetchStep::Push;
                count(self, first_fetch - 1);
                ran = self.startup as u16;
                self.startup = 0;
            }
            while ran < dots && self.startup > 0 {
                if !self.scroll_met && self.mode3_dots >= scroll_start {
                    if self.scroll_counter == r.scx & 7 {
                        self.scroll_met = true;
                    } else {
                        self.scroll_counter = (self.scroll_counter + 1) & 7;
                        self.discard = self.discard.saturating_add(1);
                    }
                }
                self.mode3_dots += 1;
                if self.startup <= 2 * STARTUP_FETCH_DOTS - 4 {
                    self.advance_fetcher(r);
                }
                self.startup -= 1;
                ran += 1;
            }
            if self.startup == 0 {
                self.push_tile();
                started = true;
            }
        } else if self.startup == 0
            && self.scroll_met
            && self.window_hold == 0
            && (self.lx > 0 || !left_window)
        {
            let fetching = r.cgb || r.lcdc & 0x02 != 0;
            // An object on the screen whose fetch starts at this pixel, where no window can:
            // the dot it starts on, then its fetch, then the next such object's at the pixel.
            while ran < dots && self.sprite_fetch.is_none() && fetching {
                let x = self.lx + 8;
                let starts = self.lx > 0
                    && self.discard == 0
                    && !self.bg_fifo.is_empty()
                    && self.objects_stand_at(self.lx)
                    && self.window_cannot_start(r);
                if !starts {
                    break;
                }
                let Some(index) = self.sprites.iter().position(|s| !s.fetched && s.x == x) else {
                    break;
                };
                // It waits for the background fetch to have its tile, then takes six; on a
                // tile a hanging object already waited for, only the six.
                let tile = (x as i16 - 8 + (r.scx & 7) as i16).div_euclid(8);
                let wait = if self.penalized_tiles.contains(&tile) {
                    0
                } else {
                    self.fetcher.dots_to_push().saturating_sub(1)
                };
                // With room for all of it, the dot it starts on and its fetch pass as one: the
                // background's fetch through its wait, then the object's two reads.
                let whole = 6 + wait as u16;
                if dots - ran >= whole {
                    let sprite = self.sprites[index];
                    self.advance_fetcher_by(r, 1 + wait as usize);
                    let row = sprite_row_address(r, sprite);
                    self.sprite_low = self.read(r, row);
                    self.sprite_high = self.read(r, row + 1);
                    self.sprite_high_at = 1;
                    self.fetch_sprite(r.cgb && !r.compatible, index, false);
                    self.mode3_dots += whole;
                    self.pass_history(r, whole);
                    ran += whole;
                    continue;
                }
                self.mode3_dots += 1;
                self.sprite_fetch = Some((index, 5 + wait));
                self.sprite_high_at = 1;
                self.advance_fetcher(r);
                self.push_tile();
                self.pass_history(r, 1);
                ran += 1;
                let passed = self.fetch_object_dots(r, dots - ran);
                self.pass_history(r, passed);
                ran += passed;
            }
            let passed = self.fetch_object_dots(r, dots - ran);
            self.pass_history(r, passed);
            ran += passed;
            kept = ran;
            while ran < dots {
                let Some((index, remaining)) = self.sprite_fetch else {
                    break;
                };
                if !fetching && remaining > self.sprite_high_at {
                    break;
                }
                self.mode3_dots += 1;
                let sprite = self.sprites[index];
                if remaining == self.sprite_high_at + 2 {
                    self.sprite_low = self.read(r, sprite_row_address(r, sprite));
                }
                if remaining == self.sprite_high_at {
                    self.sprite_high = self.read(r, sprite_row_address(r, sprite) + 1);
                }
                if remaining > 5 && sprite.x >= 8 {
                    self.advance_fetcher(r);
                }
                if remaining > 1 {
                    self.sprite_fetch = Some((index, remaining - 1));
                } else {
                    self.fetch_sprite(r.cgb && !r.compatible, index, false);
                    self.sprite_fetch = None;
                }
                self.push_tile();
                ran += 1;
            }
        }
        let mut dropped = false;
        // The dots that drop the pixels SCX hides, where no window can start: no object's
        // fetch does before they are dropped.
        // A window that can still start does so at a pixel further on, by a WX that has stood.
        let window_ahead = self.left_window.is_none()
            && !self.window_deferred
            && self.past_wx == [r.wx; 3]
            && r.wx > self.lx + 7;
        let dropping = (ran == 0 || started)
            && !self.scrolled()
            && self.startup == 0
            && self.sprite_fetch.is_none()
            && self.window_hold == 0
            && self.stalled == 0
            && self.before_window.is_none()
            && self.window_clip == 0
            && (self.lx > 0 || !left_window)
            && (self.window_cannot_start(r) || window_ahead);
        if dropping {
            let scroll_start = SCROLL_START_DOT
                + u16::from(!r.slow_cgb)
                + if r.first_line { FIRST_LINE_SCX_DOTS } else { 0 };
            while ran < dots {
                let counting = !self.scroll_met && self.mode3_dots >= scroll_start;
                let meets = counting && self.scroll_counter == r.scx & 7;
                if (self.scroll_met || meets) && self.discard == 0 {
                    break;
                }
                // With the count over, each dot drops one of those left; the queue outlasts them.
                let left = self.discard as u16;
                if self.scroll_met && left <= dots - ran && (left as usize) < self.bg_fifo.len() {
                    self.mode3_dots += left;
                    self.advance_fetcher_by(r, left as usize);
                    self.bg_fifo.drop_front(left as usize);
                    self.discard = 0;
                    dropped = true;
                    ran += left;
                    break;
                }
                if meets {
                    self.scroll_met = true;
                } else if counting {
                    self.scroll_counter = (self.scroll_counter + 1) & 7;
                    self.discard = self.discard.saturating_add(1);
                }
                self.mode3_dots += 1;
                self.advance_fetcher(r);
                dropped = self.discard > 0 && self.bg_fifo.pop_front().is_some();
                self.discard -= u8::from(dropped);
                self.push_tile();
                ran += 1;
            }
        }
        // A CGB's window in the dots it can still be given up in, its queue empty: only its
        // first fetch goes on while it stays switched on.
        let window_begun = ran == 0
            && self.startup == 0
            && self.scrolled()
            && self.sprite_fetch.is_none()
            && self.window_hold == 0
            && self.stalled == 0
            && self.window_clip == 0
            && self.lx > 0
            && r.lcdc & 0x20 != 0;
        while window_begun && ran < dots && self.bg_fifo.is_empty() {
            let Some(before) = &mut self.before_window else {
                break;
            };
            before.dots_left -= 1;
            if before.dots_left == 0 {
                self.before_window = None;
            }
            self.mode3_dots += 1;
            self.advance_fetcher(r);
            self.push_tile();
            ran += 1;
        }
        if ran > 0 {
            self.dropped = dropped;
            self.window_seen |= r.lcdc & 0x20 != 0;
            self.plain_under = (r.lcdc, r.window_y_reached, r.wx);
        }
        self.pass_history(r, ran - kept);
        ran
    }

    // What `end_dot` keeps of the last dots, after so many of them under `r`.
    fn pass_history(&mut self, r: &Regs, dots: u16) {
        let stands = self.last_dot_lcdc == r.lcdc
            && self.lcdc_two_dots_ago == r.lcdc
            && self.past_wx == [r.wx; 3]
            && self.past_y_reached == [r.window_y_reached; 3];
        if stands {
            return;
        }
        for dot in 0..dots.min(3) {
            if dot < 2 {
                self.lcdc_two_dots_ago = self.last_dot_lcdc;
                self.last_dot_lcdc = r.lcdc;
            }
            self.past_wx = [r.wx, self.past_wx[0], self.past_wx[1]];
            self.past_y_reached = [
                r.window_y_reached,
                self.past_y_reached[0],
                self.past_y_reached[1],
            ];
        }
    }

    // Up to `dots` dots of the object's fetch under way as one. With pixels queued no tile goes
    // in under it: there are its two reads, and the background's fetch going on through all
    // but the last five dots.
    fn fetch_object_dots(&mut self, r: &Regs, dots: u16) -> u16 {
        let fetching = r.cgb || r.lcdc & 0x02 != 0;
        let Some((index, remaining)) = self.sprite_fetch else {
            return 0;
        };
        if self.bg_fifo.is_empty() || (!fetching && remaining > self.sprite_high_at) {
            return 0;
        }
        let sprite = self.sprites[index];
        let passed = remaining.min(dots.min(u8::MAX as u16) as u8);
        let left = remaining - passed;
        // The background's fetch stops ahead of the object's reads.
        if sprite.x >= 8 {
            let advancing = remaining.saturating_sub(5) - left.saturating_sub(5);
            self.advance_fetcher_by(r, advancing as usize);
        }
        let within = |at: u8| at <= remaining && at > left;
        if within(self.sprite_high_at + 2) {
            self.sprite_low = self.read(r, sprite_row_address(r, sprite));
        }
        if within(self.sprite_high_at) {
            self.sprite_high = self.read(r, sprite_row_address(r, sprite) + 1);
        }
        if left > 0 {
            self.sprite_fetch = Some((index, left));
        } else if passed > 0 {
            self.fetch_sprite(r.cgb && !r.compatible, index, false);
            self.sprite_fetch = None;
        }
        self.mode3_dots += passed as u16;
        passed as u16
    }

    fn end_dot(&mut self, r: &Regs) {
        self.lcdc_two_dots_ago = self.last_dot_lcdc;
        self.last_dot_lcdc = r.lcdc;
        self.past_wx = [r.wx, self.past_wx[0], self.past_wx[1]];
        self.past_y_reached = [
            r.window_y_reached,
            self.past_y_reached[0],
            self.past_y_reached[1],
        ];
        if self.startup == 0 {
            self.push_tile();
        }
    }

    fn dot_body(&mut self, r: &Regs) -> Option<Pixel> {
        if self.plain_run == 0 {
            self.plain_run = self.plain_span(r);
            self.plain_under = (r.lcdc, r.window_y_reached, r.wx);
        } else if self.plain_under != (r.lcdc, r.window_y_reached, r.wx) {
            self.plain_run = 0;
        }
        if self.plain_run == 0 {
            return self.full_dot(r);
        }
        #[cfg(any(debug_assertions, test))]
        let mut full = self.clone();
        self.mode3_dots += 1;
        self.advance_fetcher(r);
        let pixel = if self.bg_fifo.is_empty() {
            None
        } else {
            self.window_deferred = false;
            self.plain_run -= 1;
            self.put_out(r)
        };
        #[cfg(any(debug_assertions, test))]
        {
            let expected = full.full_dot(r);
            full.plain_run = self.plain_run;
            assert!(pixel == expected && *self == full, "not a plain pixel");
        }
        pixel
    }

    /// Runs the dot a CGB's window starts on and the five its first tile's fetch goes on for
    /// as one, if `dots` cover them: no pixel leaves, and with the window on throughout none of
    /// it is given up. How many dots it ran, none unless the window starts at this pixel, past
    /// the first, with no object to fetch there.
    pub fn window_start_dots(&mut self, r: &Regs, dots: u16) -> u16 {
        const DOTS: u16 = 3 * FETCH_STEP_DOTS as u16;
        let waiting = self.startup > 0
            || self.sprite_fetch.is_some()
            || self.window_hold > 0
            || self.stalled > 0
            || self.before_window.is_some()
            || self.window_clip > 0;
        let here = r.cgb
            && r.lcdc & 0x20 != 0
            && dots >= DOTS
            && self.lx > 0
            && self.scrolled()
            && !self.bg_fifo.is_empty()
            && !waiting;
        if !here || self.window_now(r, self.window_due(r)) != Some(0) {
            return 0;
        }
        if self.objects_stand_at(self.lx) {
            return 0;
        }
        (self.dropped, self.window_deferred) = (false, false);
        self.window_seen = true;
        // The background's fetch goes on a dot more before the window's takes over.
        self.advance_fetcher(r);
        self.bg_fifo.clear();
        self.start_window(0);
        self.advance_fetcher_by(r, DOTS as usize);
        self.mode3_dots += DOTS;
        self.pass_history(r, DOTS);
        self.push_tile();
        // The run of plain pixels is counted on the last of them if the window can no longer
        // be given up by then.
        let past_giving_up = WINDOW_ABORT_WITHIN + u8::from(r.double_speed) < DOTS as u8 - 1;
        self.plain_run = if past_giving_up {
            self.plain_span(r)
        } else {
            0
        };
        self.plain_under = (r.lcdc, r.window_y_reached, r.wx);
        DOTS
    }

    /// Runs a queued tile's eight pixels and the fetch of the one object that stands within
    /// them as one, if `dots` and `pixels` cover all of it: the pixels ahead of the object,
    /// the wait for the background's fetch and the object's six dots, then the rest under its
    /// pixels, with the next tile queued behind. How many dots it ran, none unless the tile is
    /// queued whole with its fetch to start, no other object is still to be fetched within it
    /// and no window can start.
    #[inline(always)]
    pub fn object_tile(&mut self, r: &Regs, dots: u16, pixels: u16, line: &mut impl Line) -> u16 {
        let whole = self.bg_fifo.len() == 8
            && (self.fetcher.step, self.fetcher.dots) == (FetchStep::Tile, 0);
        if self.sprites.is_empty() || !whole {
            return 0;
        }
        self.object_in_tile(r, dots, pixels, line)
    }

    // As many such tiles as follow each other.
    #[inline(never)]
    fn object_in_tile(&mut self, r: &Regs, dots: u16, pixels: u16, line: &mut impl Line) -> u16 {
        let (mut ran, mut tiles, mut last) = (0, 0, None);
        while let Some(passed) = self.object_in_next(r, dots - ran, pixels - tiles, line, ran == 0)
        {
            (ran, tiles, last) = (ran + passed.0, tiles + 8, Some(passed));
        }
        let Some((_, x, before, no_window)) = last else {
            return 0;
        };
        // The run of plain pixels is counted anew from the last object's column on.
        let lx = self.lx;
        self.lx = x - 8;
        let run = if no_window {
            self.pixels_to_object(x - 8) as usize
        } else {
            self.plain_span(r) as usize
        };
        debug_assert!(run >= 8 - before, "something in the way");
        self.plain_run = (run - (8 - before)) as u8;
        self.plain_under = (r.lcdc, r.window_y_reached, r.wx);
        self.lx = lx;
        self.dropped = false;
        self.pass_history(r, ran);
        ran
    }

    // One of them: its dots, the object's column, how many pixels came ahead of it and whether
    // no window can start. The tests that hold from one to the next are made for the `first`.
    #[inline(always)]
    fn object_in_next(
        &mut self,
        r: &Regs,
        dots: u16,
        pixels: u16,
        line: &mut impl Line,
        first: bool,
    ) -> Option<(u16, u8, usize, bool)> {
        let lx = self.lx as usize;
        if lx + 8 >= WIDTH || pixels < 8 {
            return None;
        }
        // One object in the tile's columns, and one only at its own.
        let columns = self.object_columns();
        let at = lx + 8;
        let ahead = (columns[at >> 6] >> (at & 63)) as u8;
        let ahead = if at & 63 > 56 {
            ahead | (columns[((at >> 6) + 1) & 3] << (64 - (at & 63))) as u8
        } else {
            ahead
        };
        if ahead.count_ones() != 1 {
            return None;
        }
        if first {
            // At the line's first pixel a window left of the screen or an object hanging off
            // its edge comes first.
            let left_window = self.left_window.is_some()
                || self.early_window.is_some()
                || (r.lcdc & 0x20 != 0 && r.window_y_reached && r.wx < 7);
            if lx == 0 && (left_window || columns[0] & 0x1FF != 0) {
                return None;
            }
            let waiting = self.startup > 0
                || self.sprite_fetch.is_some()
                || self.window_hold > 0
                || self.stalled > 0
                || self.before_window.is_some()
                || self.window_clip > 0;
            let steady = self.scrolled()
                && self.last_dot_lcdc == r.lcdc
                && self.lcdc_two_dots_ago == r.lcdc
                && self.past_y_reached == [r.window_y_reached; 3]
                && (!self.fetcher.window || r.lcdc & 0x20 != 0)
                && (r.cgb || r.lcdc & 0x02 != 0);
            if waiting || !steady {
                return None;
            }
        }
        // The pixel a WX match can turn to colour 0 is left to `put_out`: one in a window
        // drawing, or with the window switched off after it was seen on.
        let window_on = r.lcdc & 0x20 != 0;
        let rematching = if window_on {
            self.fetcher.window
        } else {
            r.window_y_reached && self.window_seen
        };
        let matched = rematching
            && r.wx >= 7
            && self.window_start != Some(r.wx - 7)
            && (lx..lx + 8).contains(&((r.wx - 7) as usize));
        // A window that can still start does so past the tile, by a WX that has stood.
        let at_wx = self.lx + 7;
        let no_window = self.window_cannot_start(r);
        let window_far = no_window
            || (self.left_window.is_none()
                && !self.window_deferred
                && (!first || self.past_wx == [r.wx; 3])
                && at_wx != r.wx
                && r.wx.checked_sub(at_wx).is_none_or(|pixels| pixels >= 8));
        if matched || !window_far {
            return None;
        }
        let before = ahead.trailing_zeros() as usize;
        let x = (at + before) as u8;
        // The objects standing there, a byte's top bit each: no column of the screen's is 0.
        const LOW: u128 = u128::MAX / 0xFF * 0x7F;
        let apart = u128::from_le_bytes(self.object_xs()) ^ (u128::MAX / 0xFF * x as u128);
        let standing = !(((apart & LOW) + LOW) | apart | LOW);
        if standing.count_ones() != 1 {
            return None;
        }
        let index = standing.trailing_zeros() as usize / 8;
        let sprite = self.sprites[index];
        // It waits for the background fetch, `before` dots on, to have its tile.
        let tile = (x as i16 - 8 + (r.scx & 7) as i16).div_euclid(8);
        if self.penalized_tiles.contains(&tile) {
            return None;
        }
        let wait = 5usize.saturating_sub(before);
        let all = (8 + 6 + wait) as u16;
        if dots < all {
            return None;
        }
        // The background's reads come ahead of the object's.
        if (self.fetcher.window && r.lcdc & 0x20 == 0) || r.tile_select_changing {
            self.fetch_tile(r, lx + 8);
            self.fetcher.column = self.fetcher.column.wrapping_add(1);
        } else {
            self.fetch_next(r);
        }
        // The pixels ahead of the object leave under what is queued of earlier objects'.
        let queued = self.obj_fifo.len().min(before);
        let mut over = [ObjPixel::default(); 8];
        for (place, pixel) in over.iter_mut().enumerate().take(queued) {
            *pixel = self.obj_fifo.at(place);
        }
        self.obj_fifo.drop_front(queued);
        let row = sprite_row_address(r, sprite);
        self.sprite_low = self.read(r, row);
        self.sprite_high = self.read(r, row + 1);
        self.sprite_high_at = 1;
        self.fetch_sprite(r.cgb && !r.compatible, index, true);
        over[before..].copy_from_slice(&self.obj_fifo.front_first()[..8 - before]);
        let under = !(0xFFu8 << queued) | 0xFF << before;
        line.eight(lx, self.bg_fifo.front_first(), over, under);
        self.obj_fifo.drop_front(8 - before);
        let f = &self.fetcher;
        self.bg_fifo = Fifo::full(tile_pixels(f.low, f.high, f.attrs));
        self.lx = lx as u8 + 8;
        self.window_deferred = false;
        self.window_seen |= r.lcdc & 0x20 != 0;
        self.mode3_dots += all;
        Some((all, x, before, no_window))
    }

    /// Puts out the next `count` pixels as `plain_dots` would, where that is one stretch of
    /// queued background pixels under no object's: each goes to `put` with its X. Whether it
    /// did; `plain_dots` is to be asked if not.
    pub fn queued_dots(
        &mut self,
        r: &Regs,
        count: u16,
        mut put: impl FnMut(usize, BgPixel),
    ) -> bool {
        let (lx, pixels) = (self.lx as usize, count as usize);
        let whole = self.bg_fifo.len() == 8
            && (self.fetcher.step, self.fetcher.dots) == (FetchStep::Tile, 0);
        let rematching = if r.lcdc & 0x20 != 0 {
            self.fetcher.window
        } else {
            r.window_y_reached && self.window_seen
        };
        let matched = rematching
            && r.wx >= 7
            && self.window_start != Some(r.wx - 7)
            && (lx..lx + pixels).contains(&((r.wx - 7) as usize));
        // Past the queue the fetch ahead goes in as its last pixel leaves, and the line ends
        // within the tile it brings, which no object can then be fetched over.
        let queued = self.bg_fifo.len();
        let in_time = pixels <= queued
            || (queued > 0
                && self.fetcher.dots_to_push() as usize <= queued
                && lx + queued + 8 >= WIDTH);
        let plain = pixels > 0
            && pixels < 8
            && in_time
            && pixels <= self.plain_run as usize
            && self.plain_under == (r.lcdc, r.window_y_reached, r.wx)
            && self.obj_fifo.is_empty()
            && (!whole || lx + 8 >= WIDTH)
            && !matched;
        if !plain {
            return false;
        }
        self.dropped = false;
        self.window_seen |= r.lcdc & 0x20 != 0;
        self.mode3_dots += count;
        let mut left = pixels;
        while left > 0 {
            let lx = self.lx as usize;
            let pixels = left.min(self.bg_fifo.len());
            let fetch = (self.fetcher.step, self.fetcher.dots) == (FetchStep::Tile, 0)
                && pixels as u8 >= 3 * FETCH_STEP_DOTS
                && !r.tile_select_changing;
            if fetch {
                self.fetch_tile(r, lx + self.bg_fifo.len());
                self.fetcher.step = FetchStep::Push;
            } else {
                self.advance_fetcher_by(r, pixels);
            }
            for index in 0..pixels {
                put(lx + index, self.bg_fifo.at(index));
            }
            self.bg_fifo.drop_front(pixels);
            self.window_deferred = false;
            self.plain_run -= pixels as u8;
            self.lx += pixels as u8;
            self.push_tile();
            left -= pixels;
        }
        if self.past_wx != [r.wx; 3] {
            for _ in 0..count.min(3) {
                self.past_wx = [r.wx, self.past_wx[0], self.past_wx[1]];
            }
        }
        true
    }

    /// Runs up to `dots` dots of a run of plain pixels, the pixels a tile holds together, and
    /// hands each to `line` with its X, `pixels` of them at most. How many dots it ran: none
    /// if this dot's is no such pixel.
    pub fn plain_dots(&mut self, r: &Regs, dots: u16, pixels: u16, line: &mut impl Line) -> u16 {
        let end = self.lx as usize + pixels as usize;
        if self.plain_run == 0 {
            self.plain_run = self.plain_span(r);
            self.plain_under = (r.lcdc, r.window_y_reached, r.wx);
        } else if self.plain_under != (r.lcdc, r.window_y_reached, r.wx) {
            self.plain_run = 0;
        }
        if self.plain_run == 0 {
            return 0;
        }
        self.dropped = false;
        self.window_seen |= r.lcdc & 0x20 != 0;
        // The pixel a WX match can turn to colour 0 is left to `put_out`: one in a window
        // drawing, or with the window switched off after it was seen on.
        let rematching = if r.lcdc & 0x20 != 0 {
            self.fetcher.window
        } else {
            r.window_y_reached && self.window_seen
        };
        // The window's own first pixel is not one.
        let matched = if rematching && r.wx >= 7 && self.window_start != Some(r.wx - 7) {
            (r.wx - 7) as usize
        } else {
            WIDTH
        };
        let mut ran = 0;
        while ran < dots && self.plain_run > 0 && (self.lx as usize) < end {
            let lx = self.lx as usize;
            let room = (self.plain_run as usize)
                .min((dots - ran) as usize)
                .min(end - lx);
            let mut pixels = self.bg_fifo.len().min(room);
            if (lx..lx + pixels).contains(&matched) {
                pixels = matched - lx;
            }
            // With a tile queued whole and the next one's fetch to start, each eight dots put
            // the one out and bring the other in. The objects' queue holds eight pixels at most.
            let whole = self.bg_fifo.len() == 8
                && (self.fetcher.step, self.fetcher.dots) == (FetchStep::Tile, 0);
            let before_match = matched.checked_sub(lx).map_or(WIDTH, |pixels| pixels / 8);
            let tiles = (room / 8).min(before_match).min((WIDTH - 1 - lx) / 8);
            if whole && tiles > 0 {
                // The queued tile leaves under what is left of the objects' pixels.
                let objects = self.obj_fifo.len();
                for index in 0..objects {
                    line.pixel(lx + index, self.bg_fifo.at(index), self.obj_fifo.at(index));
                }
                self.obj_fifo.clear();
                for index in objects..8 {
                    line.background(lx + index, self.bg_fifo.at(index));
                }
                if (self.fetcher.window && r.lcdc & 0x20 == 0) || r.tile_select_changing {
                    for tile in 1..=tiles {
                        self.fetch_tile(r, lx + tile * 8);
                        self.fetcher.column = self.fetcher.column.wrapping_add(1);
                        if tile < tiles {
                            let f = &self.fetcher;
                            line.tile(lx + tile * 8, f.low, f.high, f.attrs);
                        }
                    }
                } else {
                    self.fetch_tiles(r, tiles, line);
                }
                let f = &self.fetcher;
                self.bg_fifo = Fifo::full(tile_pixels(f.low, f.high, f.attrs));
                self.lx += tiles as u8 * 8;
                self.window_deferred = false;
                self.mode3_dots += tiles as u16 * 8;
                self.plain_run -= tiles as u8 * 8;
                ran += tiles as u16 * 8;
                continue;
            }
            // An object within the queued tile ends the run short of it.
            if whole && self.plain_run < 8 {
                let with_object = self.object_tile(r, dots - ran, (end - lx) as u16, line);
                if with_object > 0 {
                    ran += with_object;
                    continue;
                }
            }
            if pixels == 0 {
                self.mode3_dots += 1;
                self.advance_fetcher(r);
                if !self.bg_fifo.is_empty() {
                    self.window_deferred = false;
                    self.plain_run -= 1;
                    if let Some(pixel) = self.put_out(r) {
                        line.pixel(pixel.x as usize, pixel.bg, pixel.obj);
                    }
                }
                self.push_tile();
                ran += 1;
                continue;
            }
            // A fetch goes by where the line's pixels and the queue's end together, which the
            // pixels leaving do not move.
            self.mode3_dots += pixels as u16;
            let fetch = (self.fetcher.step, self.fetcher.dots) == (FetchStep::Tile, 0)
                && pixels as u8 >= 3 * FETCH_STEP_DOTS
                && !r.tile_select_changing;
            if fetch {
                self.fetch_tile(r, lx + self.bg_fifo.len());
                self.fetcher.step = FetchStep::Push;
            } else {
                self.advance_fetcher_by(r, pixels);
            }
            let objects = self.obj_fifo.len().min(pixels);
            for index in 0..objects {
                line.pixel(lx + index, self.bg_fifo.at(index), self.obj_fifo.at(index));
            }
            self.obj_fifo.drop_front(objects);
            for index in objects..pixels {
                line.background(lx + index, self.bg_fifo.at(index));
            }
            self.bg_fifo.drop_front(pixels);
            self.window_deferred = false;
            self.plain_run -= pixels as u8;
            self.lx += pixels as u8;
            self.push_tile();
            ran += pixels as u16;
        }
        if self.past_wx != [r.wx; 3] {
            for _ in 0..ran.min(3) {
                self.past_wx = [r.wx, self.past_wx[0], self.past_wx[1]];
            }
        }
        ran
    }

    // How many pixels from this one on only leave the queues while LCDC, the window's Y
    // condition and WX stay as they are.
    fn plain_span(&mut self, r: &Regs) -> u8 {
        let waiting = self.startup > 0
            || self.sprite_fetch.is_some()
            || self.window_hold > 0
            || self.stalled > 0
            || self.before_window.is_some()
            || self.window_clip > 0;
        if waiting {
            return 0;
        }
        // The line's first pixel is plain where no window left of the screen can come in.
        let left_window = r.lcdc & 0x20 != 0 && r.window_y_reached && r.wx < 7;
        let steady = (self.lx > 0 || !left_window)
            && self.scrolled()
            && self.last_dot_lcdc == r.lcdc
            && self.lcdc_two_dots_ago == r.lcdc
            && self.past_y_reached == [r.window_y_reached; 3]
            && (!self.fetcher.window || r.lcdc & 0x20 != 0);
        if !steady {
            return 0;
        }
        if self.window_cannot_start(r) {
            return self.pixels_to_fetch();
        }
        // A window that can start does so at the pixel WX stands at, once WX has stood there
        // for as long as the comparator looks back.
        let at_wx = self.lx + 7;
        let settled = self.left_window.is_none()
            && !self.window_deferred
            && self.past_wx == [r.wx; 3]
            && at_wx != r.wx;
        if !settled {
            return 0;
        }
        let before_wx = r.wx.checked_sub(at_wx).unwrap_or(u8::MAX);
        self.pixels_to_fetch().min(before_wx)
    }

    // How many pixels from this one on no object's fetch starts at.
    fn pixels_to_fetch(&mut self) -> u8 {
        // An object hanging off the left edge is fetched at the first pixel.
        if self.lx == 0 && self.object_columns()[0] & 0xFF != 0 {
            return 0;
        }
        self.pixels_to_object(self.lx)
    }

    // How many pixels from `lx` on have no object yet to be fetched standing at them.
    fn pixels_to_object(&mut self, lx: u8) -> u8 {
        let columns = self.object_columns();
        let from = lx as usize + 8;
        let left = WIDTH - lx as usize;
        let mut clear = 0;
        while clear < left {
            let at = from + clear;
            let word = columns[at >> 6] >> (at & 63);
            if word != 0 {
                return (clear + word.trailing_zeros() as usize).min(left) as u8;
            }
            clear += 64 - (at & 63);
        }
        left as u8
    }

    // A dot that does more than `dot_body`'s plain one must make `plain_span` answer 0, by the
    // state it tests or by LCDC and the Y condition it is kept under.
    fn full_dot(&mut self, r: &Regs) -> Option<Pixel> {
        // A window left of WX=7 starts only if WX meets a counter running three dots behind mode 3;
        // one at WX=0 also on the dots after, until SCX's low bits are met.
        if self.lx == 0 && self.left_window.is_none() && self.window_start.is_none() {
            let counter = self.mode3_dots as i16 - 3;
            let met = counter == r.wx as i16 || (r.wx == 0 && counter > 0 && !self.scroll_met);
            if r.lcdc & 0x20 != 0 && r.window_y_reached && r.wx < 7 && met {
                self.left_window = Some(7 - r.wx);
            }
        }
        // SCX's low bits are met by a counter that wraps: a pixel is dropped for each dot until
        // it equals them, as they are on that dot.
        let scroll_start = SCROLL_START_DOT
            + u16::from(!r.slow_cgb)
            + if r.first_line { FIRST_LINE_SCX_DOTS } else { 0 };
        if !self.scroll_met && self.mode3_dots >= scroll_start {
            if self.scroll_counter == r.scx & 7 {
                self.scroll_met = true;
            } else {
                self.scroll_counter = (self.scroll_counter + 1) & 7;
                self.discard = self.discard.saturating_add(1);
            }
        }
        self.mode3_dots += 1;
        if self.startup > 0 {
            // The first tile is fetched from the startup's fifth dot.
            let first_fetch = 2 * STARTUP_FETCH_DOTS - 4;
            if self.startup == first_fetch {
                // A window settled now (WX 0, 1) takes this fetch three dots late and holds its
                // first pixel back a dot for each of WX; at WX 0 a scrolled line costs it a dot.
                if let Some(clip) = self.left_window {
                    self.early_window = Some(3 + u8::from(clip == 7 && r.scx & 7 != 0));
                    self.window_hold = 7 - clip;
                }
            }
            match self.early_window {
                Some(0) => {
                    self.early_window = None;
                    if let Some(clip) = self.left_window {
                        self.start_window(clip);
                        self.window_early = true;
                    }
                }
                Some(wait) => self.early_window = Some(wait - 1),
                None => {}
            }
            if self.startup <= first_fetch {
                self.advance_fetcher(r);
            }
            self.startup -= 1;
            return None;
        }

        // The dots such a window holds its first pixel pass under an object's fetch as well:
        // an object at the left edge does not wait for them.
        let held = self.window_hold > 0 && !self.bg_fifo.is_empty();
        self.window_hold -= u8::from(held);
        // A CGB fetches objects whether LCDC has them on or not. On a DMG, objects switched off
        // before the high byte is read give up the rest of the fetch.
        let fetching = r.cgb || r.lcdc & 0x02 != 0;
        if let Some((index, remaining)) = self.sprite_fetch
            && !fetching
            && remaining > self.sprite_high_at
        {
            self.sprites[index].fetched = true;
            self.object_columns = Found(None);
            self.object_xs = Found(None);
            self.sprite_fetch = None;
        }
        if let Some((index, remaining)) = self.sprite_fetch {
            // The low byte is read two dots before the high one, each by LCDC.2 at the time.
            let hanging = self.sprites[index].x < 8;
            if remaining == self.sprite_high_at + 2 {
                self.sprite_low = self.read(r, sprite_row_address(r, self.sprites[index]));
            }
            if remaining == self.sprite_high_at {
                self.sprite_high = self.read(r, sprite_row_address(r, self.sprites[index]) + 1);
            }
            if remaining > 5 && !hanging {
                self.advance_fetcher(r);
            }
            if remaining > 1 {
                self.sprite_fetch = Some((index, remaining - 1));
            } else {
                self.fetch_sprite(r.cgb && !r.compatible, index, false);
                self.sprite_fetch = None;
            }
            return None;
        }

        // An object waits for a queued pixel and for a window starting at it unless it hangs left.
        // Of what the comparison goes by, only whether the fetcher is in the window changes below.
        let in_window = self.fetcher.window;
        let (mut reached, mut starting) = if self.window_cannot_start(r) {
            #[cfg(any(debug_assertions, test))]
            {
                let reached = self.window_due(r);
                assert!(reached.is_none() && self.window_now(r, reached).is_none());
            }
            (None, None)
        } else {
            let reached = self.window_due(r);
            (reached, self.window_now(r, reached))
        };
        let window_due = starting.is_some();
        if fetching && self.scrolled() && !self.bg_fifo.is_empty() {
            let due = if self.objects_stand_at(self.lx) {
                self.object_due(window_due, held)
            } else {
                #[cfg(any(debug_assertions, test))]
                assert!(self.object_due(window_due, held).is_none());
                None
            };
            if let Some(index) = due {
                let x = self.sprites[index].x;
                if x < 8 {
                    // Hanging off the left edge: fetched first, then a wait set by its X.
                    let penalty = hanging_penalty(x, r.scx, &mut self.penalized_tiles);
                    self.sprite_fetch = Some((index, penalty - 1));
                    self.sprite_high_at = penalty - 4;
                } else {
                    // The object waits for the background fetch to have its tile, then takes six;
                    // on a tile a hanging object already waited for, it takes only the six.
                    let tile = (x as i16 - 8 + (r.scx & 7) as i16).div_euclid(8);
                    let wait = if self.penalized_tiles.contains(&tile) {
                        0
                    } else {
                        self.fetcher.dots_to_push().saturating_sub(1)
                    };
                    self.sprite_fetch = Some((index, 5 + wait));
                    self.sprite_high_at = 1;
                    self.advance_fetcher(r);
                }
                return None;
            }
        }

        if held {
            return None;
        }
        if self.stalled > 0 {
            self.stalled -= 1;
            return None;
        }
        // A CGB gives a window up if it is switched off in its first dots.
        if let Some(before) = &mut self.before_window {
            before.dots_left -= 1;
            if before.dots_left == 0 {
                self.before_window = None;
            } else if r.lcdc & 0x20 == 0 {
                self.abort_window(r);
                return None;
            }
        }
        self.advance_fetcher(r);
        // A window that took the line's first fetch drops its pixels left of the screen at once.
        while self.window_clip > 0 && self.bg_fifo.pop_front().is_some() {
            self.window_clip -= 1;
        }
        if self.bg_fifo.is_empty() {
            return None;
        }
        if !self.scrolled() {
            if self.discard > 0 {
                self.bg_fifo.pop_front();
                self.discard -= 1;
                self.dropped = true;
            }
            return None;
        }
        // The window takes over as its first pixel comes due, restarting the fetch.
        if self.fetcher.window != in_window {
            reached = self.window_due(r);
            starting = self.window_now(r, reached);
        }
        self.window_deferred = starting.is_none() && reached == Some(0);
        if let Some(clip) = starting {
            if r.cgb && clip == 0 {
                self.before_window = Some(BeforeWindow {
                    bg_fifo: self.bg_fifo,
                    fetcher: self.fetcher.clone(),
                    window_line: self.window_line,
                    window_drawn: self.window_drawn,
                    dots_left: WINDOW_ABORT_WITHIN + u8::from(r.double_speed),
                });
            }
            self.bg_fifo.clear();
            self.start_window(clip);
            // Its pixels left of the screen go a dot each, as scrolled ones do.
            self.discard = self
                .discard
                .saturating_add(std::mem::take(&mut self.window_clip));
            if self.before_window.is_some() && r.lcdc & 0x20 == 0 {
                self.abort_window(r);
                return None;
            }
            // A window left of the screen began its fetch a dot earlier for each pixel hidden.
            for _ in 0..=clip {
                self.advance_fetcher(r);
            }
            return None;
        }
        self.put_out(r)
    }

    fn put_out(&mut self, r: &Regs) -> Option<Pixel> {
        let window_enabled = r.lcdc & 0x20 != 0;
        let at_wx = self.lx + 7 == r.wx && r.wx >= 7;
        // A WX match as a tile goes in, window drawing or off after being on, puts out colour 0.
        let off_match = !window_enabled && r.window_y_reached && self.window_seen;
        let rematched = ((self.fetcher.window && window_enabled) || off_match)
            && at_wx
            && self.bg_fifo.len() == 8
            && self.window_start != Some(self.lx);
        let bg = if rematched {
            BgPixel::default()
        } else {
            self.bg_fifo.pop_front()?
        };
        let obj = self.obj_fifo.pop_front().unwrap_or_default();
        // The DMG's output sees the BG and object enables a dot late, but not at a line's start.
        let lcdc = if self.lx == 0 {
            r.lcdc
        } else {
            self.last_dot_lcdc
        };
        let x = self.lx;
        self.lx += 1;
        Some(Pixel { x, bg, obj, lcdc })
    }

    // A finished fetch goes into an empty FIFO at the end of a dot; its pixels leave from the next.
    fn push_tile(&mut self) {
        let f = &self.fetcher;
        if self.done() || f.step != FetchStep::Push || !self.bg_fifo.is_empty() {
            return;
        }
        let (low, high, attrs) = (f.low, f.high, f.attrs);
        self.bg_fifo = Fifo::full(tile_pixels(low, high, attrs));
        self.fetcher.step = FetchStep::Tile;
        self.fetcher.column = self.fetcher.column.wrapping_add(1);
    }

    fn advance_fetcher(&mut self, r: &Regs) {
        if self.fetcher.step == FetchStep::Push {
            return;
        }
        self.fetcher.dots += 1;
        // Each step reads its registers and VRAM in its first dot.
        if self.fetcher.dots == 1 {
            self.fetch_step(r);
        }
        if self.fetcher.dots < FETCH_STEP_DOTS {
            return;
        }
        self.fetcher.dots = 0;
        self.fetcher.step = match self.fetcher.step {
            FetchStep::Tile => FetchStep::Low,
            FetchStep::Low => FetchStep::High,
            _ => FetchStep::Push,
        };
    }

    // `fetch_tile` for each of the `tiles` after the queued one, in a window still on or the
    // background and with no change to the tile data select under way; all but the last go
    // to `line`. What a fetch reads and leaves is kept out of the fetcher until the last.
    fn fetch_tiles(&mut self, r: &Regs, tiles: usize, line: &mut impl Line) {
        let lx = self.lx as usize;
        let window = self.fetcher.window;
        let (row, high_map) = if window {
            (self.window_line, r.lcdc & 0x40 != 0)
        } else {
            (r.ly.wrapping_add(r.scy), r.lcdc & 0x08 != 0)
        };
        let map = if high_map { 0x1C00 } else { 0x1800 } + (row >> 3) as usize * 32;
        let scrolled = usize::from(!r.cgb) + r.scx as usize;
        let mut column = self.fetcher.column;
        let mut last_read = self.last_read;
        let (mut number, mut attrs, mut low, mut high) = (0, 0, 0, 0);
        for tile in 1..=tiles {
            let map_column = if window {
                column
            } else {
                ((lx + tile * 8 + scrolled) >> 3) as u8
            };
            let at = map + (map_column & 31) as usize;
            last_read[at >> 12 & 1] = at;
            number = r.vram[at];
            attrs = if r.cgb { r.vram[0x2000 + at] } else { 0 };
            let data = tile_data_address(r.lcdc, number, attrs, row & 7);
            last_read[data >> 12 & 1] = data + 1;
            (low, high) = (r.vram[data], r.vram[data + 1]);
            column = column.wrapping_add(1);
            if tile < tiles {
                line.tile(lx + tile * 8, low, high, attrs);
            }
        }
        self.last_read = last_read;
        let f = &mut self.fetcher;
        (f.tile, f.attrs, f.low, f.high, f.column) = (number, attrs, low, high, column);
    }

    // `fetch_tiles` for the one tile after the queued one.
    fn fetch_next(&mut self, r: &Regs) {
        let window = self.fetcher.window;
        let (row, high_map) = if window {
            (self.window_line, r.lcdc & 0x40 != 0)
        } else {
            (r.ly.wrapping_add(r.scy), r.lcdc & 0x08 != 0)
        };
        let map = if high_map { 0x1C00 } else { 0x1800 } + (row >> 3) as usize * 32;
        let column = if window {
            self.fetcher.column
        } else {
            ((self.lx as usize + 8 + usize::from(!r.cgb) + r.scx as usize) >> 3) as u8
        };
        let at = map + (column & 31) as usize;
        self.last_read[at >> 12 & 1] = at;
        let number = r.vram[at];
        let attrs = if r.cgb { r.vram[0x2000 + at] } else { 0 };
        let data = tile_data_address(r.lcdc, number, attrs, row & 7);
        self.last_read[data >> 12 & 1] = data + 1;
        let f = &mut self.fetcher;
        (f.tile, f.attrs, f.low, f.high) = (number, attrs, r.vram[data], r.vram[data + 1]);
        f.column = f.column.wrapping_add(1);
    }

    // A whole fetch from its first step as `fetch_step` makes it past the pixels the line
    // drops, `ahead` being where the line's pixels and the queue's end together.
    fn fetch_tile(&mut self, r: &Regs, ahead: usize) {
        let committed = self.window_early && self.fetcher.column == 1;
        if self.fetcher.window && r.lcdc & 0x20 == 0 && !committed {
            self.fetcher.window = false;
            self.fetcher.column = ((ahead + (r.scx & 7) as usize) / 8) as u8;
        }
        let (line, column, high_map) = if self.fetcher.window {
            (self.window_line, self.fetcher.column, r.lcdc & 0x40 != 0)
        } else {
            let column = (ahead + usize::from(!r.cgb) + r.scx as usize) >> 3;
            (r.ly.wrapping_add(r.scy), column as u8, r.lcdc & 0x08 != 0)
        };
        let map = if high_map { 0x1C00 } else { 0x1800 };
        let at = map + (line >> 3) as usize * 32 + (column & 31) as usize;
        self.fetcher.tile = self.read(r, at);
        self.fetcher.attrs = if r.cgb { r.vram[0x2000 + at] } else { 0 };
        let f = &self.fetcher;
        let data = tile_data_address(r.lcdc, f.tile, f.attrs, line & 7);
        self.fetcher.low = self.read_tile_data(r, data);
        self.fetcher.high = self.read_tile_data(r, data + 1);
    }

    // `advance_fetcher` so many times, with no pixel leaving between them.
    fn advance_fetcher_by(&mut self, r: &Regs, mut dots: usize) {
        while dots > 0 && self.fetcher.step != FetchStep::Push {
            if self.fetcher.dots == 0 {
                self.fetcher.dots = 1;
                self.fetch_step(r);
                dots -= 1;
                if dots == 0 {
                    return;
                }
            }
            self.fetcher.dots = 0;
            self.fetcher.step = match self.fetcher.step {
                FetchStep::Tile => FetchStep::Low,
                FetchStep::Low => FetchStep::High,
                _ => FetchStep::Push,
            };
            dots -= 1;
        }
    }

    fn read(&mut self, r: &Regs, at: usize) -> u8 {
        self.last_read[at >> 12 & 1] = at;
        r.vram[at]
    }

    // A read caught by the tile data select bit changing has its address move between $8000 and
    // $9000 under it, and gets what the last read on the side it moves to got.
    fn read_tile_data(&mut self, r: &Regs, at: usize) -> u8 {
        if !r.tile_select_changing || self.fetcher.tile >= 0x80 {
            return self.read(r, at);
        }
        let byte = r.vram[self.last_read[(at ^ 0x1000) >> 12 & 1]];
        self.last_read[at >> 12 & 1] = at;
        byte
    }

    fn fetch_step(&mut self, r: &Regs) {
        if self.fetcher.step != FetchStep::Tile {
            let line = if self.fetcher.window {
                self.window_line
            } else {
                r.ly.wrapping_add(r.scy)
            };
            let f = &self.fetcher;
            let at = tile_data_address(r.lcdc, f.tile, f.attrs, line & 7);
            match self.fetcher.step {
                FetchStep::Low => self.fetcher.low = self.read_tile_data(r, at),
                FetchStep::High => self.fetcher.high = self.read_tile_data(r, at + 1),
                _ => {}
            }
            return;
        }
        // Window off: the next fetch takes the BG tile under its pixels, except the second tile
        // of a window that took the line's first fetch.
        let committed = self.window_early && self.fetcher.column == 1;
        if self.fetcher.window && r.lcdc & 0x20 == 0 && !committed {
            self.fetcher.window = false;
            let x = self.lx as usize + self.bg_fifo.len() + (r.scx & 7) as usize;
            self.fetcher.column = (x / 8) as u8;
        }
        let (map_row, map_column, high_map) = if self.fetcher.window {
            (
                self.window_line >> 3,
                self.fetcher.column,
                r.lcdc & 0x40 != 0,
            )
        } else {
            // Past the pixels the line drops, the column is where the fetch stands among those
            // drawn, a pixel further on a DMG: SCX's low bits changed mid-line can move it a tile.
            let column = if self.scrolled() {
                let ahead = self.bg_fifo.len() + usize::from(!r.cgb);
                (self.lx as usize + ahead + r.scx as usize) >> 3
            } else {
                (r.scx >> 3) as usize + self.fetcher.column as usize
            };
            let line = r.ly.wrapping_add(r.scy);
            (line >> 3, column as u8, r.lcdc & 0x08 != 0)
        };
        let map = if high_map { 0x1C00 } else { 0x1800 };
        let at = map + map_row as usize * 32 + (map_column & 31) as usize;
        self.fetcher.tile = self.read(r, at);
        // A CGB keeps each map entry's attributes at the same place in bank 1. Reading them
        // does not count as the last read: `read_tile_data` gets the tile's number.
        self.fetcher.attrs = if r.cgb { r.vram[0x2000 + at] } else { 0 };
    }

    // Whether `window_due` and `window_now` can only answer none: the fetcher is in the window
    // already, or nothing they go by has the window on or its Y condition met.
    fn window_cannot_start(&self, r: &Regs) -> bool {
        let enabled = (r.lcdc | self.last_dot_lcdc | self.lcdc_two_dots_ago) & 0x20 != 0;
        let y_reached = self.past_y_reached[1] || self.past_y_reached[2];
        self.fetcher.window
            || (self.left_window.is_none() && (!enabled || (!y_reached && !self.window_deferred)))
    }

    /// Whether the window takes over at this pixel, and how many of its pixels fall off the left.
    /// What this or `window_now` comes to go by, `window_cannot_start` must too.
    fn window_due(&self, r: &Regs) -> Option<u8> {
        if self.fetcher.window {
            return None;
        }
        if self.lx == 0 && self.left_window.is_some() {
            return self.left_window;
        }
        // The comparator sees WX and the Y condition two dots late, a CGB at normal speed three.
        let late = 1 + usize::from(r.slow_cgb);
        let wx = self.past_wx[late];
        let at_wx = self.lx + 7 == wx && wx >= 7;
        // A DMG takes no time for a window on the last pixel. That it spans the screen a line down
        // instead (Pan Docs, "Window") is not drawn.
        let last_pixel = wx == LAST_PIXEL_WX;
        let started = at_wx && (r.cgb || !last_pixel) && !(self.for_interrupt && last_pixel);
        let y_reached = self.past_y_reached[late];
        // The line's first window goes by the enable bit of the dots before as well: a DMG's by
        // the last one's, a CGB's at normal speed by the last two's. In double speed it goes by
        // the bit of two dots before alone.
        let enable = if self.window_start.is_some() {
            r.lcdc
        } else if r.double_speed {
            self.lcdc_two_dots_ago
        } else if r.slow_cgb {
            r.lcdc | self.last_dot_lcdc | self.lcdc_two_dots_ago
        } else {
            r.lcdc | self.last_dot_lcdc
        };
        (enable & 0x20 != 0 && y_reached && started).then_some(0)
    }

    /// Whether the window starts at this dot, by what `window_due` found: one enabled in the dot WX matches waits a pixel,
    /// and in double speed so does one that was off the dot before.
    fn window_now(&self, r: &Regs, due: Option<u8>) -> Option<u8> {
        let was_off = self.last_dot_lcdc & 0x20 == 0;
        let waits = was_off && (r.double_speed || r.lcdc & 0x20 != 0);
        match due {
            Some(0) if waits && self.lx > 0 => None,
            Some(clip) => Some(clip),
            None if self.window_deferred && !self.fetcher.window && r.lcdc & 0x20 != 0 => Some(0),
            None => None,
        }
    }

    // The object to fetch at this pixel. Sprites hanging off the left edge all start at lx 0;
    // the lower X still wins.
    fn object_due(&self, window_due: bool, held: bool) -> Option<usize> {
        let lx = self.lx;
        self.sprites
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.fetched && ((s.x == lx + 8 && !window_due) || (lx == 0 && s.x < 8)))
            .min_by_key(|&(i, s)| (s.x, i))
            // One hanging off the left edge waits the held dot out.
            .filter(|&(_, s)| !(held && s.x < 8))
            .map(|(i, _)| i)
    }

    // The X of each object yet to be fetched as a bit. What marks one fetched must forget it.
    fn object_columns(&mut self) -> [u64; 4] {
        let fresh = |sprites: &Sprites| {
            let mut columns = [0u64; 4];
            for sprite in sprites.iter().filter(|sprite| !sprite.fetched) {
                columns[sprite.x as usize >> 6] |= 1 << (sprite.x & 63);
            }
            columns
        };
        #[cfg(any(debug_assertions, test))]
        assert!(
            self.object_columns
                .0
                .is_none_or(|kept| kept == fresh(&self.sprites)),
            "stale object columns"
        );
        *self
            .object_columns
            .0
            .get_or_insert_with(|| fresh(&self.sprites))
    }

    fn object_xs(&mut self) -> [u8; 16] {
        let fresh = |sprites: &Sprites| {
            let mut xs = [0; 16];
            for (x, sprite) in xs.iter_mut().zip(sprites.iter()) {
                *x = if sprite.fetched { 0 } else { sprite.x };
            }
            xs
        };
        #[cfg(any(debug_assertions, test))]
        assert!(
            self.object_xs
                .0
                .is_none_or(|kept| kept == fresh(&self.sprites)),
            "stale object columns"
        );
        *self.object_xs.0.get_or_insert_with(|| fresh(&self.sprites))
    }

    // Whether any of the line's objects is one `object_due` could find at `lx`.
    fn objects_stand_at(&mut self, lx: u8) -> bool {
        let columns = self.object_columns();
        let at = lx as usize + 8;
        columns[at >> 6] >> (at & 63) & 1 != 0 || (lx == 0 && columns[0] & 0xFF != 0)
    }

    fn start_window(&mut self, clip: u8) {
        // Each start on a line draws the window's next row.
        if self.window_drawn {
            self.window_line = self.window_line.wrapping_add(1);
        }
        self.fetcher = Fetcher::new(true);
        self.window_drawn = true;
        self.window_clip = clip;
        self.window_start = Some(self.lx);
        // A window left of WX=7 starts once; switched off, it does not come back on this line.
        self.left_window = None;
    }

    // `alone` if no other object still to be fetched is known to stand at its column.
    fn fetch_sprite(&mut self, by_slot: bool, index: usize, alone: bool) {
        let sprite = self.sprites[index];
        // An object hanging off the left edge loses the pixels left of the screen.
        let skip = 8u32.saturating_sub(sprite.x as u32);
        let colors =
            tile_bits(self.sprite_low, self.sprite_high, sprite.attrs) as u32 >> (2 * skip);
        let queued = self.obj_fifo.len();
        let (high_palette, behind_bg) = (sprite.attrs & 0x10 != 0, sprite.attrs & 0x80 != 0);
        let blank = ObjPixel::new(0, high_palette, behind_bg, sprite.attrs, sprite.slot).0;
        let mut pixels = [ObjPixel::default(); 8];
        if queued == 0 {
            // With none queued each lit pixel is the object's own.
            let blank = blank as u64 * 0x0001_0001_0001_0001;
            let halves = [colors as usize & 0xFF, (colors as usize >> 8) & 0xFF]
                .map(|pairs| (PAIRS_WIDE[pairs] | PAIRS_LIT[pairs] & blank).to_le_bytes());
            for (place, slot) in pixels.iter_mut().enumerate() {
                let bytes = &halves[place / 4][place % 4 * 2..];
                *slot = ObjPixel(u16::from_le_bytes([bytes[0], bytes[1]]));
            }
        } else {
            for (place, slot) in pixels.iter_mut().enumerate() {
                if place < queued {
                    *slot = self.obj_fifo.at(place);
                }
                let color = colors >> (2 * place) & 3;
                // The first fetched (lowest X) wins, or for a CGB cartridge the lowest OAM slot.
                let wins = (slot.color() == 0) | (by_slot & (sprite.slot < slot.slot()));
                *slot = if (color != 0) & wins {
                    ObjPixel(blank | color as u16)
                } else {
                    *slot
                };
            }
        }
        self.obj_fifo = Fifo::full(pixels);
        self.sprites[index].fetched = true;
        // Its column stays among those found only while another unfetched object stands in it.
        if let Some(xs) = &mut self.object_xs.0 {
            xs[index] = 0;
        }
        if let Some(columns) = &mut self.object_columns.0 {
            let x = sprite.x;
            let others = |other: &Sprite| !other.fetched && other.x == x;
            if alone || !self.sprites.iter().any(others) {
                columns[x as usize >> 6] &= !(1 << (x & 63));
            }
        }
    }
}

/// Where a line's pixels go as they leave the queues.
pub(super) trait Line {
    fn pixel(&mut self, x: usize, bg: BgPixel, obj: ObjPixel);
    /// A pixel with no object's over it.
    fn background(&mut self, x: usize, bg: BgPixel);
    /// The eight pixels of a tile's row from `x` on, with no object's over them.
    fn tile(&mut self, x: usize, low: u8, high: u8, attrs: u8);
    /// Eight pixels from `x` on, those whose bit of `under` is set under an object's.
    #[inline(always)]
    fn eight(&mut self, x: usize, bg: [BgPixel; 8], obj: [ObjPixel; 8], under: u8) {
        for place in 0..8 {
            if under >> place & 1 != 0 {
                self.pixel(x + place, bg[place], obj[place]);
            } else {
                self.background(x + place, bg[place]);
            }
        }
    }
}

/// The colour of each of a tile row's pixels, left to right.
#[inline(always)]
pub(super) fn tile_colors(low: u8, high: u8, attrs: u8) -> [u8; 8] {
    let colors = tile_bits(low, high, attrs);
    let mut pixels = [0; 8];
    let mut index = 0;
    while index < 8 {
        pixels[index] = (colors >> (2 * index) & 3) as u8;
        index += 1;
    }
    pixels
}

/// The colours of a tile row's pixels, two bits each, the leftmost's lowest.
#[inline(always)]
pub(super) fn tile_bits(low: u8, high: u8, attrs: u8) -> u16 {
    // A row's leftmost pixel is its bytes' top bits, unless the tile is flipped.
    let spread = if attrs & 0x20 != 0 {
        &SPREAD
    } else {
        &SPREAD_BACK
    };
    spread[low as usize] | spread[high as usize] << 1
}

// A byte's bits each in the low bit of a pair, the top bit's pair lowest.
const SPREAD_BACK: [u16; 256] = {
    let mut back = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        back[byte] = SPREAD[(byte as u8).reverse_bits() as usize];
        byte += 1;
    }
    back
};

// A byte's bits each in the low bit of a pair.
const SPREAD: [u16; 256] = {
    let mut spread = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        let mut bit = 0;
        while bit < 8 {
            spread[byte] |= ((byte as u16 >> bit) & 1) << (2 * bit);
            bit += 1;
        }
        byte += 1;
    }
    spread
};

// A byte's four pairs of bits each in the low bits of sixteen of its own, and all sixteen
// set for each pair that is not zero.
const PAIRS_WIDE: [u64; 256] = pairs_wide(false);
const PAIRS_LIT: [u64; 256] = pairs_wide(true);

const fn pairs_wide(lit: bool) -> [u64; 256] {
    let mut wide = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        let mut pair = 0;
        while pair < 4 {
            let color = (byte as u64 >> (2 * pair)) & 3;
            let lane = if !lit {
                color
            } else if color != 0 {
                0xFFFF
            } else {
                0
            };
            wide[byte] |= lane << (16 * pair);
            pair += 1;
        }
        byte += 1;
    }
    wide
}

// A byte's four pairs of bits each in the low bits of a byte of its own.
const PAIRS_APART: [u32; 256] = {
    let mut apart = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        let mut pair = 0;
        while pair < 4 {
            apart[byte] |= ((byte as u32 >> (2 * pair)) & 3) << (8 * pair);
            pair += 1;
        }
        byte += 1;
    }
    apart
};

fn tile_pixels(low: u8, high: u8, attrs: u8) -> [BgPixel; 8] {
    let colors = tile_bits(low, high, attrs) as usize;
    let colors = PAIRS_APART[colors & 0xFF] as u64 | (PAIRS_APART[colors >> 8] as u64) << 32;
    let rest = BgPixel::new(0, attrs, attrs & 0x80 != 0).0 as u64 * 0x0101_0101_0101_0101;
    (colors | rest).to_le_bytes().map(BgPixel)
}

pub(super) fn sprite_height(lcdc: u8) -> u8 {
    if lcdc & 0x04 != 0 { 16 } else { 8 }
}

fn tile_data_address(lcdc: u8, tile: u8, attrs: u8, row: u8) -> usize {
    let base = if lcdc & 0x10 != 0 {
        tile as usize * 16
    } else {
        (0x1000 + (tile as i8 as isize) * 16) as usize
    };
    let bank = if attrs & 0x08 != 0 { 0x2000 } else { 0 };
    let row = if attrs & 0x40 != 0 { 7 - row } else { row };
    bank + base + row as usize * 2
}

/// Dots an object hanging off the left edge holds up the line: 6, plus up to 5 more set by
/// where its leftmost pixel falls, unless an earlier object already waited on that tile
/// (Pan Docs, "Rendering": OBJ penalty algorithm). X=0 always waits the full 5.
fn hanging_penalty(x: u8, scx: u8, penalized: &mut Few<i16, MAX_SPRITES_PER_LINE>) -> u8 {
    let left = x as i16 - 8 + (scx & 7) as i16;
    let tile = left.div_euclid(8);
    if penalized.contains(&tile) {
        return 6;
    }
    penalized.push(tile);
    let wait = if x == 0 {
        5
    } else {
        5 - left.rem_euclid(8).min(5)
    };
    6 + wait as u8
}

/// Where an object's row starts in VRAM, by LCDC.2 as it is now: it can change the size
/// after the scan picked the object, and between the fetch's two reads.
fn sprite_row_address(r: &Regs, sprite: Sprite) -> usize {
    let height = sprite_height(r.lcdc);
    let mut row = r.ly.wrapping_add(16).wrapping_sub(sprite.y) & (height - 1);
    if sprite.attrs & 0x40 != 0 {
        row = height - 1 - row;
    }
    let tile = if height == 16 {
        sprite.tile & 0xFE
    } else {
        sprite.tile
    };
    let bank = if r.cgb && !r.compatible && sprite.attrs & 0x08 != 0 {
        0x2000
    } else {
        0
    };
    bank + tile as usize * 16 + row as usize * 2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_object_s_bank_bit_counts_for_a_cgb_cartridge_only() {
        let vram = vec![0; 0x4000];
        let regs = |cgb, compatible| Regs {
            lcdc: 0x93,
            scx: 0,
            scy: 0,
            wx: 0,
            ly: 0,
            cgb,
            compatible,
            slow_cgb: cgb,
            double_speed: false,
            first_line: false,
            window_y_reached: false,
            tile_select_changing: false,
            vram: &vram,
        };
        let sprite = Sprite {
            slot: 0,
            y: 16,
            x: 8,
            tile: 1,
            attrs: 0x08,
            fetched: false,
        };
        assert_eq!(sprite_row_address(&regs(true, false), sprite), 0x2010);
        assert_eq!(sprite_row_address(&regs(true, true), sprite), 0x0010);
        assert_eq!(sprite_row_address(&regs(false, false), sprite), 0x0010);
    }

    #[test]
    fn the_pixels_to_an_object_are_those_none_stands_at() {
        for xs in [
            vec![],
            vec![0, 7],
            vec![8],
            vec![9, 72, 73, 167],
            vec![168, 255],
            vec![71, 135],
        ] {
            let sprites = xs
                .iter()
                .map(|&x| Sprite {
                    x,
                    ..Sprite::default()
                })
                .collect();
            let mut drawing = Drawing::new(sprites, 0, [0; 2]);
            for lx in 1..WIDTH as u8 {
                drawing.lx = lx;
                let counted = (lx..WIDTH as u8)
                    .take_while(|&lx| !drawing.objects_stand_at(lx))
                    .count();
                assert_eq!(
                    drawing.pixels_to_object(lx) as usize,
                    counted,
                    "{xs:?} at {lx}"
                );
            }
        }
    }
}
