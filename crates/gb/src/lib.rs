//! A Game Boy, Game Boy Color and Super Game Boy, in safe Rust with no dependencies outside
//! this workspace.
//!
//! ```no_run
//! use intact_gb::{Buttons, Cartridge, GameBoy, Model};
//!
//! let cartridge = Cartridge::new(std::fs::read("game.gb")?)?;
//! let model = Model::for_cartridge(&cartridge);
//! let mut gb = GameBoy::new(48_000);
//! gb.insert(cartridge, model)?;
//! if let Ok(save) = std::fs::read("game.sav") {
//!     gb.load_battery_save(&save)?;
//! }
//!
//! let mut audio = Vec::new();
//! for _ in 0..60 {
//!     gb.set_buttons(Buttons { start: true, ..Buttons::default() });
//!     gb.run_frame();
//!     let _rgba = gb.frame();
//!     gb.drain_audio(&mut audio);
//! }
//!
//! if let Some(save) = gb.battery_save() {
//!     std::fs::write("game.sav", save)?;
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Colors
//!
//! A game made for the Game Boy Color colors itself. Any other is colored by where it runs:
//!
//! | Model | Colors | Set with |
//! |---|---|---|
//! | [`Model::Dmg`] | the four shades of a [`Palette`], or a palette each for the background and the two kinds of objects | [`GameBoy::set_palette`] |
//! | [`Model::Sgb`] | those the game sends, or the palette's as on a DMG | [`GameBoy::set_sgb_colors`] |
//! | [`Model::Cgb`] | those its boot ROM picks for the game, or others | [`GameBoy::set_cgb_palette`] |
//!
//! # Clocks
//!
//! The core never reads the time. For a cartridge with a clock, call
//! [`GameBoy::catch_up_clock`] with the time before each frame.
//!
//! # Two Game Boys
//!
//! [`link::LinkedPair`] runs two in one program; [`link`] tells how to carry a link elsewhere.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod apu;
mod camera;
#[cfg(test)]
mod boot_tests;
mod cartridge;
pub mod cheat;
pub mod compatibility;
#[cfg(test)]
mod cheat_tests;
mod cpu;
#[cfg(test)]
mod cpu_tests;
mod fifo;
mod huc3;
mod huc3_tone;
#[cfg(test)]
mod huc3_tests;
mod infrared;
#[cfg(test)]
mod json;
pub mod link;
#[cfg(test)]
mod link_tests;
mod machine;
mod mbc;
mod mbc7;
#[cfg(test)]
mod png;
pub mod printer;
#[cfg(test)]
mod printer_tests;
mod ppu;
#[cfg(test)]
mod rom_tests;
mod rtc;
mod sgb;
#[cfg(test)]
mod sgb_tests;
mod sound;
mod tama5;
mod state;
#[cfg(test)]
mod state_tests;
mod timer;

use cheat::Code;
use compatibility::CompatibilityPalettes;
use link::LinkSlot;
use cpu::{Cpu, Registers};
use machine::{BOOT_ROM_SIZE, Machine};
use mbc::Mbc;
use sgb::Sgb;
use sound::Output;
use state::{Header, Snapshot};

pub use camera::{SENSOR_HEIGHT as CAMERA_HEIGHT, SENSOR_WIDTH as CAMERA_WIDTH};
pub use cartridge::{Cartridge, CartridgeError, ColorSupport};
pub use sgb::{BORDER_HEIGHT as SGB_BORDER_HEIGHT, BORDER_WIDTH as SGB_BORDER_WIDTH};
pub use mbc::{save_fits, SaveError};
pub use state::StateError;

/// The Game Boy screen's pixels across.
pub const WIDTH: usize = 160;
/// The Game Boy screen's rows.
pub const HEIGHT: usize = 144;
/// Dots in a second: the clock everything is timed by, the same on every console.
pub const CLOCK_HZ: u32 = 4_194_304;
/// Dots in a frame.
pub const CYCLES_PER_FRAME: u32 = 456 * 154;
/// Frames in a second.
pub const FRAME_RATE: f64 = CLOCK_HZ as f64 / CYCLES_PER_FRAME as f64;

// This library's own DMG boot ROM, assembled from `boot/dmg.asm`.
const BOOT_ROM: &[u8; BOOT_ROM_SIZE] = include_bytes!("../boot/dmg.bin");

/// Which console runs the game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Model {
    /// The Game Boy.
    Dmg,
    /// A Game Boy on a Super Game Boy, which a game whose header marks support for it can send
    /// colors and a border, and read more joypads through. Its sound is not emulated.
    Sgb,
    /// The Game Boy Color. Given a cartridge without color support it starts as its boot ROM
    /// leaves it for one, keeps its own registers locked and colors the game with the palettes
    /// that boot ROM picks for it.
    Cgb,
}

impl Model {
    /// The Color for any cartridge that supports it, the Game Boy for any other. Whether one
    /// supports the Super Game Boy too is [`Cartridge::supports_sgb`]'s to tell.
    pub fn for_cartridge(cartridge: &Cartridge) -> Self {
        match cartridge.color() {
            ColorSupport::Monochrome => Self::Dmg,
            ColorSupport::Enhanced | ColorSupport::Required => Self::Cgb,
        }
    }
}

// The hardware the emulation tells apart: a Super Game Boy's is a Game Boy's, with an `Sgb`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Chip {
    // The values are what a save state records.
    Dmg = 0,
    Cgb = 1,
}

/// A boot ROM, laid out as it is mapped, with the console it is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootRom {
    chip: Chip,
    bytes: Box<[u8]>,
}

impl BootRom {
    /// From a dump, told by its length: a Game Boy's 256 bytes, or a Game Boy Color's 2048, or
    /// 2304 with the 256 the cartridge's header shows through; `None` for any other.
    pub fn new(dump: &[u8]) -> Option<Self> {
        let (chip, bytes) = match dump.len() {
            BOOT_ROM_SIZE => (Chip::Dmg, dump.to_vec()),
            0x800 => {
                let mut rom = vec![0; 0x900];
                rom[..0x100].copy_from_slice(&dump[..0x100]);
                rom[0x200..].copy_from_slice(&dump[0x100..]);
                (Chip::Cgb, rom)
            }
            0x900 => (Chip::Cgb, dump.to_vec()),
            _ => return None,
        };
        Some(Self {
            chip,
            bytes: bytes.into(),
        })
    }

