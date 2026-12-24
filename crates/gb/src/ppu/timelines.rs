use std::rc::Rc;

use super::drawing::{Drawing, MAX_SPRITES_PER_LINE, Plan, Regs, Timeline};
use super::{MixedLine, Mixer, Ppu, WIDTH};

const SLOTS: usize = 4096;

// What a line's mode 3 timing goes by, the window kept out: the model and speed, LCDC, SCX's
// low bits, WX, the window's Y condition and the X of each object the scan took.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Key([u8; 5 + MAX_SPRITES_PER_LINE]);

impl Key {
    fn hash(&self) -> u32 {
        self.0.iter().fold(0x811C_9DC5u32, |hash, &byte| {
            (hash ^ byte as u32).wrapping_mul(0x0100_0193)
        })
    }
}

/// Timelines lines have run, by what their timing goes by. A line's key is taken up the second
/// time it is seen, so that one seen once costs no run.
pub(super) struct Timelines {
    slots: Vec<Option<(Key, Rc<Timeline>)>>,
    seen: Box<[u32; SLOTS]>,
}

impl Timelines {
    pub fn new() -> Self {
        Self {
            slots: vec![None; SLOTS],
            seen: Box::new([0; SLOTS]),
        }
    }

    #[cfg(any(debug_assertions, test))]
    pub fn seen(&self) -> [u32; SLOTS] {
        *self.seen
    }

    #[cfg(any(debug_assertions, test))]
    pub fn see(&mut self, seen: [u32; SLOTS]) {
        *self.seen = seen;
    }
}

impl Ppu {
    // Whether the line starting mode 3 can follow a timeline: neither the window nor a change
    // under way can come into it.
    fn plannable(&self) -> bool {
        let no_window = self.lcdc & 0x20 == 0 || (!self.window_y_reached && self.wy != self.ly);
        !self.first_line
            && !self.tile_select_changing
            && !self.palette_glitch_fresh
            && !self.palette_glitch_live
            && no_window
    }

    fn key(&self) -> Key {
        let flags = self.cgb as u8
            | (self.compatible as u8) << 1
            | (self.double_speed as u8) << 2
            | (self.window_y_reached as u8) << 3;
        let sprites = self.drawing.sprites();
        let mut key = [0; 5 + MAX_SPRITES_PER_LINE];
        key[..5].copy_from_slice(&[flags, self.lcdc, self.scx & 7, self.wx, sprites.len() as u8]);
        for (at, sprite) in key[5..].iter_mut().zip(sprites.iter()) {
            *at = sprite.x;
        }
        Key(key)
    }

    /// Has a line still at mode 3's start follow a timeline if it can; whether it does. Only
    /// lines whose drawn stretches are not looked for, as they did not come again, are asked.
    #[inline(never)]
    pub(super) fn plan_line(&mut self) -> bool {
        if !self.plannable() {
            return false;
        }
        let key = self.key();
        let hash = key.hash();
        let slot = hash as usize % SLOTS;
        let timeline = match &self.timelines.slots[slot] {
            Some((known, timeline)) if *known == key => timeline.clone(),
            _ if self.timelines.seen[slot] == hash => {
                let timeline = Rc::new(self.drawing.record(&regs!(self)));
                self.timelines.slots[slot] = Some((key, timeline.clone()));
                timeline
            }
            _ => {
                self.timelines.seen[slot] = hash;
                return false;
            }
        };
        #[cfg(any(debug_assertions, test))]
        assert!(
            self.drawing.record(&regs!(self)).same_timing(&timeline),
            "a line timed otherwise than its plan"
        );
        self.plan = Some(Plan::new(timeline));
        true
    }

    // Passes idle dots of a planned line as `draw_idle_dots` does.
    pub(super) fn pass_plan_idle(&mut self, dots: u16, lead: u16) -> u16 {
        let passed = self.pass_plan(dots, (WIDTH as u16 - lead) as u8);
        self.dot += passed;
        self.idle_dots = self.idle_dots.saturating_sub(passed);
        passed
    }

    // Passes dots of a planned line as `Plan::pass` does, drawing it at its end.
    pub(super) fn pass_plan(&mut self, dots: u16, pixels: u8) -> u16 {
        let plan = self.plan.as_mut().unwrap();
        let passed = plan.pass(dots, pixels);
        self.drawing.stand_at(plan);
        if plan.ended() {
            let plan = self.plan.take().unwrap();
            #[cfg(any(debug_assertions, test))]
            let start = self.drawing.start();
            self.with_line(|drawing, regs, line| drawing.draw_plan(&plan, regs, line));
            self.drawing.end_plan(&plan, &regs!(self));
            #[cfg(any(debug_assertions, test))]
            self.check_plan(start);
        }
        passed
    }