    /// The one this library comes with, for a Game Boy: written for it, with none of
    /// Nintendo's code.
    pub fn builtin() -> Self {
        Self {
            chip: Chip::Dmg,
            bytes: BOOT_ROM[..].into(),
        }
    }

    /// The console it is for.
    pub fn model(&self) -> Model {
        match self.chip {
            Chip::Dmg => Model::Dmg,
            Chip::Cgb => Model::Cgb,
        }
    }
}

/// How a cartridge put in starts. [`GameBoy::insert`] takes a [`Model`] or a `&BootRom` for one.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum Start<'a> {
    /// From the state the model's boot ROM leaves behind, with none run.
    Skipped(Model),
    /// Through a boot ROM, on the console it is for.
    BootRom(&'a BootRom),
}

impl From<Model> for Start<'_> {
    fn from(model: Model) -> Self {
        Self::Skipped(model)
    }
}

impl<'a> From<&'a BootRom> for Start<'a> {
    fn from(rom: &'a BootRom) -> Self {
        Self::BootRom(rom)
    }
}

/// The buttons held down.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct Buttons {
    pub right: bool,
    pub left: bool,
    pub up: bool,
    pub down: bool,
    pub a: bool,
    pub b: bool,
    pub select: bool,
    pub start: bool,
}

/// Display colors of the four DMG shades, lightest first, each red, green and blue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette(pub [[u8; 3]; 4]);

/// What a Game Boy game is colored with: a palette for the background and one for each of the
/// two an object picks from. A [`Palette`] alone is all three.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colors {
    /// The background's and the window's.
    pub background: Palette,
    /// Those of objects through OBP0 and through OBP1.
    pub objects: [Palette; 2],
}

impl From<Palette> for Colors {
    fn from(palette: Palette) -> Self {
        Self {
            background: palette,
            objects: [palette; 2],
        }
    }
}

impl Colors {
    fn from_rgb555(palettes: CompatibilityPalettes) -> Self {
        let [background, obp0, obp1] = palettes.map(Palette::from_rgb555);
        Self {
            background,
            objects: [obp0, obp1],
        }
    }

    // As near as a Color's palettes hold them.
    fn to_rgb555(self) -> CompatibilityPalettes {
        let [obp0, obp1] = self.objects;
        [self.background, obp0, obp1].map(|palette| {
            palette.0.map(|[r, g, b]| {
                (r >> 3) as u16 | ((g >> 3) as u16) << 5 | ((b >> 3) as u16) << 10
            })
        })
    }

    // By a DMG pixel's value: the palette in bits 2-3, the shade in bits 0-1.
    fn table(&self) -> [[u8; 4]; 16] {
        let layers = [self.background, self.objects[0], self.objects[1]];
        std::array::from_fn(|i| layers[(i >> 2).min(2)].rgba(i as u8 & 3))
    }
}

impl Palette {
    /// From the four colors of one of a Game Boy Color's palettes, as it shows them.
    pub fn from_rgb555(colors: [u16; 4]) -> Self {
        Self(colors.map(|c| {
            let [r, g, b, _] = rgba555(c);
            [r, g, b]
        }))
    }

    /// The Game Boy's green screen.
    pub const GREEN: Self = Self([
        [0xCC, 0xD9, 0x99],
        [0x87, 0xA4, 0x63],
        [0x45, 0x65, 0x3E],
        [0x17, 0x2C, 0x1C],
    ]);
    /// The Game Boy Pocket's grey one.
    pub const POCKET: Self = Self([
        [0xB9, 0xBA, 0xB1],
        [0x8A, 0x8B, 0x83],
        [0x56, 0x57, 0x50],
        [0x22, 0x23, 0x1F],
    ]);
    /// The colors a Super Game Boy gives a game that sends it none.
    pub const SGB: Self = Self([
        [0xFF, 0xEF, 0xCE],
        [0xDE, 0x94, 0x4A],
        [0xAD, 0x29, 0x21],
        [0x31, 0x18, 0x52],
    ]);
    /// White to black in even steps.
    pub const GRAYSCALE: Self = Self([
        [0xFF, 0xFF, 0xFF],
        [0xAA, 0xAA, 0xAA],
        [0x55, 0x55, 0x55],
        [0x00, 0x00, 0x00],
    ]);

    fn rgba(&self, shade: u8) -> [u8; 4] {
        let [r, g, b] = self.0[shade as usize];
        [r, g, b, 0xFF]
    }
}

fn state_layout() -> &'static str {
    static LAYOUT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    LAYOUT.get_or_init(state::layout_of::<(Cpu, (Machine, (Mbc, i64)))>)
}

/// Widens each 5-bit channel by repeating its top bits, as cgb-acid2's reference does.
fn rgba555(color: u16) -> [u8; 4] {
    let channel = |shift: u16| {
        let c = (color >> shift & 0x1F) as u8;
        c << 3 | c >> 2
    };
    [channel(0), channel(5), channel(10), 0xFF]
}

/// A console, with the cartridge in it if any.
pub struct GameBoy {
    cpu: Cpu,
    machine: Machine,
    dot_debt: i64,
    buttons: Buttons,
    cheats: Vec<Code>,
    colors: Colors,
    frame: Vec<u8>,
    clock_speed: u32,
    sample_rate: u32,
    resample_ratio: f64,
    output: Output,
    sample_debt: f64,
    audio: Vec<f32>,
    // How much of the last frame a rumble cartridge's motor ran.
    rumble: f32,
    // Where the machine's dots stood as a frame that is not yet over began.
    frame_start: Option<u64>,
    link: Option<LinkSlot>,
    // Whether a Super Game Boy's picture is in the colours the game sends it, or in the palette's
    // shades (or colours) as a Game Boy's would be.
    sgb_colors: bool,
    // Whether a Super Game Boy's picture shows its border round the Game Boy's.
    border: bool,
    // A cartridge speaker (HuC-3), mixed into what the console plays: the dot its sound is
    // rendered to, its level and the console's there, and room for its changes.
    speaker_from: u64,
    speaker_level: i32,
    console_level: [i32; 2],
    speaker_changes: Vec<(u64, i32)>,
}

impl GameBoy {
    /// A Game Boy with no cartridge in, whose screen stays blank. `sample_rate` is that of the
    /// sound it makes, in Hz.
    pub fn new(sample_rate: u32) -> Self {
        Self {
            cpu: Cpu::new(),
            machine: Machine::post_boot(Chip::Dmg, None),
            dot_debt: 0,
            buttons: Buttons::default(),
            cheats: Vec::new(),
            colors: Palette::GREEN.into(),
            frame: vec![0; WIDTH * HEIGHT * 4],
            clock_speed: 1,
            sample_rate,
            resample_ratio: 1.0,
            output: Output::new(sample_rate),
            sample_debt: 0.0,
            audio: Vec::new(),
            rumble: 0.0,
            frame_start: None,
            link: None,
            sgb_colors: true,
            border: false,
            speaker_from: 0,
            speaker_level: 0,
            console_level: [0; 2],
            speaker_changes: Vec::new(),
        }
    }

    /// Puts a cartridge in and powers on: on a [`Model`], from the state its boot ROM leaves
    /// behind, or through a [`BootRom`], on the console that is for.
    ///
    /// The cartridge's RAM is new, so load its save next, and cheats are gone. The palettes set,
    /// the buttons held, and what is plugged into the console stay.
    pub fn insert<'a>(
        &mut self,
        cartridge: Cartridge,
        start: impl Into<Start<'a>>,
    ) -> Result<(), CartridgeError> {
        match start.into() {
            Start::Skipped(Model::Dmg) => self.insert_skipped(cartridge, Chip::Dmg)?,
            Start::Skipped(Model::Sgb) => self.insert_super(cartridge)?,
            Start::Skipped(Model::Cgb) => self.insert_skipped(cartridge, Chip::Cgb)?,
            Start::BootRom(rom) => {
                let mbc = Mbc::new(cartridge)?;
                self.reset(Machine::new(rom.chip, Some(mbc), Some(&rom.bytes)));
            }
        }
        // Another size of picture shows from now on, not from the first frame.
        let (width, height) = self.frame_size();
        if self.frame.len() != width * height * 4 {
            self.present();
        }
        Ok(())
    }

    // Starts from the state the boot ROM leaves behind (Pan Docs, "Power Up Sequence").
    fn insert_skipped(&mut self, cartridge: Cartridge, model: Chip) -> Result<(), CartridgeError> {
        let checksum_zero = cartridge.header_checksum() == 0;
        let monochrome = cartridge.color() == ColorSupport::Monochrome;
        let title_sum = cartridge.title_sum();
        self.reset(Machine::post_boot(model, Some(Mbc::new(cartridge)?)));
        // Set here, not in the post-boot machine a state loads into, so a state from before
        // this count is not hidden.
        if model == Chip::Dmg {
            self.machine.hidden_frames = machine::HIDDEN_FROM_START;
        }
        self.cpu.regs = match model {
            Chip::Dmg => Registers {
                a: 0x01,
                f: if checksum_zero { 0x80 } else { 0xB0 },
                b: 0x00,
                c: 0x13,
                d: 0x00,
                e: 0xD8,
                h: 0x01,
                l: 0x4D,
                sp: 0xFFFE,
                pc: 0x0100,
            },
            // For a cartridge without CGB support (Pan Docs, "Power-Up Sequence").
            Chip::Cgb if monochrome => {
                let [h, l] = match title_sum {
                    0x43 | 0x58 => [0x99, 0x1A],
                    _ => [0x00, 0x7C],
                };
                Registers {
                    a: 0x11,
                    f: 0x80,
                    b: title_sum,
                    c: 0x00,
                    d: 0x00,
                    e: 0x08,
                    h,
                    l,
                    sp: 0xFFFE,
                    pc: 0x0100,
                }
            }
            Chip::Cgb => Registers {
                a: 0x11,
                f: 0x80,
                b: 0x00,
                c: 0x00,
                d: 0xFF,
                e: 0x56,
                h: 0x00,
                l: 0x0D,
                sp: 0xFFFE,
                pc: 0x0100,
            },
        };
        Ok(())
    }

    // Starts a Game Boy on a Super Game Boy as its boot ROM leaves it (Pan Docs, "Power Up
    // Sequence"). A game whose header marks SGB support can send it packets; any other is
    // coloured in its default palette.
    fn insert_super(&mut self, cartridge: Cartridge) -> Result<(), CartridgeError> {
        let sgb = Sgb::new(cartridge.rom());
        self.insert_skipped(cartridge, Chip::Dmg)?;
        self.machine.sgb = Some(Box::new(sgb));
        self.cpu.regs = Registers {
            a: 0x01,
            f: 0x00,
            b: 0x00,
            c: 0x14,
            d: 0x00,
            e: 0x00,
            h: 0xC0,
            l: 0x60,
            sp: 0xFFFE,
            pc: 0x0100,
        };
        Ok(())
    }

    /// Whether a Super Game Boy shows the game in the colors the game sends it, as it starts, or
    /// in [`Self::set_palette`]'s as a Game Boy would. The game runs on the SGB either way, so
    /// this can change mid-game; it takes effect on the current frame.
    pub fn set_sgb_colors(&mut self, on: bool) {
        self.sgb_colors = on;
        if self.machine.mbc.is_some() {
            self.present();
        }
    }

    /// Whether a Super Game Boy shows the colors the game sends it.
    pub fn sgb_colors(&self) -> bool {
        self.sgb_colors
    }

    /// Whether a Super Game Boy's picture is the whole SNES screen with its border round the
    /// game, or the game alone (as it starts). Takes effect on the current frame.
    pub fn set_sgb_border(&mut self, on: bool) {
        self.border = on;
        if self.machine.mbc.is_some() {
            self.present();
        }
    }

    /// Whether a Super Game Boy's border is set to show.
    pub fn sgb_border(&self) -> bool {
        self.border
    }

    /// The picture's width and height: [`WIDTH`] x [`HEIGHT`], or on a Super Game Boy showing its
    /// border, [`SGB_BORDER_WIDTH`] x [`SGB_BORDER_HEIGHT`].
    pub fn frame_size(&self) -> (usize, usize) {
        if self.border && self.machine.sgb.is_some() {
            (sgb::BORDER_WIDTH, sgb::BORDER_HEIGHT)
        } else {
            (WIDTH, HEIGHT)
        }
    }

    /// Colors a Game Boy game running on a Color with `colors`, such as one of the boot ROM's
    /// [`compatibility::Held`] choices, in place of those it has; false, changing nothing, for
    /// any other game or while the boot ROM runs. The Color holds five bits of each channel.
    pub fn set_cgb_palette(&mut self, colors: impl Into<Colors>) -> bool {
        self.machine.recolour_compatibility(&colors.into().to_rgb555())
    }

    /// The console the game runs on. [`GameBoy::load_state`] can change it.
    pub fn model(&self) -> Model {
        match self.machine.model {
            Chip::Cgb => Model::Cgb,
            Chip::Dmg if self.machine.sgb.is_some() => Model::Sgb,
            Chip::Dmg => Model::Dmg,
        }
    }

    /// Whether a boot ROM is still mapped: it has not handed over to the cartridge.
    pub fn booting(&self) -> bool {
        self.machine.booting()
    }

    fn reset(&mut self, machine: Machine) {
        let linked = self.machine.infrared.linked;
        let printer = self.machine.printer.take().map(|mut printer| {
            printer.moved();
            printer
        });
        self.machine = machine;
        self.machine.printer = printer;
        self.machine.set_link(self.link.clone());
        self.machine.infrared.linked = linked;
        self.frame_start = None;
        self.machine.hold_buttons(self.buttons);
        self.cheats.clear();
        self.restart_output();
        self.cpu = Cpu::new();
        self.dot_debt = 0;
    }

    /// The cartridge in it.
    pub fn cartridge(&self) -> Option<&Cartridge> {
        self.machine.mbc.as_ref().map(Mbc::cartridge)
    }

    /// The cartridge RAM a battery keeps, as the game sees it. This is not a whole save: it
    /// lacks a cartridge's clock, which [`Self::battery_save`] has.
    pub fn battery_ram(&self) -> Option<&[u8]> {
        self.machine.mbc.as_ref()?.battery_ram()
    }

    /// Changes whenever the game changes what the battery keeps; equal values mean nothing new
    /// to save. A clock's time passing is no change.
    pub fn save_generation(&self) -> u64 {
        self.machine.mbc.as_ref().map_or(0, Mbc::ram_generation)
    }

    /// What a battery keeps, to write to a save file: the RAM, then for a cartridge with a clock
    /// the footer other emulators write too. `None` for a cartridge that keeps nothing.
    pub fn battery_save(&self) -> Option<Vec<u8>> {
        self.machine.mbc.as_ref()?.battery_save()
    }

    /// How many frames run in the time one takes, so a cartridge's clock keeps to real time
    /// while the game is fast-forwarded. Exact for speeds up to 8.
    pub fn set_clock_speed(&mut self, speed: u32) {
        self.clock_speed = speed.max(1);
    }

    /// What [`Self::set_clock_speed`] set, 1 to start with.
    pub fn clock_speed(&self) -> u32 {
        self.clock_speed
    }

    /// Runs a cartridge's clock up to `now_ms`, in Unix ms, when it is `at_least_ms` or more
    /// behind, and says whether it did. A clock that never knew the time takes `now_ms`.
    pub fn catch_up_clock(&mut self, now_ms: u64, at_least_ms: u64) -> bool {
        self.machine
            .mbc
            .as_mut()
            .is_some_and(|mbc| mbc.catch_up_clock(now_ms, at_least_ms))
    }

    /// Puts a save file's contents in the cartridge: what [`Self::battery_save`] gives, or the
    /// RAM alone. Do so after [`Self::insert`], before the first frame.
    pub fn load_battery_save(&mut self, save: &[u8]) -> Result<(), SaveError> {
        match &mut self.machine.mbc {
            Some(mbc) => mbc.load_battery_ram(save),
            None => Err(SaveError::NoBattery),
        }
    }

    /// Writes the game's state into `out`, which it replaces. A state is taken between
    /// instructions, with a game running past its boot ROM.
    pub fn save_state(&self, out: &mut Vec<u8>) -> Result<(), StateError> {
        self.save(out, true)
    }

    /// The same without the seal, which takes most of the time: for a state the host keeps
    /// in memory and gives back to [`GameBoy::load_snapshot`] alone.
    pub fn save_snapshot(&self, out: &mut Vec<u8>) -> Result<(), StateError> {
        self.save(out, false)
    }

    fn save(&self, out: &mut Vec<u8>, sealed: bool) -> Result<(), StateError> {
        // A parked side sits between instructions as any other; a stalled one mid-transfer.
        let between = self.frame_start.is_none() && !self.machine.link_mid_transfer();
        let Some(mbc) = self.machine.mbc.as_ref().filter(|_| !self.booting() && between) else {
            return Err(StateError::NotRunning);
        };
        state::begin(
            out,
            &Header {
                layout: state_layout(),
                model: self.machine.model as u8,
                game: mbc.cartridge().identity(),
            },
        );
        #[cfg(any(debug_assertions, test))]
        assert!(!self.machine.ppu.planned(), "a state taken under a planned line");
        self.cpu.save_to(out);
        self.machine.save_to(out);
        mbc.save_to(out);
        self.dot_debt.save_to(out);
        state::finish(out, sealed);
        Ok(())
    }

    /// Returns to a state of the inserted game on the model it was taken on, which
    /// [`GameBoy::model`] then answers. Nothing changes unless the whole state reads.
    pub fn load_state(&mut self, state: &[u8]) -> Result<(), StateError> {
        self.load(state, true)
    }

    /// Returns to a state [`GameBoy::save_snapshot`] wrote.
    pub fn load_snapshot(&mut self, state: &[u8]) -> Result<(), StateError> {
        self.load(state, false)
    }

    fn load(&mut self, state: &[u8], sealed: bool) -> Result<(), StateError> {
        let (header, layout, mut r) = state::open(state, sealed)?;
        let Some(running) = &self.machine.mbc else {
            return Err(StateError::NotRunning);
        };
        if header.game != running.cartridge().identity() {
            return Err(StateError::OtherGame);
        }
        let model = match header.model {
            0 => Chip::Dmg,
            1 => Chip::Cgb,
            _ => return Err(StateError::Incompatible),
        };
        let mut mbc = Mbc::new(running.cartridge().clone()).expect("the cartridge is in");
        // A Super Game Boy goes on being one for a Game Boy's state, with the state's side of it
        // if it has one (else as a game that found none). A Game Boy drops the state's, as a
        // palette chosen for it asks; a Color game takes the state's console whole, as for any
        // state. A Game Boy game on a Color (its colours chosen) is a Game Boy here.
        let fresh_sgb = self.machine.sgb.is_some().then(|| {
            let mut sgb = Sgb::new(running.cartridge().rom());
            sgb.shown = true;
            Box::new(sgb)
        });
        let running_color = self.machine.model == Chip::Cgb
            && running.cartridge().color() != ColorSupport::Monochrome;
        let mut cpu = Cpu::new();
        let mut machine = Machine::post_boot(model, None);
        let mut dot_debt = 0i64;
        let mut parts = (&mut cpu, (&mut machine, (&mut mbc, &mut dot_debt)));
        parts.load_from(&mut r, &layout)?;
        state::end(&r)?;
        // A run overshoots by up to one instruction: a speed switch's stall of almost two frames.
        if !machine.sane() || !(-4 * CYCLES_PER_FRAME as i64..=0).contains(&dot_debt) {
            return Err(StateError::Corrupt);
        }
        mbc.map_rom();
        mbc.follow(running);
        // A Color's state stays a Color's: its picture is colours, not shades for the SGB.
        machine.sgb = match fresh_sgb {
            _ if model == Chip::Cgb => None,
            Some(fresh) => machine.sgb.take().or(Some(fresh)),
            None if running_color => machine.sgb.take(),
            None => None,
        };
        machine.insert(mbc);
        machine.hold_buttons(self.buttons);
        machine.set_link(self.link.clone());
        machine.infrared.linked = self.machine.infrared.linked;
        // The host's printer stays plugged in or out; what it was doing comes from the state.
        machine.printer = match (self.machine.printer.take(), machine.printer.take()) {
            (Some(mut printer), Some(mut loaded)) => {
                printer.resume(&mut loaded);
                Some(printer)
            }
            (Some(mut printer), None) => {
                printer.moved();
                Some(printer)
            }
            (None, _) => None,
        };
        if machine.printer.is_none() {
            machine.printer_reply = None;
        }
        self.cpu = cpu;
        self.machine = machine;
        self.dot_debt = dot_debt;
        self.frame_start = None;
        self.restart_output();
        self.present();
        Ok(())
    }

    /// Scales the number of samples produced per frame, to track the audio device's clock.
    pub fn set_resample_ratio(&mut self, ratio: f64) {
        self.resample_ratio = ratio;
        self.output.set_ratio(ratio);
    }

    /// Holds `buttons` down, and lets go of any other, from now on.
    pub fn set_buttons(&mut self, buttons: Buttons) {
        self.buttons = buttons;
        self.machine.set_buttons(buttons);
    }

    /// The buttons last set, which a state does not carry: a loaded state keeps them held.
    pub fn buttons(&self) -> Buttons {
        self.buttons
    }

    /// Applies `codes` to the inserted game in place of the ones before, until another
    /// cartridge goes in; with none in, does nothing. A state loads with them still applied.
    pub fn set_cheats(&mut self, codes: &[Code]) {
        let Some(mbc) = &self.machine.mbc else {
            return;
        };
        let rom = cheat::patched_rom(mbc, codes);
        self.machine.patch_rom(rom);
        self.cheats = codes.to_vec();
    }

    /// What [`Self::set_palette`] set, [`Palette::GREEN`] to start with.
    pub fn palette(&self) -> Colors {
        self.colors
    }

    /// Draws a Game Boy game in `colors`: a [`Palette`]'s four shades, or [`Colors`] with a
    /// palette for each layer, as a Color shows it. For a game on [`Model::Dmg`], or on
    /// [`Model::Sgb`] with [`Self::set_sgb_colors`] off; a Color has its own palettes
    /// ([`Self::set_cgb_palette`]). Takes effect on the current frame, so a paused game shows
    /// the change too.
    pub fn set_palette(&mut self, colors: impl Into<Colors>) {
        self.colors = colors.into();
        if self.machine.mbc.is_some() {
            self.present();
        }
    }

    /// The picture: RGBA, a byte each, [`Self::frame_size`] pixels, row by row from the top.
    pub fn frame(&self) -> &[u8] {
        &self.frame
    }

    /// Appends the interleaved stereo samples produced since the last call.
    pub fn drain_audio(&mut self, out: &mut Vec<f32>) {
        out.extend_from_slice(&self.audio);
        self.audio.clear();
        self.output.drain(out);
    }

    /// Whether the cartridge has an accelerometer (MBC7).
    pub fn has_accelerometer(&self) -> bool {
        self.machine.mbc.as_ref().is_some_and(Mbc::has_accelerometer)
    }

    /// What an accelerometer in the cartridge reads: the acceleration along the screen's x
    /// (right) and y (up), in g, gravity included. A state does not carry it.
    pub fn set_acceleration(&mut self, g: [f32; 2]) {
        if let Some(mbc) = &mut self.machine.mbc {
            mbc.set_acceleration(g);
        }
    }

    /// Whether the cartridge has a camera (Game Boy Camera / Pocket Camera).
    pub fn has_camera(&self) -> bool {
        self.machine.mbc.as_ref().is_some_and(Mbc::has_camera)
    }

    /// What a camera in the cartridge sees from now on: [`CAMERA_WIDTH`] by [`CAMERA_HEIGHT`]
    /// grey bytes (0 black, 255 white), row by row, or `None` for nothing. A state does not
    /// carry it.
    pub fn set_camera_picture(&mut self, picture: Option<std::sync::Arc<[u8]>>) {
        if let Some(mbc) = &mut self.machine.mbc {
            mbc.set_camera_picture(picture);
        }
    }

    /// How much of the last frame a rumble cartridge's motor ran, from 0 to 1: a game may switch
    /// it within a frame to make it weaker.
    pub fn rumble(&self) -> f32 {
        self.rumble
    }

    /// Runs a frame, and says whether it ended: always, unless linked. One waiting on the other
    /// side of a link stops short, showing and playing nothing new, and the next call runs what
    /// is left of it (see [`link`]).
    pub fn run_frame(&mut self) -> bool {
        let start = match self.frame_start {
            Some(start) => start,
            None => {
                if self.machine.mbc.is_none() {
                    self.blank_output();
                    return true;
                }
                // Counted from the frame's start, as a state loaded or a cartridge put in since
                // moved the machine's dots.
                let start = self.machine.now();
                if let Some(mbc) = &mut self.machine.mbc {
                    mbc.take_motor_dots(start);
                }
                self.dot_debt += CYCLES_PER_FRAME as i64;
                start
            }
        };
        if !self.run_debt() {
            self.frame_start = Some(start);
            return false;
        }
        self.frame_start = None;
        let now = self.machine.now();
        if let Some(mbc) = &mut self.machine.mbc {
            mbc.run_clock(CYCLES_PER_FRAME as u64 * rtc::TICKS_PER_DOT / self.clock_speed as u64);
            let ran = mbc.take_motor_dots(now);
            self.rumble = (ran as f32 / now.saturating_sub(start).max(1) as f32).min(1.0);
        }
        for &code in &self.cheats {
            if let Code::Shark { bank, address, value } = code {
                self.machine.poke(bank, address, value);
            }
        }
        if let Some(sgb) = &mut self.machine.sgb {
            sgb.end_frame(self.machine.ppu.frame());
        }
        self.present();
        self.machine.hidden_frames = self.machine.hidden_frames.saturating_sub(1);
        self.render_audio();
        true
    }

    // Starts the sound over where the machine stands, silent from there.
    fn restart_output(&mut self) {
        let apu = &self.machine.apu;
        let cycle = apu.cycle();
        let speaker = self.machine.mbc.as_ref().map_or(0, |mbc| mbc.speaker_level(cycle));
        (self.speaker_from, self.speaker_level) = (cycle, speaker);
        self.console_level = apu.level();
        self.output.restart(cycle, self.console_level.map(|l| l + speaker));
    }

    // Renders the frame's sound: the APU's, with a cartridge speaker's added where it plays.
    fn render_audio(&mut self) {
        let apu = &mut self.machine.apu;
        let until = apu.cycle();
        let speaker = &mut self.speaker_changes;
        speaker.clear();
        if let Some(mbc) = &mut self.machine.mbc {
            mbc.speaker_changes(self.speaker_from, until, speaker);
        }
        self.speaker_from = until;
        if speaker.is_empty() && self.speaker_level == 0 {
            let console = &mut self.console_level;
            let changes = apu.drain_changes().inspect(|&(_, level)| *console = level);
            self.output.render(changes, until);
            return;
        }
        // Both in order of their dots, merged; at one dot the console's comes first.
        let (mut console, mut level) = (self.console_level, self.speaker_level);
        let mut ours = speaker.iter().copied().peekable();
        let mut theirs = apu.drain_changes().peekable();
        let merged = std::iter::from_fn(|| {
            let take_ours = match (theirs.peek(), ours.peek()) {
                (None, None) => return None,
                (Some(c), Some(s)) => s.0 < c.0,
                (None, Some(_)) => true,
                (Some(_), None) => false,
            };
            let at = if take_ours {
                let (at, next) = ours.next()?;
                level = next;
                at
            } else {
                let (at, next) = theirs.next()?;
                console = next;
                at
            };
            Some((at, console.map(|l| l + level)))
        });
        self.output.render(merged, until);
        drop(theirs);
        (self.console_level, self.speaker_level) = (console, level);
    }

    fn present(&mut self) {
        let (width, height) = self.frame_size();
        let resized = self.frame.len() != width * height * 4;
        if resized {
            self.frame = vec![0; width * height * 4];
        }
        if self.machine.sgb.is_some() {
            self.present_super();
            return;
        }
        let pixels = self.frame.as_chunks_mut::<4>().0;
        if self.machine.hidden_frames > 0 {
            // The picture's lightest shade, as a blank LCD shows.
            let blank = self.colors.background.rgba(0);
            pixels.fill(blank);
            return;
        }
        let shown = pixels.iter_mut().zip(self.machine.ppu.frame());
        if self.machine.model == Chip::Cgb {
            shown.for_each(|(pixel, &value)| *pixel = rgba555(value));
        } else if self.colors != self.colors.background.into() {
            let table = self.colors.table();
            shown.for_each(|(pixel, &value)| *pixel = table[value as usize & 15]);
        } else {
            // Each channel a select by the shade's two bits, with no lookup, which vectorizes.
            let [s0, s1, s2, s3] = self.colors.background.0;
            shown.for_each(|(pixel, &value)| {
                let low = 0u8.wrapping_sub(value as u8 & 1);
                let high = 0u8.wrapping_sub(value as u8 >> 1 & 1);
                let channel = |c: usize| {
                    let even = s0[c] ^ (s0[c] ^ s1[c]) & low;
                    let odd = s2[c] ^ (s2[c] ^ s3[c]) & low;
                    even ^ (even ^ odd) & high
                };
                *pixel = [channel(0), channel(1), channel(2), 0xFF];
            });
        }
    }

    // A Super Game Boy's picture: the game in its palettes by tile (or in the palette's shades),
    // inside the border or alone. A masked picture, and one whose LCD is off, keeps what it last
    // took, which is coloured afresh each time.
    fn present_super(&mut self) {
        let (width, _) = self.frame_size();
        let Some(sgb) = self.machine.sgb.as_deref_mut() else {
            return;
        };
        if sgb.mask != 1 && self.machine.ppu.enabled() {
            for (kept, &value) in sgb.picture.iter_mut().zip(self.machine.ppu.frame()) {
                *kept = value as u8 & 15;
            }
        }
        let sgb = &*sgb;
        let bordered = width == sgb::BORDER_WIDTH;
        let (left, top) = if bordered { (sgb::SCREEN_X, sgb::SCREEN_Y) } else { (0, 0) };
        let pixels = self.frame.as_chunks_mut::<4>().0;
        let backdrop = sgb.palettes[0][0];
        if bordered {
            for y in 0..sgb::BORDER_HEIGHT {
                for x in 0..sgb::BORDER_WIDTH {
                    let inside = (left..left + WIDTH).contains(&x) && (top..top + HEIGHT).contains(&y);
                    if inside {
                        continue;
                    }
                    pixels[y * width + x] = match sgb.border(x, y) {
                        Some(colour) => rgba555(colour),
                        None if sgb.bordered => rgba555(backdrop),
                        None => [0, 0, 0, 0xFF],
                    };
                }
            }
        }
        // What a Game Boy shows for each of its pixel values: the palette layer in bits 2-3.
        let shades = self.colors.table();
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let value = sgb.picture[y * WIDTH + x];
                let blank = !sgb.shown || sgb.mask == 3;
                let border = if bordered { sgb.border(left + x, top + y) } else { None };
                pixels[(top + y) * width + left + x] = match (border, sgb.mask) {
                    (Some(colour), _) => rgba555(colour),
                    (None, 2) => [0, 0, 0, 0xFF],
                    _ if !self.sgb_colors => shades[if blank { 0 } else { value as usize & 15 }],
                    _ if blank => rgba555(backdrop),
                    _ => rgba555(sgb.colour(x, y, value as u16)),
                };
            }
        }
    }

    #[cfg(test)]
    fn run_dots(&mut self, dots: i64) {
        self.dot_debt += dots;
        self.run_debt();
    }

    // Runs the CPU until the dots owed are paid, whether they were: a transfer waiting on the
    // other Game Boy stops it short, as does an infrared receiver that has come to where the
    // other side's light is known to.
    fn run_debt(&mut self) -> bool {
        self.machine.take_link_byte();
        // Nothing reads the machine between these steps.
        let eager = std::mem::replace(&mut self.machine.eager, false);
        self.machine.bounded = true;
        while self.dot_debt > 0 && !self.machine.link_stalled() && !self.machine.ir_stalled() {
            let start = self.machine.now();
            let end = start + self.dot_debt as u64;
            self.machine.reach = self.machine.ir_limit().map_or(end, |limit| end.min(limit));
            // A quiet cycle left after a step is short of where the debt ends.
            self.machine.run_cpu(&mut self.cpu);
            self.dot_debt -= (self.machine.now() - start) as i64;
            self.machine.take_link_byte();
        }
        self.machine.settle();
        self.machine.ppu.settle_drawing();
        self.machine.flush_apu();
        self.machine.bounded = false;
        self.machine.eager = eager;
        self.dot_debt <= 0
    }

    /// Plugs a Game Boy Printer into the serial port, or with `false` takes it out. It answers
    /// only while no other Game Boy is linked, and only to the printer's packets.
    pub fn set_printer(&mut self, on: bool) {
        if on != self.machine.printer.is_some() {
            self.machine.printer = on.then(Default::default);
        }
    }

    /// The oldest sheet the printer has finished and not handed over yet.
    pub fn take_printout(&mut self) -> Option<printer::Printout> {
        let now = self.machine.now();
        self.machine.printer.as_mut()?.take_printout(now)
    }

    /// The serial port, to link to another Game Boy's: see [`link`].
    pub fn serial(&mut self) -> link::SerialPort<'_> {
        link::SerialPort::new(self)
    }

    /// Where the serial port's link stands.
    pub fn serial_status(&self) -> link::SerialStatus {
        link::SerialStatus::of(self)
    }

    /// The infrared port, a Color's or a cartridge's, to face another's: see [`link`].
    pub fn infrared(&mut self) -> link::InfraredPort<'_> {
        link::InfraredPort::new(self)
    }

    /// Where the infrared port stands.
    pub fn infrared_status(&self) -> link::InfraredStatus {
        link::InfraredStatus::of(self)
    }

    /// Whether a frame has begun and not ended: one the other side of a link stopped short.
    pub fn mid_frame(&self) -> bool {
        self.frame_start.is_some()
    }

    /// What a read of `addr` finds, without anything the read would set going.
    pub fn peek(&self, addr: u16) -> u8 {
        self.machine.load(addr)
    }

    // A blank screen and silence, until a cartridge is put in.
    fn blank_output(&mut self) {
        let blank = self.colors.background.rgba(0);
        self.frame.as_chunks_mut::<4>().0.fill(blank);
        self.sample_debt += self.sample_rate as f64 * self.resample_ratio / FRAME_RATE;
        let samples = self.sample_debt as usize;
        self.sample_debt -= samples as f64;
        self.audio.extend(std::iter::repeat_n(0.0, samples * 2));
    }
}