    /// Runs a planned line to where it stands, for what needs the drawing as it is.
    #[inline]
    pub fn settle_drawing(&mut self) {
        if self.plan.is_some() {
            self.settle_plan();
        }
    }

    #[inline(never)]
    fn settle_plan(&mut self) {
        let plan = self.plan.take().unwrap();
        self.with_line(|drawing, regs, line| drawing.settle(&plan, regs, line));
    }

    #[inline]
    pub(super) fn dots_until_done(&self, limit: u16, for_interrupt: bool) -> u16 {
        match &self.plan {
            Some(plan) => plan.dots_until_done(limit, for_interrupt),
            None => self
                .drawing
                .dots_until_done(&self.regs(), limit, for_interrupt),
        }
    }

    #[inline]
    pub(super) fn queued_to_end(&self) -> bool {
        match &self.plan {
            Some(plan) => plan.queued_to_end(),
            None => self.drawing.queued_to_end(&self.regs()),
        }
    }

    #[inline]
    pub(super) fn last_pixel_window(&self) -> bool {
        self.plan.is_none() && self.drawing.last_pixel_window()
    }

    // The drawing and this line's pixels as a run dot by dot has them: one planned since
    // `planned_before` said it was not is run where it stands, and left as it was.
    #[cfg(any(debug_assertions, test))]
    pub(super) fn as_run(&mut self, planned_before: bool) -> ((Drawing, Option<Plan>), Vec<u16>) {
        let row = self.ly as usize * WIDTH..(self.ly as usize + 1) * WIDTH;
        let now = (self.drawing_now(), self.back[row.clone()].to_vec());
        if planned_before || self.plan.is_none() {
            return now;
        }
        self.settle_drawing();
        let run = (self.drawing_now(), self.back[row.clone()].to_vec());
        (self.drawing, self.plan) = now.0;
        self.back[row].copy_from_slice(&now.1);
        run
    }

    #[cfg(any(debug_assertions, test))]
    pub fn planned(&self) -> bool {
        self.plan.is_some()
    }

    #[cfg(any(debug_assertions, test))]
    pub(super) fn drawing_now(&self) -> (Drawing, Option<Plan>) {
        (self.drawing, self.plan.clone())
    }

    // Hands the drawing what it reads and this line of the picture to put pixels out to.
    fn with_line<T>(&mut self, f: impl FnOnce(&mut Drawing, &Regs, &mut MixedLine) -> T) -> T {
        let shown = self.lcdc & 0x01 != 0;
        let shades =
            [0, 1, 2, 3].map(|color| (self.bgp >> (if shown { color } else { 0 } * 2) & 3) as u16);
        let one_palette = if self.compatible {
            let colors = shades.map(|shade| self.bg_palettes.color(0, shade as u8));
            self.tile_rows.stand_for(colors)
        } else {
            !self.cgb && self.tile_rows.stand_for(shades)
        };
        let row = self.ly as usize * WIDTH;
        let mut line = MixedLine {
            shades,
            tile_rows: &mut self.tile_rows,
            one_palette,
            row: &mut self.back[row..row + WIDTH],
            cgb: self.cgb,
            compatible: self.compatible,
            mixer: Mixer {
                lcdc: self.lcdc,
                bgp: self.bgp,
                obp0: self.obp0,
                obp1: self.obp1,
                bg_palettes: &self.bg_palettes,
                obj_palettes: &self.obj_palettes,
            },
        };
        f(&mut self.drawing, &regs!(self), &mut line)
    }

    // A planned line that has ended against running it from `start`: its pixels and end.
    #[cfg(any(debug_assertions, test))]
    fn check_plan(&self, start: Drawing) {
        let regs = regs!(self);
        let row = self.ly as usize * WIDTH;
        let mut run = start;
        while !run.done() {
            if let Some(pixel) = run.dot(&regs) {
                let shade = if self.compatible {
                    self.mix_compatible(pixel.bg, pixel.obj)
                } else if self.cgb {
                    self.mix_cgb(pixel.bg, pixel.obj)
                } else {
                    self.mix_dmg(pixel.bg.color(), pixel.obj, pixel.lcdc)
                };
                assert!(
                    self.back[row + pixel.x as usize] == shade,
                    "a planned pixel differs"
                );
            }
        }
        assert!(self.drawing == run, "a planned line ends otherwise");
    }
}