impl std::fmt::Debug for GameBoy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GameBoy")
            .field("model", &self.model())
            .field("cartridge", &self.cartridge())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_rate_follows_the_dot_clock() {
        assert!((FRAME_RATE - 59.7275).abs() < 1e-4);
    }

    #[test]
    fn audio_keeps_pace_with_the_sample_rate() {
        let mut gb = GameBoy::new(48_000);
        gb.set_resample_ratio(1.001);
        let frames = 600;
        let mut out = Vec::new();
        for _ in 0..frames {
            gb.run_frame();
            gb.drain_audio(&mut out);
        }
        let expected = (frames as f64 * 48_000.0 * 1.001 / FRAME_RATE) as i64;
        assert_eq!(out.len() % 2, 0);
        assert!((out.len() as i64 / 2 - expected).abs() <= 1);
    }

    #[test]
    fn a_cgb_hands_a_monochrome_cartridge_its_title_s_sum() {
        let regs_for = |title: u8| {
            let mut rom = vec![0; 0x8000];
            rom[0x134] = title;
            rom[0x14B] = 0x01;
            rom[0x14D] = rom[0x134..0x14D]
                .iter()
                .fold(0u8, |sum, &byte| sum.wrapping_sub(byte).wrapping_sub(1));
            let mut gb = GameBoy::new(48_000);
            gb.insert(Cartridge::new(rom).unwrap(), Model::Cgb).unwrap();
            let r = gb.cpu.regs;
            (r.b, r.d, r.e, r.h, r.l)
        };
        assert_eq!(regs_for(0x01), (0x01, 0x00, 0x08, 0x00, 0x7C));
        assert_eq!(regs_for(0x43), (0x43, 0x00, 0x08, 0x99, 0x1A));
    }

    #[test]
    fn an_infrared_led_already_lit_when_linked_is_sent_as_a_change() {
        let mut rom = blank_cartridge().rom().to_vec();
        rom[0x143] = 0xC0;
        rom[0x14D] = rom[0x134..0x14D]
            .iter()
            .fold(0u8, |x, &b| x.wrapping_sub(b).wrapping_sub(1));
        let mut gb = GameBoy::new(48_000);
        gb.insert(Cartridge::new(rom).unwrap(), Model::Cgb).unwrap();
        gb.machine.store_now(0xFF56, 0x01);
        let status = gb.infrared_status();
        assert_eq!((status.sensing, status.sending), (false, true));
        let mut light = Vec::new();
        gb.infrared().take_light(&mut light);
        assert!(light.is_empty(), "unlinked, the light goes nowhere");
        gb.infrared().connect();
        gb.infrared().take_light(&mut light);
        assert_eq!(light, [(gb.infrared_status().dots, true)]);
    }

    fn blank_cartridge() -> Cartridge {
        let mut rom = vec![0; 0x8000];
        rom[0x14D] = rom[0x134..0x14D]
            .iter()
            .fold(0u8, |x, &b| x.wrapping_sub(b).wrapping_sub(1));
        Cartridge::new(rom).unwrap()
    }

    #[test]
    fn a_cartridge_clock_keeps_to_real_time_at_any_speed() {
        let clock_after = |speed: u32| {
            let mut rom = vec![0; 0x8000];
            rom[0x147] = 0x10;
            rom[0x149] = 0x02;
            rom[0x14D] = rom[0x134..0x14D]
                .iter()
                .fold(0u8, |x, &b| x.wrapping_sub(b).wrapping_sub(1));
            let mut gb = GameBoy::new(48_000);
            gb.insert(Cartridge::new(rom).unwrap(), Model::Dmg).unwrap();
            gb.set_clock_speed(speed);
            for _ in 0..60 * speed {
                gb.run_frame();
            }
            gb.battery_save().unwrap().split_off(0x2000)
        };
        let normal = clock_after(1);
        assert_eq!(normal[0], 1);
        assert_eq!(clock_after(8), normal);
    }

    #[test]
    fn game_audio_keeps_pace_with_the_sample_rate() {
        let mut gb = GameBoy::new(44_100);
        gb.insert(blank_cartridge(), Model::Dmg).unwrap();
        gb.set_resample_ratio(0.999);
        let frames = 600;
        let mut out = Vec::new();
        for _ in 0..frames {
            gb.run_frame();
            gb.drain_audio(&mut out);
        }
        let expected = frames as f64 * 44_100.0 * 0.999 / FRAME_RATE;
        assert_eq!(out.len() % 2, 0);
        assert!((out.len() as f64 / 2.0 - expected).abs() <= 2.0);
    }

    #[test]
    fn a_game_boy_game_takes_a_color_s_colours_and_gives_them_back() {
        let mut gb = GameBoy::new(48_000);
        gb.insert(blank_cartridge(), Model::Dmg).unwrap();
        gb.run_frame();
        let colors = compatibility::Held::RightB.colors();
        let lightest = colors.background;
        gb.set_palette(colors);
        assert_eq!(gb.model(), Model::Dmg);
        assert_eq!(gb.frame()[..4], lightest.rgba(0));
        assert_eq!(lightest.0[0], [0, 0, 0]);
        gb.run_frame();
        assert_eq!(gb.frame()[..4], lightest.rgba(0));
        gb.set_palette(Palette::GREEN);
        assert_eq!(gb.frame()[..4], Palette::GREEN.rgba(0));
    }

    #[test]
    fn palette_change_repaints_the_current_frame() {
        let mut gb = GameBoy::new(48_000);
        gb.insert(blank_cartridge(), Model::Dmg).unwrap();
        gb.run_frame();
        assert_eq!(gb.frame()[..4], Palette::GREEN.rgba(0));
        gb.set_palette(Palette::GRAYSCALE);
        assert_eq!(gb.frame()[..4], Palette::GRAYSCALE.rgba(0));
    }

    #[test]
    fn the_sgb_palette_is_the_one_it_starts_with() {
        assert_eq!(Palette::from_rgb555(sgb::DEFAULT_PALETTE), Palette::SGB);
    }

    #[test]
    fn colors_go_to_a_color_and_back_unchanged() {
        for held in compatibility::Held::ALL {
            assert_eq!(Colors::from_rgb555(held.colors().to_rgb555()), held.colors());
        }
    }

    #[test]
    fn the_model_tells_a_super_game_boy() {
        let mut gb = GameBoy::new(48_000);
        for model in [Model::Dmg, Model::Sgb, Model::Cgb] {
            gb.insert(blank_cartridge(), model).unwrap();
            assert_eq!(gb.model(), model);
        }
        gb.insert(blank_cartridge(), &BootRom::builtin()).unwrap();
        assert_eq!(gb.model(), Model::Dmg);
        assert!(gb.booting());
    }

    #[test]
    fn without_a_cartridge_the_screen_is_blank() {
        let mut gb = GameBoy::new(48_000);
        assert!(gb.run_frame());
        assert!(gb.frame().chunks(4).all(|pixel| pixel == Palette::GREEN.rgba(0)));
        let mut audio = Vec::new();
        gb.drain_audio(&mut audio);
        assert!(!audio.is_empty() && audio.iter().all(|&sample| sample == 0.0));
    }
}
