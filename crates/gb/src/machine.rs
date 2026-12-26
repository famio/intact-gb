use std::sync::Arc;

use crate::apu::{Apu, Moment};
use crate::cartridge::ColorSupport;
use crate::cheat::Bank;
use crate::compatibility::{self, CompatibilityPalettes};
use crate::cpu::Bus;
use crate::infrared::{Infrared, Input};
use crate::link::{Link, LinkSlot};
use crate::printer::Printer;
use crate::mbc::Mbc;
use crate::sgb::Sgb;
use crate::ppu::{INT_STAT, LINE_CLOCK_DOTS, OamAccess, Ppu};
use crate::timer::Timer;
use crate::{Buttons, Chip};

mod plain;

// Eight bits at the slowest external clock, 8192 Hz.
const LINK_BYTE_DOTS: u64 = 8 * 512;
const INT_TIMER: u8 = 4;
const INT_SERIAL: u8 = 8;
const INT_JOYPAD: u8 = 16;
// What a CGB at normal speed takes two dots behind the rest of a mid-line write: LCDC's
// background and object enables, its two map selects and its tile data select, SCX but for its
// fine scroll, and SCY.
const LATE_LCDC_BITS: u8 = 0x5B;
const LATE_SCX_BITS: u8 = 0xF8;
const LATE_DOT: u16 = 3;
const DMA_LENGTH: u8 = 0xA0;
const DOTS_PER_CYCLE: u16 = 4;
// The dot of an M-cycle on which the CPU samples IF: halted, and running (its opcode fetch).
// Double speed's two-dot M-cycle clamps the second.
const HALT_SAMPLE_DOT: u16 = 1;
const FETCH_SAMPLE_DOT: u16 = 3;
// The dot the system counter's events land on, between the two samples: the timer's and the
// serial port's interrupts rise on it.
const COUNTER_DOT: u16 = 2;
// STOP's speed switch stalls the CPU for DIV's full 0x20000 and two M-cycles.
const SPEED_SWITCH_CYCLES: u32 = 32770;
const SPEED_RETURN_HELD_DOTS: u16 = 3;
// The system counter as each boot ROM hands over (gambatte div/start_inc).
const POST_BOOT_DIV_COUNTER: u16 = 0xABC8;
pub(crate) const POST_BOOT_DIV_COUNTER_CGB: u16 = 0x1E9C;
// As a CGB hands over to a cartridge without CGB support (mooneye misc/boot_div-cgbABCDE).
pub(crate) const POST_BOOT_DIV_COUNTER_CGB_COMPATIBLE: u16 = 0x2674;

#[derive(Default)]
struct Dma {
    source: u16,
    index: u8,
    value: u8,
    setup: bool,
    // A restart keeps OAM locked while the new transfer starts up.
    locked: bool,
    // Whether a byte went to OAM in the last M-cycle.
    moved: bool,
}

impl Dma {
    fn active(&self) -> bool {
        self.locked || self.index > 0
    }
}

#[derive(PartialEq)]
enum Region {
    External,
    Video,
    Work,
    Oam,
    Internal,
}

fn region(addr: u16) -> Region {
    match addr {
        0x8000..=0x9FFF => Region::Video,
        0xC000..=0xFDFF => Region::Work,
        0xFE00..=0xFEFF => Region::Oam,
        0xFF00..=0xFFFF => Region::Internal,
        _ => Region::External,
    }
}

// Whether nothing but memory answers at `addr` while no DMA runs: the cartridge, work RAM or
// high RAM.
const UNMAPPED: u32 = u32::MAX;
const WORK_RAM: u32 = 1 << 31;

#[inline(always)]
fn plain(addr: u16) -> bool {
    matches!(addr, 0x0000..=0x7FFF | 0xA000..=0xFDFF | 0xFF80..=0xFFFE)
}

pub const BOOT_ROM_SIZE: usize = 0x100;

const HDMA_BLOCK: u16 = 0x10;
// A 16-byte block takes 8 M-cycles at normal speed, 16 in double (Pan Docs, "VRAM DMA"). A
// general transfer and each HBlank's block take one more to start.
const HDMA_BLOCK_CYCLES: u16 = 8;

/// CGB VRAM DMA (FF51-FF55).
#[derive(Default)]
struct Hdma {
    source: u16,
    destination: u16,
    // Blocks left to copy; FF55 reads one less.
    blocks: u8,
    hblank: bool,
    // A block has been asked for and starts with the next M-cycle.
    due: bool,
    // Whether it found an HBlank the last time it looked.
    in_hblank: bool,
    // A general transfer has been written and waits for the CPU's next opcode fetch.
    general: bool,
}

pub struct Machine {
    pub model: Chip,
    pub mbc: Option<Mbc>,
    boot_rom: Option<Box<[u8]>>,
    boot_mapped: bool,
    pub ppu: Ppu,
    pub apu: Apu,
    pub timer: Timer,
    wram: Vec<u8>,
    wram_bank: u8,
    vram_bank: u8,
    speed_armed: bool,
    double_speed: bool,
    // Cycles until the one in which a speed switch restarts the system counter.
    counter_restart_in: u8,
    object_priority: u8,
    // FF72-FF75, which only hold what is written to them.
    scratch: [u8; 4],
    hdma: Hdma,
    // A PPU register write that lands in the next M-cycle.
    ppu_write: Option<(u16, u8)>,
    // A write to STAT, which the PPU takes with a dot: the M-cycle's last, or on a CGB at
    // normal speed the next cycle's first.
    stat_write: Option<u8>,
    // Set through an M-cycle the CPU spends halted, in which neither DMA makes progress, and
    // through the first of them.
    halted: bool,
    halting: bool,
    // A read of STAT or LY in double speed, which sees the PPU a dot before its M-cycle ends, and
    // what it saw.
    early_read: Option<u16>,
    early_value: u8,
    // IF as a halted and a running CPU sampled it during the last M-cycle.
    halt_sample: u8,
    fetch_sample: u8,
    // What the PPU raised on the last M-cycle's last dot, too late for that cycle's read of IF.
    late_interrupts: u8,
    // The IF bit of the interrupt just dispatched, which clears a quarter into the next M-cycle.
    acknowledged: u8,
    // FEA0-FEFF, which a CGB keeps what is written to, at an address without its bits 3 and 4.
    unusable: [u8; 0x60],
    hram: [u8; 0x7F],
    io: [u8; 0x80],
    ie: u8,
    interrupt_flags: u8,
    joypad_select: u8,
    buttons: Buttons,
    serial_data: u8,
    serial_control: u8,
    // Bits left to shift in a transfer this Game Boy clocks.
    serial_bits: u8,
    // The serial clock's last divider stage, which a transfer's start clears.
    serial_half: bool,
    #[cfg(test)]
    pub serial_out: Vec<u8>,
    dma: Option<Dma>,
    // DMA's hold of OAM and the byte it moved in the last M-cycle, which reach the PPU with the
    // next cycle's first dot.
    dma_held: bool,
    dma_byte: Option<(usize, u8)>,
    pub dots: u64,
    // M-cycles from this one on in which nothing happens but the PPU, the APU and the timer
    // running on undisturbed, and those of them the CPU has taken that the three have yet to.
    // Whatever changes the machine outside `pass_quietly` must `settle` first.
    quiet: u32,
    // `quiet` as it stood when the three last caught up.
    caught_up_at: u32,
    // `quiet` as the cycles began, none if they have been ended, and for how many of them
    // HBlank DMA went on finding the HBlank it was in.
    quiet_from: u32,
    hblank_for: u32,
    // Whether the cycles began with HBlank DMA to look for an HBlank in them: not with the CPU
    // asleep, which fetches no opcode until a cycle that is not quiet wakes it.
    hblank_watched: bool,
    // Quiet cycles the rest of the machine counted on beyond those the PPU let it take.
    spare: u32,
    // Mode 0's request for STAT that is sure in the cycle after the quiet ones: its dot of that
    // cycle, from 1, and its line with the count of the line's dots it is. The cycle passes as
    // they do but for the request.
    rise: Option<(u16, u8, u16)>,
    // The same of the cycle just passed so, with the cycles after it still to count on.
    risen: Option<(u16, u8, u16)>,
    // Of the cycles the three have yet to catch up over, those the timer, the serial port and
    // the APU have, ahead of the PPU.
    counters_ahead: u32,
    // The PPU's dots without a request beyond the quiet cycles, with STAT's that ends them as
    // `ppu.quiet_dots` has it.
    ppu_after: (u32, Option<(u8, u16)>),
    // The same beyond a cycle the rest ended them for, passed with the PPU left behind, with
    // the cycles after it still to count on.
    ticked_ahead: Option<(u32, Option<(u8, u16)>)>,
    // A PPU register write made in a quiet cycle, to land as the PPU runs: the dots to it, the
    // dots it was made with, the register and the value.
    landing: Option<(u32, u32, u16, u8)>,
    // When each such request the PPU has still to catch up over is to come, in dots since
    // power-on.
    #[cfg(any(debug_assertions, test))]
    foreseen: Vec<u64>,
    // The count of them from which the HBlank is on, where it begins among them.
    hblank_from: u32,
    // What checking builds hold a read answered ahead to, as `seen` holds one made.
    held: [Option<(u8, u32)>; 2],
    // Whether the halted CPU's sample is still the one the quiet cycles' first left it.
    halt_lags: bool,
    // An acknowledge taken ahead of its cycle: the quiet cycles left then, its bit and the
    // halted and the running CPU's samples before it.
    landed: Option<(u32, u8, u8, u8)>,
    // STAT and LY as last read in a quiet cycle: the value, and what `quiet` must be over for a
    // read to come to the same.
    seen: [std::cell::Cell<Option<(u8, u32)>>; 2],
    /// Has a build that checks itself take each quiet cycle the long way and compare, where
    /// it otherwise compares the cycles' sum as the three catch up. Whoever reads the three
    /// between the CPU's steps wants this, or to `settle` first.
    pub eager: bool,
    // The cartridge's ROM, and where each 4 KiB of the address space lies in it or, with
    // `WORK_RAM` set, in work RAM: `UNMAPPED` where neither answers as plain memory. Whatever
    // moves a bank or the boot ROM must `map_pages`.
    rom: std::sync::Arc<[u8]>,
    pages: [u32; 16],
    /// Where `dots` stands when whoever steps the CPU stops: a halted CPU's cycles up to there
    /// may pass in one of its steps.
    pub reach: u64,
    /// Ends the quiet cycles by `reach`: with one left, the CPU's next step starts short of it.
    pub bounded: bool,
    // M-cycles the APU has still to pass, in which it has nothing to do but run its channels:
    // anything else that reaches it must `flush_apu` first.
    apu_behind: u32,
    pub link: Option<Box<Link>>,
    // A Game Boy Printer on the serial port, which answers while no link is.
    pub(crate) printer: Option<Box<Printer>>,
    // The printer's byte for the transfer this Game Boy clocks.
    pub(crate) printer_reply: Option<u8>,
    pub(crate) infrared: Infrared,
    // A Super Game Boy's side of P1, when the game runs on one.
    pub(crate) sgb: Option<Box<Sgb>>,
    // The frames a Game Boy still hides its picture for after its boot, run or skipped: what the
    // boot left in VRAM (the logo) is not shown until the game first turns the LCD off, or these
    // pass.
    pub(crate) hidden_frames: u16,
}

crate::state::snapshot!(Dma {
    source: u16,
    index: u8,
    value: u8,
    setup: bool,
    locked: bool,
    moved: bool
});
crate::state::snapshot!(Hdma {
    source: u16,
    destination: u16,
    blocks: u8,
    hblank: bool,
    due: bool,
    in_hblank: bool,
    general: bool,
});
// A state is never taken while a boot ROM is mapped; the cartridge is saved on its own.
crate::state::snapshot!(Machine {
    ppu: Ppu,
    apu: Apu,
    timer: Timer,
    wram: Vec<u8>,
    wram_bank: u8,
    vram_bank: u8,
    speed_armed: bool,
    double_speed: bool,
    counter_restart_in: u8,
    object_priority: u8,
    scratch: [u8; 4],
    hdma: Hdma,
    ppu_write: Option<(u16, u8)>,
    stat_write: Option<u8>,
    halted: bool,
    halting: bool,
    early_read: Option<u16>,
    early_value: u8,
    halt_sample: u8,
    fetch_sample: u8,
    late_interrupts: u8,
    acknowledged: u8,
    unusable: [u8; 0x60],
    hram: [u8; 0x7F],
    io: [u8; 0x80],
    ie: u8,
    interrupt_flags: u8,
    joypad_select: u8,
    serial_data: u8,
    serial_control: u8,
    serial_bits: u8,
    serial_half: bool,
    dma: Option<Dma>,
    dma_held: bool,
    dma_byte: Option<(usize, u8)>,
    dots: u64,
    infrared: Infrared,
    sgb: Option<Box<Sgb>>,
    printer: Option<Box<Printer>>,
    printer_reply: Option<u8>,
    hidden_frames: u16,
} skip { model, mbc, boot_rom, boot_mapped, buttons, #[cfg(test)] serial_out, quiet, caught_up_at, quiet_from, hblank_for, hblank_from, hblank_watched, spare, rise, risen, counters_ahead, ppu_after, ticked_ahead, landing, #[cfg(any(debug_assertions, test))] foreseen, halt_lags, landed, held, seen, eager, reach, bounded, rom, pages, apu_behind, link });

// The frames, three seconds, that a Game Boy started without its boot ROM hides the logo left in
// VRAM for, unless the game turns the LCD off sooner: a game that draws over it with the LCD on
// (an MMM01's menu) would show it torn.
pub(crate) const HIDDEN_FROM_START: u16 = 180;

// Work RAM is random at power-on. These are the two pages gambatte's oamdma runs read unwritten
// on one DMG: $FF in $DE00's, $00 in $DF00's.
fn power_on_wram(cgb: bool) -> Vec<u8> {
    let mut wram = vec![0; if cgb { 0x8000 } else { 0x2000 }];
    if !cgb {
        wram[0x1E00..0x1F00].fill(0xFF);
    }
    wram
}

fn unusable_index(addr: u16) -> usize {
    (addr as usize & !0x18) - 0xFEA0
}

// What an M-cycle's interrupt requests go by, as its first dot finds it.
struct Requests {
    counter: u8,
    acknowledged: u8,
    last_fetch_sample: u8,
}

impl Machine {
    /// Power-on state, with `boot_rom` mapped over the cartridge from $0000 for its length, less
    /// the header a CGB's leaves showing at $0100-$01FF, until it writes $FF50.
    pub fn new(model: Chip, mbc: Option<Mbc>, boot_rom: Option<&[u8]>) -> Self {
        let cgb = model == Chip::Cgb;
        let mut machine = Self {
            model,
            mbc,
            boot_mapped: boot_rom.is_some(),
            boot_rom: boot_rom.map(Box::from),
            ppu: Ppu::new(cgb),
            apu: Apu::new(cgb),
            timer: Timer::new(0),
            wram: power_on_wram(cgb),
            wram_bank: 1,
            vram_bank: 0,
            speed_armed: false,
            double_speed: false,
            counter_restart_in: 0,
            object_priority: 0,
            scratch: [0; 4],
            hdma: Hdma::default(),
            ppu_write: None,
            stat_write: None,
            halted: false,
            halting: false,
            early_read: None,
            early_value: 0,
            halt_sample: 0,
            fetch_sample: 0,
            late_interrupts: 0,
            acknowledged: 0,
            unusable: [0; 0x60],
            hram: [0; 0x7F],
            io: [0xFF; 0x80],
            ie: 0,
            interrupt_flags: 0,
            joypad_select: 0,
            buttons: Buttons::default(),
            serial_data: 0,
            serial_control: 0,
            serial_bits: 0,
            serial_half: false,
            #[cfg(test)]
            serial_out: Vec::new(),
            dma: None,
            dma_held: false,
            dma_byte: None,
            dots: 0,
            quiet: 0,
            caught_up_at: 0,
            quiet_from: 0,
            hblank_for: 0,
            hblank_watched: false,
            spare: 0,
            rise: None,
            risen: None,
            counters_ahead: 0,
            ppu_after: (0, None),
            ticked_ahead: None,
            landing: None,
            #[cfg(any(debug_assertions, test))]
            foreseen: Vec::new(),
            hblank_from: 0,
            held: [None; 2],
            halt_lags: false,
            landed: None,
            seen: Default::default(),
            eager: cfg!(test),
            bounded: false,
            rom: [].into(),
            pages: [UNMAPPED; 16],
            reach: 0,
            apu_behind: 0,
            link: None,
            printer: None,
            printer_reply: None,
            infrared: Infrared::default(),
            sgb: None,
            hidden_frames: 0,
        };
        machine.map_pages();
        machine
    }

    /// The state the boot ROM hands over in (Pan Docs, "Power Up Sequence").
    pub fn post_boot(model: Chip, mbc: Option<Mbc>) -> Self {
        let color = mbc.as_ref().map(|mbc| mbc.cartridge().color());
        let monochrome = color == Some(ColorSupport::Monochrome);
        let mut ppu = Ppu::post_boot(model == Chip::Cgb);
        // What a CGB's boot ROM leaves: the logo's tiles without their map, BCPS and OCPS where
        // its last palette writes left them and, for a cartridge without CGB support, its
        // palettes and P1 (Pan Docs, "Power-Up Sequence"; mooneye misc/boot_hwio-C).
        let compatible = model == Chip::Cgb && monochrome;
        if let Some(mbc) = &mbc {
            let logo = &mbc.cartridge().rom()[0x104..0x134];
            match model {
                Chip::Dmg => ppu.draw_boot_logo(logo),
                Chip::Cgb => ppu.unpack_boot_logo(logo),
            }
        }
        if compatible {
            let cartridge = mbc.as_ref().expect("a monochrome cartridge").cartridge();
            ppu.load_compatibility_palettes(&compatibility::palettes_of(cartridge));
        } else if model == Chip::Cgb {
            ppu.write_palette(0xFF68, 0x80);
            ppu.write_palette(0xFF6A, 0x81);
        }
        ppu.compatible = compatible;
        let mut machine = Self {
            ppu,
            joypad_select: if compatible { 0x30 } else { 0 },
            apu: Apu::post_boot(model == Chip::Cgb, compatible),
            timer: Timer::new(match model {
                Chip::Dmg => POST_BOOT_DIV_COUNTER,
                Chip::Cgb if monochrome => POST_BOOT_DIV_COUNTER_CGB_COMPATIBLE,
                Chip::Cgb => POST_BOOT_DIV_COUNTER_CGB,
            }),
            interrupt_flags: 0x01,
            ..Self::new(model, mbc, None)
        };
        machine.map_pages();
        machine
    }

    fn cgb(&self) -> bool {
        self.model == Chip::Cgb
    }

    /// Colours a Game Boy game on a Color with `palettes` from now on, as if the boot ROM had
    /// picked them; false, changing nothing, for any other game or while the boot ROM runs.
    pub fn recolour_compatibility(&mut self, palettes: &CompatibilityPalettes) -> bool {
        if !self.ppu.compatible || self.boot_mapped {
            return false;
        }
        self.settle();
        // What the line has drawn so far keeps the colours it was drawn in.
        self.ppu.settle_drawing();
        // BCPS and OCPS stay where the boot ROM left them.
        let indexes = [0xFF68, 0xFF6A].map(|addr| (addr, self.ppu.read_palette(addr)));
        self.ppu.load_compatibility_palettes(palettes);
        for (addr, index) in indexes {
            self.ppu.write_palette(addr, index);
        }
        true
    }

    /// Puts a cartridge in.
    pub fn insert(&mut self, mbc: Mbc) {
        self.settle();
        self.mbc = Some(mbc);
        self.map_pages();
    }

    /// Reads ROM from `rom` from now on, or from the cartridge's own ROM again.
    pub(crate) fn patch_rom(&mut self, rom: Option<Arc<[u8]>>) {
        self.settle();
        if let Some(mbc) = &mut self.mbc {
            mbc.patch_rom(rom);
        }
        self.map_pages();
    }

    /// Writes RAM as a GameShark code does, between frames.
    pub(crate) fn poke(&mut self, bank: Bank, addr: u16, value: u8) {
        match (addr, bank) {
            (0xA000..=0xBFFF, _) => {
                let bank = match bank {
                    Bank::Cartridge(bank) => bank as usize,
                    Bank::Work(_) => 0,
                };
                if let Some(mbc) = &mut self.mbc {
                    mbc.poke_ram(bank, addr, value);
                }
            }
            (0xD000..=0xDFFF, Bank::Work(bank)) if self.cgb() => {
                // As SVBK picks one: three bits, 0 being bank 1.
                let bank = (bank as usize & 7).max(1);
                self.wram[bank * 0x1000 + (addr as usize & 0x0FFF)] = value;
            }
            (0xC000..=0xDFFF, _) => {
                let offset = self.wram_offset(addr);
                self.wram[offset] = value;
            }
            (0xFF80..=0xFFFE, _) => self.hram[addr as usize - 0xFF80] = value,
            _ => {}
        }
    }

    fn map_pages(&mut self) {
        self.pages = [UNMAPPED; 16];
        // Bank switches come here: the ROM is shared again only when it is another.
        match self.mbc.as_ref().filter(|_| !self.boot_mapped) {
            Some(mbc) if !std::sync::Arc::ptr_eq(&self.rom, mbc.rom()) => {
                self.rom = mbc.rom().clone();
            }
            None if !self.rom.is_empty() => self.rom = [].into(),
            _ => {}
        }
        if let Some(mbc) = self.mbc.as_ref().filter(|_| !self.boot_mapped) {
            for page in 0..8 {
                let start = mbc.mapped_rom()[page >> 2] + (page & 3) * 0x1000;
                if start + 0x1000 <= self.rom.len() {
                    self.pages[page] = start as u32;
                }
            }
        }
        // Work RAM's first bank, the one SVBK picks, and the first again in the echo.
        let banked = self.wram_bank as u32 * 0x1000;
        (self.pages[0xC], self.pages[0xD]) = (WORK_RAM, WORK_RAM | banked);
        self.pages[0xE] = WORK_RAM;
        // OAM DMA stands before every page: the quiet cycles of one reach high RAM alone.
        if self.dma.is_some() {
            self.pages = [UNMAPPED; 16];
        }
    }

    // Whether nothing stands between the CPU and `addr` now, of what `plain` answers for.
    #[inline(always)]
    fn plain_now(&self, addr: u16) -> bool {
        plain(addr) && (self.dma.is_none() || addr >= 0xFF80)
    }

    // The plain memory behind a page's entry at `addr`, for a read.
    #[inline(always)]
    fn page_byte(&self, page: u32, addr: u16) -> u8 {
        let at = (page & !WORK_RAM) as usize + (addr as usize & 0x0FFF);
        if page & WORK_RAM == 0 {
            self.rom[at]
        } else {
            self.wram[at]
        }
    }

    /// Whether a loaded state's banks and indices stay within the memory they pick from.
    pub(crate) fn sane(&self) -> bool {
        (self.wram_bank as usize + 1) * 0x1000 <= self.wram.len()
            && (self.vram_bank as usize + 1) * 0x2000 <= self.ppu.vram().len()
            && self
                .dma_byte
                .is_none_or(|(index, _)| index < self.ppu.oam.len())
            && self.ppu.sane()
            && self.apu.sane()
            && self.sgb.as_ref().is_none_or(|sgb| sgb.sane())
            && self.printer.as_ref().is_none_or(|printer| printer.sane())
    }

    // An access to OAM's page meets the DMG's OAM corruption bug while the PPU scans.
    fn oam_bug(&mut self, addr: u16, access: OamAccess) {
        if region(addr) == Region::Oam {
            self.ppu.corrupt_oam(access);
        }
    }

    // Whether the CGB's own registers answer: not in compatibility (Pan Docs: they "read $FF
    // in Non-CGB Mode"), once the boot ROM that chose it has written its palettes and gone.
    fn cgb_registers(&self) -> bool {
        self.cgb() && (self.boot_mapped || !self.ppu.compatible)
    }

    // What falls on the infrared receiver: whether it is on, at FF56 or a HuC cartridge's
    // port, and whether this side's own LEDs shine.
    fn ir_input(&self) -> Input {
        let rp = if self.cgb_registers() { self.infrared.rp } else { 0 };
        let mbc = self.mbc.as_ref();
        Input {
            on: rp & 0xC0 == 0xC0 || mbc.is_some_and(Mbc::ir_selected),
            own: rp & 1 != 0 || mbc.is_some_and(Mbc::ir_led),
        }
    }

    fn ir_sees(&self) -> bool {
        self.infrared.sees(self.now(), self.ir_input())
    }

    // Makes a change to what the infrared receiver is given or the LEDs send, at the write's
    // cycle: the light this side sends goes out, and a receiver turned on stops the run where
    // the other side's light is known to.
    fn ir_change(&mut self, change: impl FnOnce(&mut Self)) {
        self.settle();
        let now = self.now();
        let before = self.ir_input();
        self.infrared.advance(now, before);
        change(self);
        let after = self.ir_input();
        if after.own != before.own && self.infrared.linked {
            self.infrared.outgoing.push((now, after.own));
        }
        if let Some(limit) = self.infrared.limit.filter(|_| after.on && self.bounded) {
            self.reach = self.reach.min(limit);
        }
    }

    /// Whether the infrared receiver is on and the run has come to where the other side's
    /// light is known to.
    pub fn ir_stalled(&self) -> bool {
        self.infrared
            .limit
            .is_some_and(|limit| self.now() >= limit && self.ir_input().on)
    }

    /// Where a run may go while the infrared receiver is on, if that bounds it.
    pub fn ir_limit(&self) -> Option<u64> {
        self.infrared.limit.filter(|_| self.ir_input().on)
    }

    /// Whether the receiver is on, and whether this side sends light.
    pub fn ir_state(&self) -> (bool, bool) {
        let input = self.ir_input();
        (input.on, input.own)
    }

    /// Brings the receiver up to now, before what it is given changes from outside.
    pub fn ir_settle(&mut self) {
        let (now, input) = (self.now(), self.ir_input());
        self.infrared.advance(now, input);
    }

    fn boot_covers(&self, addr: u16) -> bool {
        self.boot_mapped
            && (addr as usize) < self.boot_rom.as_ref().map_or(0, |rom| rom.len())
            && !(0x100..0x200).contains(&addr)
    }

    fn vram_offset(&self, addr: u16) -> usize {
        self.vram_bank as usize * 0x2000 + (addr as usize & 0x1FFF)
    }

    // C000-CFFF is always bank 0; D000-DFFF and its echo show the bank SVBK picks.
    fn wram_offset(&self, addr: u16) -> usize {
        let offset = addr as usize & 0x1FFF;
        if offset < 0x1000 {
            offset
        } else {
            self.wram_bank as usize * 0x1000 + (offset & 0x0FFF)
        }
    }

    pub fn booting(&self) -> bool {
        self.boot_mapped
    }

    fn joypad_lines(&self) -> u8 {
        // With several joypads, a Super Game Boy shows which is selected, and only the first
        // has buttons held.
        if let Some(id) = self.sgb.as_ref().and_then(|sgb| sgb.joypad_id()) {
            if self.joypad_select == 0x30 {
                return id;
            }
            if id != 0x0F {
                return 0x0F;
            }
        }
        let b = self.buttons;
        let mut lines = 0x0F;
        if self.joypad_select & 0x10 == 0 {
            lines &=
                !((b.right as u8) | (b.left as u8) << 1 | (b.up as u8) << 2 | (b.down as u8) << 3);
        }
        if self.joypad_select & 0x20 == 0 {
            lines &=
                !((b.a as u8) | (b.b as u8) << 1 | (b.select as u8) << 2 | (b.start as u8) << 3);
        }
        lines
    }

    fn update_joypad(&mut self, change: impl FnOnce(&mut Self)) {
        self.settle();
        let before = self.joypad_lines();
        change(self);
        if before & !self.joypad_lines() != 0 {
            self.interrupt_flags |= INT_JOYPAD;
        }
    }

    fn select_joypad(&mut self, value: u8) {
        self.joypad_select = value & 0x30;
        if let Some(sgb) = &mut self.sgb {
            sgb.write_lines(value);
        }
    }

    pub fn set_buttons(&mut self, buttons: Buttons) {
        self.update_joypad(|m| m.buttons = buttons);
        // A press comes between M-cycles: a halted CGB wakes by the sample of the cycle before.
        self.fetch_sample |= self.interrupt_flags & INT_JOYPAD;
    }

    /// Buttons already held when the machine starts raise no interrupt.
    pub fn hold_buttons(&mut self, buttons: Buttons) {
        self.buttons = buttons;
    }

    fn ppu_blocks(&self, addr: u16) -> bool {
        match region(addr) {
            Region::Video => !self.ppu.vram_accessible(),
            Region::Oam => !self.ppu.oam_accessible(),
            _ => false,
        }
    }

    // The bus an address is on. A DMG's work RAM shares the cartridge's.
    fn bus(&self, addr: u16) -> Region {
        match region(addr) {
            Region::Work if !self.cgb() => Region::External,
            bus => bus,
        }
    }

    // The bus DMA reads from. From $E000 up it is the cartridge's: a DMG finds the echo of work
    // RAM on it, a CGB nothing.
    fn dma_bus(&self, dma: &Dma) -> Region {
        if dma.source >= 0xE000 {
            Region::External
        } else {
            self.bus(dma.source)
        }
    }

    // While DMA drives the cartridge's bus, a CGB's work RAM takes address bit 12 from it: the
    // CPU reaches the half that DMA's own address points at.
    fn dma_steered(&self, addr: u16) -> u16 {
        match self.dma.as_ref().filter(|dma| dma.active()) {
            Some(dma)
                if self.cgb()
                    && region(addr) == Region::Work
                    && self.dma_bus(dma) == Region::External =>
            {
                let source = dma.source + dma.index.saturating_sub(1) as u16;
                0xC000 | addr & 0x0FFF | source & 0x1000
            }
            _ => addr,
        }
    }

    /// What DMA leaves the CPU seeing at `addr`, if the transfer holds that bus.
    fn dma_conflict(&self, addr: u16) -> Option<u8> {
        let dma = self.dma.as_ref().filter(|dma| dma.active())?;
        match region(addr) {
            Region::Oam => Some(0xFF),
            Region::Internal => None,
            _ if self.bus(addr) == self.dma_bus(dma) => Some(dma.value),
            _ => None,
        }
    }

    // A CPU access on the bus DMA is reading changes the byte that reached OAM in that M-cycle.
    // A write replaces it, or on a DMG reading work RAM is ANDed into it. A CGB keeps the byte
    // on work RAM's bus and zeroes it on VRAM's, for a read as well.
    fn disturb_dma(&mut self, addr: u16, written: Option<u8>) {
        if region(addr) == Region::Oam || self.dma_conflict(addr).is_none() {
            return;
        }
        let Some(dma) = self.dma.as_ref().filter(|dma| dma.moved) else {
            return;
        };
        let byte = match (self.dma_bus(dma), written, self.cgb()) {
            (Region::Video, _, true) => 0x00,
            (Region::Work, _, true) | (_, None, _) => return,
            (_, Some(data), false) if dma.source >= 0xC000 => dma.value & data,
            (_, Some(data), _) => data,
        };
        self.dma_byte = Some((dma.index as usize - 1, byte));
    }

    /// Every change to the timer goes through here, so the APU sees each DIV edge, but for a
    /// cycle `Timer::tick_quietly` takes, in which none falls.
    fn update_timer(&mut self, change: impl FnOnce(&mut Timer) -> bool) -> bool {
        let before = self.timer.apu_clock(self.double_speed);
        let raised = change(&mut self.timer);
        if before && !self.timer.apu_clock(self.double_speed) {
            let double_speed = self.double_speed;
            self.apu().clock_frame_sequencer(double_speed);
        }
        raised
    }

    // Advances the timer an M-cycle; the interrupt it raises in it.
    fn tick_timer(&mut self) -> u8 {
        self.start_apu_cycle();
        let restart = self.counter_restart_in == 1;
        self.counter_restart_in = self.counter_restart_in.saturating_sub(1);
        let change = if restart { Timer::restart } else { Timer::tick };
        if self.update_timer(change) {
            INT_TIMER
        } else {
            0
        }
    }

    fn fast_serial(&self) -> bool {
        self.cgb_registers() && self.serial_control & 2 != 0
    }

    fn serial_clock(&self) -> bool {
        self.timer.serial_clock(self.fast_serial())
    }

    // The serial clock's last stage flips as the counter's bit falls and shifts a bit out as it
    // falls itself, while a transfer on the internal clock is on. `before` is the counter's bit
    // ahead of a change to the counter.
    fn clock_serial(&mut self, before: bool) -> u8 {
        if !before || self.serial_clock() {
            return 0;
        }
        self.serial_half = !self.serial_half;
        if self.serial_half || self.serial_bits == 0 || self.serial_control & 0x81 != 0x81 {
            return 0;
        }
        self.serial_data = self.serial_data << 1 | 1;
        self.serial_bits -= 1;
        if self.serial_bits > 0 {
            return 0;
        }
        if let Some(link) = &mut self.link {
            let Some(reply) = link.reply.take() else {
                link.stalled = true;
                return 0;
            };
            self.serial_data = reply;
        } else if let Some(reply) = self.printer_reply.take() {
            self.serial_data = reply;
        }
        self.serial_control &= 0x7F;
        INT_SERIAL
    }

    // A write to the timer, which raises its interrupt at once if it overflows TIMA.
    fn write_timer(&mut self, addr: u16, value: u8) {
        let clock = self.serial_clock();
        if self.update_timer(|timer| timer.write(addr, value)) {
            self.interrupt_flags |= INT_TIMER;
        }
        self.interrupt_flags |= self.clock_serial(clock);
    }

    fn reset_div(&mut self) {
        self.write_timer(0xFF04, 0);
    }

    // A CGB at normal speed, whose register writes land late.
    fn slow_cgb(&self) -> bool {
        self.cgb() && !self.double_speed
    }

    // Leaving double speed, the PPU stands still for three dots.
    fn switch_speed(&mut self) {
        if self.double_speed {
            self.ppu.hold(SPEED_RETURN_HELD_DOTS);
        }
        self.set_double_speed(!self.double_speed);
        if self.double_speed {
            self.apu().enter_double_speed();
        } else {
            self.apu().leave_double_speed();
        }
    }

    fn set_double_speed(&mut self, double_speed: bool) {
        self.flush_apu();
        self.double_speed = double_speed;
        self.ppu.set_double_speed(double_speed);
    }

    // An M-cycle's dots as a shift: four of them, or two in double speed.
    #[inline(always)]
    /// Passes the APU the M-cycles it has still to run.
    pub fn flush_apu(&mut self) {
        if self.apu_behind > 0 {
            let cycles = std::mem::take(&mut self.apu_behind);
            self.apu.pass(self.dots_per_cycle() as u32, cycles);
        }
    }

    fn apu(&mut self) -> &mut Apu {
        self.flush_apu();
        &mut self.apu
    }

    // The APU's part of an M-cycle's start, which in most cycles is nothing.
    fn start_apu_cycle(&mut self) {
        if !self.apu.settled() {
            let dots = self.dots_per_cycle() as u32;
            self.apu().start_cycle(dots);
        }
    }

    // Runs the APU `cycles` M-cycles in which it has nothing else to do, then or later. Checking
    // builds run it at once, to compare it with each cycle taken alone.
    fn run_apu(&mut self, cycles: u32) {
        if cfg!(any(debug_assertions, test)) {
            self.apu.pass(self.dots_per_cycle() as u32, cycles);
        } else {
            self.apu_behind += cycles;
        }
    }

    fn cycle_shift(&self) -> u32 {
        if self.double_speed { 1 } else { 2 }
    }

    fn dots_per_cycle(&self) -> u16 {
        if self.double_speed {
            DOTS_PER_CYCLE / 2
        } else {
            DOTS_PER_CYCLE
        }
    }

    // What runs at normal speed whatever the CPU's: the PPU and the APU. `counter` is what the
    // system counter raises in this M-cycle. Within a dot the PPU's interrupts come first.
    fn tick_display_and_sound(&mut self, counter: u8) {
        #[cfg(any(debug_assertions, test))]
        assert!(self.landing.is_none(), "a write landing in a cycle that is not quiet");
        let dots = self.dots_per_cycle();
        self.dots += dots as u64;
        if self.apu.settled() {
            self.run_apu(1);
        } else {
            self.apu().tick(dots as u32);
        }
        let undisturbed = self.ppu_write.is_none()
            && self.stat_write.is_none()
            && self.dma_byte.is_none()
            && self.early_read.is_none();
        // What the dots below do with nothing pending must be ruled out by `idle_for`.
        if undisturbed && self.ppu.idle_for(dots, self.dma_held) {
            self.ppu.pass_idle_dots(dots);
            return self.take_cycle_requests(counter, 0);
        }
        if undisturbed && let Some(rise) = self.ppu.pass_end_under_source(dots, self.dma_held) {
            return self.take_cycle_requests(counter, rise);
        }
        #[cfg(any(debug_assertions, test))]
        let plain_scroll = self.scroll_lands_plainly().then(|| self.ppu.in_hblank());
        let write = self.ppu_write.take();
        // The dot of this cycle on which the PPU takes what it takes every fourth dot.
        let line_dot = self.ppu.line_dot();
        let clock_dot = (1..=dots)
            .find(|dot| (line_dot + dot).is_multiple_of(LINE_CLOCK_DOTS))
            .unwrap_or(dots);
        // A CGB at normal speed takes the objects' size on that dot, though its scan sees them
        // grow at once.
        let late_size = match write {
            Some((0xFF40, value)) if self.slow_cgb() => (self.ppu.read(0xFF40) ^ value) & 0x04,
            _ => 0,
        };
        // On the same CGB the window's enable bit, when set, lands on it too.
        let late_window = match write {
            Some((0xFF40, value)) if self.slow_cgb() => !self.ppu.read(0xFF40) & value & 0x20,
            _ => 0,
        };
        let late_bits = match write {
            Some((addr, value)) if self.slow_cgb() => {
                let late = match addr {
                    0xFF40 => LATE_LCDC_BITS,
                    0xFF42 => 0xFF,
                    0xFF43 => LATE_SCX_BITS,
                    _ => 0,
                };
                (self.ppu.read(addr) ^ value) & late
            }
            _ => 0,
        };
        // A tile data read on the dot the tile data select changes on is caught by the change.
        let tile_select_dot = match write {
            Some((0xFF40, _)) if late_bits & 0x10 != 0 => LATE_DOT,
            _ => 0,
        };
        // A CGB takes a palette a dot behind a DMG.
        let write_dot = match write {
            Some((0xFF47..=0xFF49, _)) if self.cgb() => 2,
            _ => 1,
        };
        let stat_write = self.stat_write.take();
        let stat_dot = if self.slow_cgb() { 1 } else { dots };
        let cycle = self.begin_requests(counter);
        for dot in 1..=dots {
            self.ppu.change_tile_select(dot == tile_select_dot);
            let mut raised = match stat_write {
                Some(value) if dot == stat_dot => self.ppu.tick_writing_stat(value),
                _ => self.ppu.tick(1),
            };
            if dot == 1 {
                self.ppu.hold_oam(self.dma_held);
                if let Some((index, value)) = self.dma_byte.take() {
                    self.ppu.oam[index] = value;
                    self.ppu.oam_changed();
                }
            }
            if let (true, Some((addr, value))) = (dot == write_dot, write) {
                raised |= self
                    .ppu
                    .write(addr, (value & !late_window) ^ late_bits ^ late_size);
                self.ppu.hold_tall_scan(late_size & value != 0);
            }
            if let (true, Some((addr, _))) = (dot == LATE_DOT && late_bits != 0, write) {
                raised |= self.ppu.write(addr, self.ppu.read(addr) ^ late_bits);
            }
            if dot == clock_dot {
                self.ppu.hold_tall_scan(false);
                if late_window | late_size != 0 {
                    let lcdc = (self.ppu.read(0xFF40) | late_window) ^ late_size;
                    raised |= self.ppu.write(0xFF40, lcdc);
                }
            }
            if let (Some(addr), true) = (self.early_read, dot + 1 == dots) {
                self.early_value = self.ppu.read(addr);
                self.early_read = None;
            }
            #[cfg(any(debug_assertions, test))]
            assert!(
                plain_scroll.is_none() || raised == 0,
                "a scroll write raised"
            );
            self.take_requests(dot, dots, raised, &cycle);
        }
        #[cfg(any(debug_assertions, test))]
        if let (Some(in_hblank), Some((addr, value))) = (plain_scroll, write) {
            let landed = self.ppu.read(addr) == value && self.ppu.in_hblank() == in_hblank;
            assert!(landed, "a scroll write between lines is not plain");
        }
    }

    // A cycle's interrupt requests with STAT's on its dot `rise`, from 1, if on any.
    fn take_cycle_requests(&mut self, counter: u8, rise: u16) {
        let dots = self.dots_per_cycle();
        let cycle = self.begin_requests(counter);
        for dot in 1..=dots {
            let raised = if dot == rise { INT_STAT } else { 0 };
            self.take_requests(dot, dots, raised, &cycle);
        }
    }

    // A dot's part in the cycle's interrupt requests: what the PPU `raised` on it, then the
    // acknowledge, the halted CPU's sample, the counter's requests and the running CPU's sample.
    fn take_requests(&mut self, dot: u16, dots: u16, raised: u8, cycle: &Requests) {
        if dot == dots {
            self.late_interrupts = raised & !self.interrupt_flags;
        }
        self.interrupt_flags |= raised;
        if dot == 1 && !self.double_speed {
            self.interrupt_flags &= !cycle.acknowledged;
        }
        if dot == HALT_SAMPLE_DOT {
            // A halted CGB goes by the running CPU's sample of the cycle before.
            self.halt_sample = if self.cgb() {
                cycle.last_fetch_sample
            } else {
                self.interrupt_flags
            };
        }
        if dot == COUNTER_DOT.min(dots) {
            // On a CGB the acknowledge takes this cycle's timer and serial requests with it.
            let lost = if self.cgb() { cycle.acknowledged } else { 0 };
            self.interrupt_flags |= cycle.counter & !lost;
        }
        if dot == FETCH_SAMPLE_DOT.min(dots) {
            // In double speed the PPU's request of this very dot comes too late for it.
            let late = if self.double_speed {
                self.late_interrupts
            } else {
                0
            };
            self.fetch_sample = self.interrupt_flags & !late;
        }
    }

    // The acknowledge of a dispatch that has just ended lands a quarter into the cycle: behind
    // the first dot at normal speed, ahead of it in double speed.
    fn begin_requests(&mut self, counter: u8) -> Requests {
        let acknowledged = std::mem::take(&mut self.acknowledged);
        if self.double_speed {
            self.interrupt_flags &= !acknowledged;
        }
        Requests {
            counter,
            acknowledged,
            last_fetch_sample: self.fetch_sample,
        }
    }

    // Whether each quiet cycle is taken the long way and compared.
    #[inline(always)]
    fn checked_eagerly(&self) -> bool {
        cfg!(any(debug_assertions, test)) && self.eager
    }

    // Takes a quiet M-cycle already counted on, if one is left.
    #[inline(always)]
    fn pass_counted(&mut self) -> bool {
        if self.checked_eagerly() || self.quiet == 0 {
            return false;
        }
        self.quiet -= 1;
        true
    }

    // Takes a quiet cycle for a write to VRAM if the PPU, behind, reads none of it up to the
    // cycle's end and finds it open there.
    #[inline(always)]
    fn pass_open_to_vram(&mut self) -> bool {
        if self.quiet == 0 || self.checked_eagerly() || self.dma.is_some() {
            return false;
        }
        let behind = (self.caught_up_at - self.quiet + 1) << self.cycle_shift();
        if behind > self.ppu.vram_open_dots() {
            return false;
        }
        self.quiet -= 1;
        #[cfg(any(debug_assertions, test))]
        {
            self.catch_up();
            assert!(self.ppu.vram_writable() && !self.ppu.drawing(), "VRAM closed to a write");
        }
        true
    }

    /// Dots since power-on: `dots` is as far as the three have caught up.
    #[inline(always)]
    pub fn now(&self) -> u64 {
        self.dots + (self.caught_up_at - self.quiet) as u64 * self.dots_per_cycle() as u64
    }

    // `load` at an address `plain` answers for, the commonest first.
    #[inline(always)]
    fn load_plain(&self, addr: u16) -> u8 {
        match (addr, &self.mbc) {
            (0x0000..=0x7FFF, Some(mbc)) if !self.boot_mapped => mbc.read_rom(addr),
            (0xC000..=0xCFFF, _) => self.wram[addr as usize & 0x0FFF],
            (0xFF80..=0xFFFE, _) => self.hram[addr as usize - 0xFF80],
            _ => self.load(addr),
        }
    }

    #[inline(always)]
    fn store_plain(&mut self, addr: u16, value: u8) {
        match addr {
            0xC000..=0xCFFF => self.wram[addr as usize & 0x0FFF] = value,
            0xFF80..=0xFFFE => self.hram[addr as usize - 0xFF80] = value,
            _ => self.store(addr, value),
        }
    }

    #[inline(always)]
    fn read_as(&mut self, addr: u16, access: OamAccess) -> u8 {
        // No DMA runs in a quiet cycle.
        let page = self.pages[(addr >> 12) as usize];
        if page != UNMAPPED && self.pass_counted() {
            #[cfg(any(debug_assertions, test))]
            assert!(
                self.page_byte(page, addr) == self.load(addr),
                "a stale page"
            );
            return self.page_byte(page, addr);
        }
        if self.plain_now(addr) && self.pass_counted() {
            return self.load_plain(addr);
        }
        self.read_past(addr, access)
    }

    fn read_past(&mut self, addr: u16, access: OamAccess) -> u8 {
        if !matches!(addr, 0xFF41 | 0xFF44) {
            return self.read_now(addr, access);
        }
        // STAT or LY, which a loop waiting on the PPU reads over and over: a read in a quiet
        // cycle answers for the cycles after it through which the PPU would say the same, and
        // those reads leave the PPU behind.
        let register = usize::from(addr == 0xFF44);
        let foreseen = self.seen[register]
            .get()
            .filter(|&(_, over)| self.quiet > over);
        if let Some((value, _)) = foreseen
            && !cfg!(any(debug_assertions, test))
        {
            self.quiet -= 1;
            if self.double_speed {
                self.early_value = value;
            }
            return value;
        }
        // In a quiet cycle the PPU can answer for the read's dot from where it stands, on the
        // dots a line's count alone decides.
        let held = if self.quiet > 0 {
            self.read_held_ahead(addr, self.quiet)
        } else {
            None
        };
        let ahead = held.map(|held| held.0);
        if let Some(value) = ahead
            && !cfg!(any(debug_assertions, test))
        {
            self.seen[register].set(held);
            self.quiet -= 1;
            if self.double_speed {
                self.early_value = value;
            }
            return value;
        }
        #[cfg(any(debug_assertions, test))]
        let kept = self.held[register].filter(|&(_, over)| self.quiet > over);
        let value = self.read_now(addr, access);
        #[cfg(any(debug_assertions, test))]
        {
            assert!(
                foreseen.is_none_or(|seen| seen.0 == value)
                    && ahead.is_none_or(|seen| seen == value)
                    && kept.is_none_or(|seen| seen.0 == value),
                "the PPU read otherwise"
            );
            if held.is_some() && self.quiet_from > 0 {
                self.held[register] = held;
            }
        }
        self.seen[register].set(None);
        if self.quiet_from > 0 && self.caught_up_at == self.quiet {
            let cycles = self.ppu.read_holds_for(addr) >> self.cycle_shift();
            let over = self.quiet.saturating_sub(cycles.saturating_sub(1));
            self.seen[register].set((cycles > 1).then_some((value, over)));
        }
        value
    }

    // What the PPU answers a read of STAT or LY with in the quiet cycle that `quiet` are left
    // before, from where it stands, and the count of quiet cycles left above which it still
    // reads so.
    fn read_held_ahead(&self, addr: u16, quiet: u32) -> Option<(u8, u32)> {
        let cycles = self.caught_up_at.checked_sub(quiet)? + 1;
        let dots = cycles * self.dots_per_cycle() as u32 - u32::from(self.double_speed);
        let (value, held) = self.ppu.read_held_ahead(addr, dots)?;
        Some((
            value,
            quiet.saturating_sub((held >> self.cycle_shift()) + 1),
        ))
    }

    fn read_now(&mut self, addr: u16, access: OamAccess) -> u8 {
        if self.double_speed && matches!(addr, 0xFF41 | 0xFF44) {
            // In a quiet cycle the PPU is read a dot short of the cycle's end all the same.
            if !self.checked_eagerly() && self.pass_quietly() {
                self.catch_up_to(1);
                self.early_value = self.ppu.read(addr);
                self.run_ppu(1, 0);
                return self.early_value;
            }
            self.settle();
            self.tick_after(|m| m.early_read = Some(addr));
            return self.early_value;
        }
        self.tick();
        // Nothing stands between the CPU and the cartridge or work RAM without a DMA.
        if self.dma.is_none() && plain(addr) {
            #[cfg(any(debug_assertions, test))]
            assert!(self.load(addr) == self.peek_now(addr));
            return self.load(addr);
        }
        // The joypad reads the same however far behind the rest is.
        if addr == 0xFF00 && self.dma.is_none() {
            return self.load(addr);
        }
        // The serial port and the timer read the same however far behind the PPU is.
        if matches!(addr, 0xFF01 | 0xFF02 | 0xFF04..=0xFF07) && self.dma.is_none() {
            self.catch_up_counters();
            if matches!(addr, 0xFF01 | 0xFF02) {
                self.take_link_byte();
            }
            return self.load(addr);
        }
        // The PPU's registers but STAT and LY read as last written however far behind it is.
        let held = matches!(addr, 0xFF40 | 0xFF42 | 0xFF43 | 0xFF45 | 0xFF47..=0xFF4B);
        if held && self.dma.is_none() && self.ppu_write.is_none() && self.landing.is_none() {
            let value = self.ppu.read(addr);
            #[cfg(any(debug_assertions, test))]
            {
                self.catch_up();
                assert!(self.ppu.read(addr) == value, "a register read otherwise");
            }
            return value;
        }
        if region(addr) == Region::Oam {
            self.settle();
        }
        self.catch_up();
        if matches!(addr, 0xFF10..=0xFF3F | 0xFF76 | 0xFF77) {
            self.flush_apu();
        }
        self.disturb_dma(addr, None);
        self.oam_bug(addr, access);
        self.peek_now(addr)
    }

    #[inline(always)]
    fn tick(&mut self) {
        if !self.pass_counted() {
            self.tick_past();
        }
    }

    fn tick_past(&mut self) {
        if !self.pass_quietly() {
            self.tick_after(|_| {});
        }
    }

    /// Brings the PPU, the APU and the timer up to the CPU, and ends the quiet cycles.
    pub fn settle(&mut self) {
        self.catch_up();
        // Not reached by the dots run, it lands as a cycle that is not quiet would have it.
        if let Some((left, made, addr, value)) = self.landing.take() {
            #[cfg(any(debug_assertions, test))]
            assert!(left == made, "a write left landing within a cycle");
            let _ = (left, made);
            self.ppu_write = Some((addr, value));
        }
        self.hblank_from = 0;
        self.land_samples();
        self.quiet = 0;
        self.caught_up_at = 0;
        self.quiet_from = 0;
        (self.rise, self.risen) = (None, None);
        (self.ppu_after, self.ticked_ahead) = (Default::default(), None);
        (self.seen, self.held) = (Default::default(), [None; 2]);
    }

    // Leaves the samples of IF and an acknowledge taken ahead as a cycle that is not quiet is
    // to find them.
    fn land_samples(&mut self) {
        if self.halt_lags && self.quiet_from - self.quiet > 1 {
            self.halt_sample = self.interrupt_flags;
        }
        self.halt_lags = false;
        if let Some((quiet, bit, halt, fetch)) = self.landed.take() {
            match quiet - self.quiet {
                0 => {
                    self.interrupt_flags |= bit;
                    self.acknowledged = bit;
                    (self.halt_sample, self.fetch_sample) = (halt, fetch);
                }
                // A halted CGB's sample is the running one's of the cycle before.
                1 if self.cgb() => self.halt_sample = fetch,
                _ => {}
            }
        }
    }

    // Runs the PPU over dots of quiet cycles, to `short` of where the rest stand: it requests
    // nothing in them but what was counted on, each on its dot.
    fn run_ppu(&mut self, dots: u32, short: u32) {
        #[cfg(any(debug_assertions, test))]
        if !self.foreseen.is_empty() {
            let end = self.dots - short as u64;
            for dot in end + 1 - dots as u64..=end {
                let foreseen = self.foreseen.first() == Some(&dot);
                if foreseen {
                    self.foreseen.remove(0);
                }
                let raised = self.ppu_run(1);
                assert!(
                    raised == if foreseen { INT_STAT } else { 0 },
                    "STAT's request comes on another dot than counted on"
                );
            }
            return;
        }
        let raised = self.ppu_run(dots);
        #[cfg(any(debug_assertions, test))]
        assert!(raised == 0, "an interrupt in a quiet cycle");
        let _ = (raised, short);
    }

    // Runs the PPU, landing a write on the dot it is to land on if the dots reach it.
    #[inline(always)]
    fn ppu_run(&mut self, dots: u32) -> u8 {
        match self.landing {
            None => self.ppu.run(dots),
            Some((left, ..)) if left > dots => {
                if let Some(landing) = self.landing.as_mut() {
                    landing.0 -= dots;
                }
                self.ppu.run(dots)
            }
            Some(_) => self.land(dots),
        }
    }

    #[inline(never)]
    fn land(&mut self, dots: u32) -> u8 {
        let Some((left, _, addr, value)) = self.landing.take() else {
            return self.ppu.run(dots);
        };
        // The dots up to it pass one at a time, as in a cycle that is not quiet, which keeps
        // them out of the line's drawn stretches.
        let mut raised = 0;
        for _ in 0..left {
            raised |= self.ppu.tick(1);
        }
        raised |= self.ppu.write(addr, value);
        raised | self.ppu.run(dots - left)
    }

    fn catch_up(&mut self) {
        self.catch_up_to(0);
    }

    // Catches up but for the last `short` of the PPU's dots, if it is behind.
    fn catch_up_to(&mut self, short: u32) {
        let cycles = self.caught_up_at - self.quiet;
        #[cfg(any(debug_assertions, test))]
        let passed = if self.hblank_watched {
            self.quiet_from - self.caught_up_at
        } else {
            0
        };
        self.caught_up_at = self.quiet;
        let ahead = std::mem::take(&mut self.counters_ahead);
        self.pass_counters(cycles - ahead);
        if cycles > 0 {
            let dots = self.dots_per_cycle() as u32;
            self.dots += (cycles * dots) as u64;
            self.pass_dma(cycles);
            #[cfg(any(debug_assertions, test))]
            {
                // HBlank DMA's HBlank is checked as each cycle ends.
                if self.hdma.hblank && self.hblank_watched && short == 0 {
                    assert!(self.landing.is_none(), "a write landing under HBlank DMA");
                    for cycle in 1..=cycles {
                        let raised = self.ppu.run(dots);
                        let still = (self.hblank_from..self.hblank_for).contains(&(passed + cycle));
                        assert!(raised == 0, "an interrupt in a quiet cycle");
                        assert!(still == self.ppu.in_hblank(), "an HBlank the cycles missed");
                    }
                    return;
                }
            }
            self.run_ppu(cycles * dots - short, short);
        }
    }

    // Catches the timer, the serial port and the APU up, leaving the PPU behind.
    fn catch_up_counters(&mut self) {
        let cycles = self.caught_up_at - self.quiet - self.counters_ahead;
        self.pass_counters(cycles);
        self.counters_ahead += cycles;
    }

    fn pass_counters(&mut self, cycles: u32) {
        if cycles == 0 {
            return;
        }
        #[cfg(any(debug_assertions, test))]
        let each = self.each_cycle_alone(cycles);
        let serial_falls = self.timer.serial_falls(self.fast_serial(), cycles);
        self.pass_serial(serial_falls);
        self.timer.pass_quietly(cycles);
        self.run_apu(cycles);
        #[cfg(any(debug_assertions, test))]
        {
            assert!(self.timer == each.0, "the timer's cycles together differ");
            assert!(
                (self.serial_half, self.serial_bits, self.serial_data) == each.1,
                "the serial clock's falls differ"
            );
            assert!(
                self.apu.same_as(&each.2),
                "the APU's cycles together differ"
            );
        }
    }

    // What the timer, the serial clock's last stage and the APU come to if each of `cycles`
    // quiet M-cycles is ticked alone, none of them clocking anything.
    #[cfg(any(debug_assertions, test))]
    fn each_cycle_alone(&self, cycles: u32) -> (Timer, (bool, u8, u8), Apu) {
        let mut timer = self.timer;
        let mut serial = (self.serial_half, self.serial_bits, self.serial_data);
        let mut apu = self.apu.without_changes();
        let clocks = Timer::clocks(self.double_speed, None);
        assert!(
            self.counter_restart_in == 0 && apu.settled(),
            "not a quiet cycle"
        );
        for _ in 0..cycles {
            let serial_fell = timer.tick_watching(clocks, self.fast_serial());
            if serial_fell.expect("a quiet cycle clocked something") {
                serial.0 = !serial.0;
                if !serial.0 && self.serial_shifting() {
                    assert!(serial.1 > 1, "a transfer ended in a quiet cycle");
                    (serial.1, serial.2) = (serial.1 - 1, serial.2 << 1 | 1);
                }
            }
            apu.start_cycle(self.dots_per_cycle() as u32);
            apu.tick(self.dots_per_cycle() as u32);
        }
        (timer, serial, apu)
    }

    // Whether the serial clock's falls shift a bit out, and do not only flip its last stage.
    fn serial_shifting(&self) -> bool {
        self.serial_bits > 0 && self.serial_control & 0x81 == 0x81
    }

    // The serial clock's bit falling that often in quiet cycles: the last stage flips each time
    // and, in a transfer, every other fall shifts a bit out, short of the transfer's last.
    fn pass_serial(&mut self, falls: u32) {
        (self.serial_half, self.serial_bits, self.serial_data) = self.serial_after(falls);
    }

    fn serial_after(&self, falls: u32) -> (bool, u8, u8) {
        let (mut bits, mut data) = (self.serial_bits, self.serial_data);
        if self.serial_shifting() {
            let shifts = (falls + self.serial_half as u32) / 2;
            bits -= shifts as u8;
            data = ((data as u32) << shifts | ((1 << shifts) - 1)) as u8;
        }
        (self.serial_half ^ (falls & 1 != 0), bits, data)
    }

    // M-cycles from this one on ahead of the one in which a transfer's last bit shifts out.
    fn serial_quiet_cycles(&self) -> u32 {
        if !self.serial_shifting() {
            return u32::MAX;
        }
        let bits = self.serial_bits as u32;
        let last = 2 * bits - self.serial_half as u32;
        self.timer.cycles_to_serial_fall(self.fast_serial(), last)
    }

    // How many M-cycles from this one on `pass_quietly` can take.
    fn quiet_cycles(&mut self) -> u32 {
        self.rise = None;
        self.ppu_after = Default::default();
        let own = self.quiet_cycles_but_for_ppu();
        if own == 0 {
            return 0;
        }
        let dots = self.dots_per_cycle() as u32;
        let (mut ppu, rise) = self.ppu.quiet_dots(self.dma_held);
        let asleep = self.halted && self.ie & self.interrupt_flags & 0x1F == 0;
        self.hblank_watched = self.hdma.hblank && !asleep;
        if self.hblank_watched {
            // A halted CPU fetches nothing until it wakes, and what it fetches then goes by
            // the cycle's count: its cycles may take in the HBlank mode 3 is about to end in,
            // where the dot that begins on is sure.
            let begins = if self.halted {
                self.ppu.hblank_begins()
            } else {
                None
            };
            // Else HBlank DMA is to find no new HBlank: it has seen the one it may be in, which
            // only ends, and the cycles end before the next can begin.
            // One it has still to find is found at the next fetch, which ends the cycles.
            if begins.is_none() && self.hdma.in_hblank && !self.ppu.in_hblank() {
                return 0;
            }
            let ceil = |count: u32| count.saturating_add(dots - 1) >> self.cycle_shift();
            let (from, left, next) = match begins {
                Some((from, left, next)) => (ceil(from), left, next),
                None => (0, self.ppu.hblank_dots_left(), self.ppu.dots_to_hblank()),
            };
            ppu = ppu.min(next);
            (self.hblank_from, self.hblank_for) = (from, ceil(left));
        }
        self.count_on(own, ppu, rise)
    }

    // As many of the machine's `own` quiet cycles as the PPU's `dots` and the run's reach
    // leave it, with `rise` kept if the cycle after them is the machine's to count on too.
    fn count_on(&mut self, own: u32, dots: u32, rise: Option<(u8, u16)>) -> u32 {
        let wanted = dots >> self.cycle_shift();
        let reach = self.within_reach(u32::MAX);
        let cycles = own.min(wanted).min(reach);
        self.spare = own - cycles;
        let sure = cycles == wanted
            && self.spare > 0
            && reach > cycles
            && !self.hblank_watched
            && self.dma.is_none();
        let dot = (dots - (wanted << self.cycle_shift())) as u16 + 1;
        self.rise = rise
            .filter(|_| sure)
            .map(|(line, line_dot)| (dot, line, line_dot));
        self.ppu_after = (dots - (cycles << self.cycle_shift()), rise);
        cycles
    }

    // Passes the cycle STAT's request was counted on in, if this is it, with the three left
    // behind: its samples of IF are a cycle's that is not quiet.
    fn pass_rise(&mut self) -> bool {
        let Some(rise) = self.rise.take().filter(|_| !self.checked_eagerly()) else {
            return false;
        };
        self.land_samples();
        self.take_cycle_requests(0, rise.0);
        #[cfg(any(debug_assertions, test))]
        self.foreseen.push(self.now() + rise.0 as u64);
        self.caught_up_at += 1;
        self.quiet_from = 0;
        self.risen = Some(rise);
        (self.seen, self.held) = (Default::default(), [None; 2]);
        true
    }

    // Passes the cycle after the quiet ones, if the timer, the serial port or the APU ended
    // them with the PPU sure to request nothing in it: the PPU stays behind, and the cycle is
    // theirs alone.
    #[inline(always)]
    fn pass_counter_cycle(&mut self) -> bool {
        if self.ppu_after.0 < self.dots_per_cycle() as u32 {
            return false;
        }
        self.pass_counter_cycle_now()
    }

    #[inline(never)]
    fn pass_counter_cycle_now(&mut self) -> bool {
        let (dots, rise) = std::mem::take(&mut self.ppu_after);
        let cycle = self.dots_per_cycle() as u32;
        if self.checked_eagerly()
            || self.dma.is_some()
            || self.hdma.hblank
            || self.within_reach(1) == 0
        {
            return false;
        }
        self.catch_up_counters();
        self.land_samples();
        let counter = self.tick_counters();
        if self.apu.settled() {
            self.run_apu(1);
        } else {
            self.apu().tick(cycle);
        }
        self.take_cycle_requests(counter, 0);
        self.counters_ahead += 1;
        self.caught_up_at += 1;
        self.quiet_from = 0;
        self.ticked_ahead = Some((dots - cycle, rise));
        (self.seen, self.held) = (Default::default(), [None; 2]);
        true
    }

    // The quiet cycles to count on after that cycle, none if it was not the last to pass.
    fn quiet_cycles_past_rise(&mut self) -> u32 {
        if let Some((dots, rise)) = self.ticked_ahead.take() {
            let own = self.quiet_cycles_but_for_ppu();
            return self.count_on(own, dots, rise);
        }
        let Some((dot, line, line_dot)) = self.risen.take() else {
            return 0;
        };
        let (dots, rise) = self.ppu.quiet_dots_after_rise(line, line_dot);
        let rest = (self.dots_per_cycle() - dot) as u32;
        self.count_on(self.spare - 1, dots - rest, rise)
    }

    // As many of `cycles` as end no later than the cycle `reach` falls in, if that bounds them.
    fn within_reach(&self, cycles: u32) -> u32 {
        if !self.bounded {
            return cycles;
        }
        let left = self.reach.saturating_sub(self.now());
        let short = (left + self.dots_per_cycle() as u64 - 1) >> self.cycle_shift();
        cycles.min(short.min(u32::MAX as u64) as u32)
    }

    // The same with the PPU left out, which never falls faster than the cycles pass.
    fn quiet_cycles_but_for_ppu(&self) -> u32 {
        let settled = self.counter_restart_in == 0
            && self.ppu_write.is_none()
            && self.landing.is_none()
            && self.stat_write.is_none()
            && self.early_read.is_none()
            && !self.hdma.general
            && !self.hdma.due
            && self.apu.settled()
            && !self.link_stalled();
        let Some(bytes) = self.dma_bytes_left().filter(|_| settled) else {
            return 0;
        };
        self.timer
            .quiet_cycles(Timer::clocks(self.double_speed, None))
            .min(self.serial_quiet_cycles())
            .min(self.link_quiet_cycles())
            .min(bytes)
    }

    // How many M-cycles OAM DMA leaves quiet: any number with none running, and with one
    // moving a byte in each to a running CPU, as many as it has bytes left to read. Those
    // pass together in `catch_up`.
    fn dma_bytes_left(&self) -> Option<u32> {
        let Some(dma) = &self.dma else {
            return (self.dma_byte.is_none() && !self.dma_held).then_some(u32::MAX);
        };
        let steady = !dma.setup
            && !dma.locked
            && dma.moved
            && self.dma_held
            && !self.halted
            && !self.hdma.hblank
            && self
                .dma_byte
                .is_some_and(|(index, _)| index + 1 == dma.index as usize);
        steady.then(|| (DMA_LENGTH - dma.index) as u32)
    }

    // The bytes OAM DMA moves in `cycles` quiet M-cycles: the one waiting lands and the next
    // is read, in each.
    fn pass_dma(&mut self, cycles: u32) {
        let cgb = self.cgb();
        let Some(dma) = &self.dma else {
            return;
        };
        let (source, first) = (dma.source, dma.index as usize);
        let mut waiting = self.dma_byte.map_or(0xFF, |(_, value)| value);
        for index in first..first + cycles as usize {
            self.ppu.oam[index - 1] = waiting;
            let from = source + index as u16;
            waiting = match from {
                0xE000.. if cgb => 0xFF,
                0xE000.. => self.load(from - 0x2000),
                _ => self.load(from),
            };
        }
        self.ppu.oam_changed();
        let last = first + cycles as usize - 1;
        self.dma_byte = Some((last, waiting));
        if let Some(dma) = &mut self.dma {
            (dma.index, dma.value) = (last as u8 + 1, waiting);
        }
    }

    // Whether the write waiting for the cycle to come is one to SCY or SCX landing between two
    // lines' pixels, on dots that read neither: when within the cycle it lands makes no
    // difference then, nor does the part a slow CGB takes late.
    fn scroll_lands_plainly(&mut self) -> bool {
        matches!(self.ppu_write, Some((0xFF42 | 0xFF43, _)))
            && self.stat_write.is_none()
            && self.dma_byte.is_none()
            && self.early_read.is_none()
            && self
                .ppu
                .idle_between_lines(self.dots_per_cycle(), self.dma_held)
    }

    // Takes a write to the scroll or a DMG palette in a quiet cycle, whether it did: one that
    // lands between two lines' pixels leaves the cycles after it quiet, as many as the PPU still
    // counts on.
    fn write_stays_quiet(&mut self, addr: u16, value: u8) -> bool {
        let undisturbed = self.dma.is_none()
            && !self.hdma.due
            && !self.hdma.hblank
            && self.stat_write.is_none()
            && self.dma_byte.is_none()
            && self.early_read.is_none();
        if !undisturbed || !self.pass_counted() {
            return false;
        }
        self.catch_up();
        // A run that ends with this cycle leaves the write waiting, as a state saved there has it.
        let ends = self.bounded && self.now() >= self.reach;
        if ends
            || !self
                .ppu
                .idle_between_lines(self.dots_per_cycle(), self.dma_held)
        {
            // SCY and the palettes leave the PPU's timing as it is: they land as its dots run.
            if !ends && addr != 0xFF43 && self.landing.is_none() && self.ppu_write.is_none() {
                let at = match addr {
                    0xFF42 if self.slow_cgb() => LATE_DOT,
                    0xFF47..=0xFF49 if self.cgb() => 2,
                    _ => 1,
                } as u32;
                self.landing = Some((at, at, addr, value));
                return true;
            }
            self.settle();
            self.ppu_write = Some((addr, value));
            return true;
        }
        self.ppu.write(addr, value);
        let own = self.quiet.saturating_add(self.spare);
        let (ppu, rise) = self.ppu.quiet_dots(false);
        let left = self.count_on(own, ppu, rise);
        self.count_left(left);
        (self.seen, self.held) = (Default::default(), [None; 2]);
        true
    }

    // Takes a write of the value a scroll or window register holds in a quiet cycle, whether it
    // did: the PPU is left as it is. Not the palettes, whose writes leave the glitch's state.
    fn write_changes_nothing(&mut self, addr: u16, value: u8) -> bool {
        let undisturbed = self.dma.is_none()
            && self.ppu_write.is_none()
            && self.landing.is_none()
            && self.stat_write.is_none()
            && self.dma_byte.is_none()
            && self.early_read.is_none();
        if !undisturbed || self.ppu.read(addr) != value || !self.pass_counted() {
            return false;
        }
        // A run that ends with this cycle leaves the write waiting, as a state saved there has it.
        if self.bounded && self.now() >= self.reach {
            self.settle();
            self.ppu_write = Some((addr, value));
        }
        true
    }

    fn write_serial(&mut self, addr: u16, value: u8) {
        // Disarmed first: a byte the other's clock takes after this is not lost under the write.
        if let Some(byte) = self.link.as_ref().and_then(|link| link.slot.replace(None)) {
            self.shift_in(byte);
        }
        if addr == 0xFF01 {
            self.serial_data = value;
        } else {
            self.serial_control = value & if self.cgb_registers() { 0x83 } else { 0x81 };
            if value & 0x81 == 0x81 {
                #[cfg(test)]
                self.serial_out.push(self.serial_data);
                // A transfer started again before it ends is still the same byte to the printer.
                let restarted = self.serial_bits > 0 && self.printer_reply.is_some();
                self.serial_bits = 8;
                self.serial_half = false;
                let now = self.now();
                if !restarted {
                    self.printer_reply = match (&self.link, &mut self.printer) {
                        (None, Some(printer)) => Some(printer.exchange(self.serial_data, now)),
                        _ => None,
                    };
                }
            }
        }
        let (control, data, now) = (self.serial_control, self.serial_data, self.now());
        if let Some(link) = &mut self.link {
            if addr == 0xFF02 {
                link.stalled = false;
                if control & 0x81 == 0x81 {
                    link.sent = link.sent.wrapping_add(1);
                    (link.outgoing, link.reply) = (Some(data), None);
                }
            }
            let armed = control & 0x81 == 0x80;
            link.slot.replace(armed.then_some(data));
            link.parked = armed && link.waits;
            link.armed_at = now;
        }
    }

    /// Links the serial port to another Game Boy, whose clock finds it through the slot, or
    /// with `None` unlinks it: a transfer waiting on a reply then shifts in $FF.
    pub fn set_link(&mut self, slot: Option<LinkSlot>) {
        if self.link.is_some() {
            self.shift_in_taken();
            self.finish_transfer(0xFF);
            if let Some(link) = &self.link {
                link.slot.replace(None);
            }
        }
        self.link = slot.map(|slot| {
            let armed = self.serial_control & 0x81 == 0x80;
            slot.replace(armed.then_some(self.serial_data));
            Box::new(Link {
                slot,
                ..Link::default()
            })
        });
    }

    /// The byte for the other Game Boy of a transfer this one clocks, numbered by its count of
    /// them: the reply goes to `link_reply` with the number.
    pub fn take_link_outgoing(&mut self) -> Option<(u32, u8)> {
        let link = self.link.as_mut()?;
        link.outgoing.take().map(|byte| (link.sent, byte))
    }

    /// The other Game Boy's byte for transfer `sent`, which ends it if it waits for it.
    pub fn link_reply(&mut self, sent: u32, byte: u8) {
        if self.serial_control & 0x81 != 0x81 {
            return;
        }
        let Some(link) = self.link.as_mut().filter(|link| link.sent == sent) else {
            return;
        };
        if link.stalled {
            self.finish_transfer(byte);
        } else if self.serial_bits > 0 {
            link.reply = Some(byte);
        }
    }

    /// Whether the emulation stops for the link: a transfer this Game Boy clocks has shifted out
    /// and waits for the other's byte, or one armed on the external clock is parked.
    pub fn link_stalled(&self) -> bool {
        self.link
            .as_ref()
            .is_some_and(|link| link.stalled || link.parked)
    }

    /// Whether a transfer this Game Boy clocks has shifted out and waits for the other's byte.
    pub fn link_mid_transfer(&self) -> bool {
        self.link.as_ref().is_some_and(|link| link.stalled)
    }

    /// Whether arming a transfer on the external clock stops the emulation until the other's
    /// clock takes it, for a host that waits for that within its frame. Off unparks.
    pub fn set_link_waits(&mut self, waits: bool) {
        if let Some(link) = &mut self.link {
            link.waits = waits;
            link.parked &= waits;
        }
    }

    /// Stops the emulation on a transfer armed before, too, while the host waits.
    pub fn park_link(&mut self) {
        if let Some(link) = &mut self.link {
            link.parked = link.waits && link.slot.armed();
        }
    }

    /// Whether the emulation stopped on an armed transfer, and whether the other's clock took it.
    pub fn link_parked(&self) -> Option<bool> {
        let link = self.link.as_ref().filter(|link| link.parked)?;
        Some(link.slot.taken())
    }

    /// How many bytes the other Game Boy has shifted in.
    pub fn link_moved(&self) -> u32 {
        self.link.as_ref().map_or(0, |link| link.moved)
    }

    /// Takes the byte the other Game Boy's clock shifted in, which ends the transfer waiting
    /// on it.
    pub fn take_link_byte(&mut self) {
        let now = self.now();
        let Some(link) = self.link.as_mut().filter(|link| link.slot.taken()) else {
            return;
        };
        link.parked = false;
        if now >= link.armed_at + LINK_BYTE_DOTS {
            self.shift_in_taken();
        }
    }

    fn shift_in_taken(&mut self) {
        if let Some(byte) = self.link.as_ref().and_then(|link| link.slot.replace(None)) {
            self.shift_in(byte);
        }
    }

    // How many M-cycles pass before a byte the other's clock took is due to shift in.
    fn link_quiet_cycles(&self) -> u32 {
        let Some(link) = self.link.as_ref().filter(|link| link.slot.taken()) else {
            return u32::MAX;
        };
        let left = (link.armed_at + LINK_BYTE_DOTS).saturating_sub(self.now());
        let cycles = (left + self.dots_per_cycle() as u64 - 1) >> self.cycle_shift();
        cycles.min(u32::MAX as u64) as u32
    }

    fn finish_transfer(&mut self, byte: u8) {
        let Some(link) = self.link.as_mut().filter(|link| link.stalled) else {
            return;
        };
        link.stalled = false;
        self.shift_in(byte);
    }

    // Ends a transfer with the byte shifted in.
    fn shift_in(&mut self, byte: u8) {
        if let Some(link) = &mut self.link {
            link.parked = false;
            link.moved = link.moved.wrapping_add(1);
        }
        self.settle();
        self.serial_data = byte;
        self.serial_control &= 0x7F;
        self.interrupt_flags |= INT_SERIAL;
    }

    // Takes a write to the serial port, the APU or a colour palette in a quiet cycle, whether it
    // did: the PPU counts on nothing it changes, and what it sets going ends the cycles in time.
    fn write_stays_counted(&mut self, addr: u16, value: u8) -> bool {
        let undisturbed = self.dma.is_none()
            && !self.hdma.due
            && !self.hdma.hblank
            && self.stat_write.is_none()
            && self.dma_byte.is_none()
            && self.early_read.is_none();
        if !undisturbed || !self.pass_counted() {
            return false;
        }
        // A palette's index, and its data while mode 3 keeps it closed from where the PPU
        // stands to now, take nothing from how far behind the PPU is.
        let behind = (self.caught_up_at - self.quiet) * self.dots_per_cycle() as u32;
        let held = matches!(addr, 0xFF68 | 0xFF6A)
            || (matches!(addr, 0xFF69 | 0xFF6B) && self.ppu.palettes_closed_for(behind));
        if matches!(addr, 0xFF68..=0xFF6B) && !held {
            self.catch_up();
        } else {
            self.catch_up_counters();
        }
        self.store_now(addr, value);
        #[cfg(any(debug_assertions, test))]
        if held && matches!(addr, 0xFF69 | 0xFF6B) {
            self.catch_up();
            assert!(self.ppu.palettes_closed_for(0), "a palette write found it open");
        }
        let own = self.quiet_cycles_but_for_ppu();
        if own > self.quiet {
            self.spare = self.spare.min(own - self.quiet);
            if self.spare == 0 {
                self.rise = None;
            }
        } else {
            (self.spare, self.rise) = (0, None);
            self.ppu_after.0 += (self.quiet - own) << self.cycle_shift();
            self.count_left(own);
        }
        (self.seen, self.held) = (Default::default(), [None; 2]);
        true
    }

    // Moves what is kept against the count of quiet cycles left with it to `left`, and ends
    // the cycles if none are.
    fn count_left(&mut self, left: u32) {
        if left == 0 {
            self.settle();
            return;
        }
        let more = left.wrapping_sub(self.quiet);
        self.quiet = left;
        self.caught_up_at = self.caught_up_at.wrapping_add(more);
        self.quiet_from = self.quiet_from.wrapping_add(more);
        if let Some(landed) = self.landed.as_mut() {
            landed.0 = landed.0.wrapping_add(more);
        }
    }

    // Takes an M-cycle in which the CPU does nothing but pass time or reach memory no part of
    // the machine stands before, if this is one: what `tick_now` does in it, less what
    // `catch_up` does later.
    fn pass_quietly(&mut self) -> bool {
        #[cfg(any(debug_assertions, test))]
        let mut first = None;
        if self.quiet == 0 {
            if self.pass_rise() || self.pass_counter_cycle() {
                return true;
            }
            self.quiet = self.quiet_cycles_past_rise();
            if self.quiet > 0 {
                self.caught_up_at += self.quiet;
            } else if self.pass_counter_cycle() {
                return true;
            } else {
                self.catch_up();
                if !cfg!(any(debug_assertions, test)) && self.scroll_lands_plainly() {
                    let (addr, value) = self.ppu_write.take().unwrap_or_default();
                    self.ppu.write(addr, value);
                }
                self.quiet = self.quiet_cycles();
                self.caught_up_at = self.quiet;
            }
            self.landed = None;
            self.quiet_from = self.quiet;
            (self.seen, self.held) = (Default::default(), [None; 2]);
            if self.quiet == 0 {
                return self.pass_rise() || self.pass_counter_cycle();
            }
            // The first of them brings the samples of IF up: a dispatch's acknowledge lands,
            // the running CPU's takes IF, and a halted CGB's the running one's of the cycle
            // before, which the second brings up in turn.
            let flags = self.interrupt_flags & !self.acknowledged;
            let halt = if self.cgb() { self.fetch_sample } else { flags };
            self.halt_lags = halt != flags;
            if self.checked_eagerly() {
                #[cfg(any(debug_assertions, test))]
                {
                    first = Some((flags, halt));
                }
            } else {
                self.interrupt_flags = flags;
                (self.acknowledged, self.late_interrupts) = (0, 0);
                (self.halt_sample, self.fetch_sample) = (halt, flags);
            }
        }
        self.quiet -= 1;
        if self.checked_eagerly() {
            #[cfg(any(debug_assertions, test))]
            {
                self.caught_up_at = self.quiet;
                let (flags, halt) = first.unwrap_or((self.interrupt_flags, self.interrupt_flags));
                let quiet = self.quiet_cycles_but_for_ppu();
                assert!(quiet > self.quiet, "a stale count of quiet cycles");
                assert!(
                    self.ppu.idle_for(0, self.dma_held),
                    "the PPU is not left to itself"
                );
                let mut timer = self.timer;
                let serial_falls = timer.serial_falls(self.fast_serial(), 1);
                timer.pass_quietly(1);
                let (half, bits, data) = self.serial_after(serial_falls);
                let serial = (half, bits, data, self.serial_control);
                let sequencer = self.apu.sequencer_step();
                self.tick_now();
                let samples = (self.late_interrupts, self.halt_sample, self.fetch_sample);
                assert!(
                    self.interrupt_flags == flags,
                    "an interrupt in a quiet cycle"
                );
                assert!(samples == (0, halt, flags), "not a quiet cycle's samples");
                assert!(self.acknowledged == 0, "an acknowledge still to land");
                assert!(self.timer == timer, "the timer did more than count");
                let now = (
                    self.serial_half,
                    self.serial_bits,
                    self.serial_data,
                    self.serial_control,
                );
                assert!(now == serial, "the serial port did more than shift");
                let apu = (self.apu.sequencer_step(), self.apu.settled());
                assert!(apu == (sequencer, true), "the frame sequencer was clocked");
            }
            return true;
        }
        true
    }

    // An M-cycle with something set up for it. A transfer that is due runs first: its cycles
    // would take what is set up.
    fn tick_after(&mut self, setup: impl FnOnce(&mut Self)) {
        self.run_due_vram_dma();
        setup(self);
        self.tick_cpu_clocked();
    }

    // An M-cycle with nothing set up for it, and the machine brought up to its end: a quiet one
    // if it is counted on already.
    fn tick_to_end(&mut self) {
        self.run_due_vram_dma();
        if self.pass_counted() {
            self.settle();
        } else {
            self.tick_cpu_clocked();
        }
    }

    // HBlank DMA looks for an HBlank only as a cycle in which the CPU fetches an opcode ends,
    // and asks for a block if it finds one where it found none before: halted, the CPU gets
    // none (Pan Docs, "VRAM DMA Transfers"). The block starts with the next cycle.
    #[inline(always)]
    fn look_for_hblank(&mut self) {
        if self.hdma.hblank {
            self.look_for_hblank_now();
        }
    }

    fn look_for_hblank_now(&mut self) {
        {
            // Cycles begun asleep kept no count of the HBlank.
            if !self.hblank_watched && self.quiet_from > 0 {
                self.settle();
            }
            // The plain run that may follow counts on an HBlank that only ends.
            if self.quiet_from - self.quiet < self.hblank_from {
                self.settle();
            }
            // Behind a quiet cycle the PPU has not caught up with, the HBlank is the one the
            // cycles began in or ahead of.
            let passed = self.quiet_from - self.quiet;
            let still = (self.hblank_from..self.hblank_for).contains(&passed);
            let in_hblank = if self.caught_up_at != self.quiet {
                still
            } else {
                self.ppu.in_hblank()
            };
            #[cfg(any(debug_assertions, test))]
            {
                let known = self.caught_up_at == self.quiet && self.quiet_from > 0;
                assert!(
                    !known || still == self.ppu.in_hblank(),
                    "an HBlank the cycles missed"
                );
            }
            self.hdma.due = in_hblank && !self.hdma.in_hblank;
            self.hdma.in_hblank = in_hblank;
            if self.hdma.due {
                self.settle();
            }
        }
    }

    fn run_due_vram_dma(&mut self) {
        if !std::mem::take(&mut self.hdma.due) {
            return;
        }
        self.settle();
        let general = std::mem::take(&mut self.hdma.general);
        self.tick_cpu_clocked();
        self.copy_hdma_block();
        while general && self.hdma.blocks > 0 {
            self.copy_hdma_block();
        }
    }

    // Returns the address read and its byte.
    fn copy_hdma_byte(&mut self) -> (u16, u8) {
        let source = self.hdma.source;
        // VRAM itself and what lies past work RAM read as $FF.
        let value = match source {
            0x8000..=0x9FFF | 0xE000.. => 0xFF,
            _ => self.load(source),
        };
        let vram = self.vram_bank as usize * 0x2000;
        self.ppu
            .write_vram(vram + (self.hdma.destination as usize & 0x1FFF), value);
        self.hdma.source = source.wrapping_add(1);
        self.hdma.destination = self.hdma.destination.wrapping_add(1);
        (source, value)
    }

    // The CPU waits out each block, its own clock and the display's running on.
    fn copy_hdma_block(&mut self) {
        let cycles = if self.double_speed {
            HDMA_BLOCK_CYCLES * 2
        } else {
            HDMA_BLOCK_CYCLES
        };
        // The PPU reads no VRAM through an HBlank's dots, so a block wholly within them may be
        // written ahead of the dots it has still to catch up with.
        let dots = cycles as u32 * self.dots_per_cycle() as u32;
        let within = self.dma.is_none() && self.dma_byte.is_none() && self.ppu.idle_of_vram(dots);
        for _ in 0..cycles {
            let mut read = (0, 0);
            for _ in 0..HDMA_BLOCK / cycles {
                read = self.copy_hdma_byte();
            }
            // An OAM DMA byte on its way to OAM is lost: what the transfer read last goes
            // to its address's low byte instead.
            if self.dma_byte.is_some() {
                let (source, value) = read;
                self.dma_byte = Some((source as usize & 0xFF, value))
                    .filter(|&(index, _)| index < DMA_LENGTH as usize);
            }
            if within {
                self.tick();
            } else {
                self.tick_cpu_clocked();
            }
        }
        self.catch_up();
        self.hdma.blocks -= 1;
        // The destination counts on through VRAM's end to its start; past $FFFF the transfer
        // ends.
        if self.hdma.blocks == 0 || self.hdma.destination == 0 {
            self.hdma.blocks = 0;
            self.hdma.hblank = false;
        }
        // An HBlank that began under the block asks for no other.
        self.hdma.in_hblank = self.ppu.in_hblank();
    }

    fn start_hdma(&mut self, value: u8) {
        self.hdma.blocks = (value & 0x7F) + 1;
        self.hdma.hblank = value & 0x80 != 0;
        if self.hdma.hblank {
            // Switched on, it forgets what it last found: in an HBlank it finds one anew.
            self.hdma.in_hblank = false;
        } else {
            self.hdma.general = true;
        }
    }

    fn tick_cpu_clocked(&mut self) {
        self.settle();
        self.tick_now();
    }

    fn tick_now(&mut self) {
        let counter = self.tick_counters();
        self.tick_display_and_sound(counter);
        self.step_dma(self.cpu_runs());
    }

    // The timer's and the serial port's part of an M-cycle; the interrupts they raise in it.
    fn tick_counters(&mut self) -> u8 {
        let watched = self.timer.watched(self.double_speed, self.fast_serial());
        #[cfg(any(debug_assertions, test))]
        let clocks = (self.timer.apu_clock(self.double_speed), self.serial_clock());
        if self.counter_restart_in == 0 && self.timer.tick_quietly(watched) {
            #[cfg(any(debug_assertions, test))]
            assert!(clocks == (self.timer.apu_clock(self.double_speed), self.serial_clock()));
            self.start_apu_cycle();
            0
        } else {
            let clock = self.serial_clock();
            self.tick_timer() | self.clock_serial(clock)
        }
    }

    // Whether the CPU runs in the M-cycle just ticked. The cycle that wakes a halted CPU is its
    // fetch of the next opcode; the halt's first cycle cannot wake it.
    fn cpu_runs(&self) -> bool {
        !self.halted || (!self.halting && self.interrupts_at_halt() != 0)
    }

    // OAM DMA's part of an M-cycle. It moves no byte in a cycle the CPU does not run in, but
    // lets go of OAM after its last one all the same.
    fn step_dma(&mut self, cpu_runs: bool) {
        let cgb = self.cgb();
        let done = |dma: &Dma| !dma.setup && dma.index == DMA_LENGTH;
        if self.dma.as_ref().is_some_and(done) {
            self.dma = None;
            self.map_pages();
        } else if let Some(dma) = self.dma.as_mut().filter(|_| cpu_runs) {
            if dma.setup {
                dma.moved = false;
                dma.setup = false;
            } else {
                let source = dma.source + dma.index as u16;
                let index = dma.index as usize;
                dma.index += 1;
                dma.locked = false;
                dma.moved = true;
                let value = match source {
                    0xE000.. if cgb => 0xFF,
                    0xE000.. => self.load(source - 0x2000),
                    _ => self.load(source),
                };
                self.dma_byte = Some((index, value));
                if let Some(dma) = &mut self.dma {
                    dma.value = value;
                }
            }
        }
        // A restart keeps OAM held as it keeps it locked.
        self.dma_held = self.dma.as_ref().is_some_and(|dma| dma.moved || dma.locked);
    }

    /// Reads without advancing time or seeing DMA's bus lock.
    #[allow(clippy::match_overlapping_arm)]
    pub fn load(&self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x08FF if self.boot_covers(addr) => self
                .boot_rom
                .as_ref()
                .map_or(0xFF, |rom| rom[addr as usize]),
            0x0000..=0x7FFF => self.mbc.as_ref().map_or(0xFF, |m| m.read_rom(addr)),
            0x8000..=0x9FFF => self.ppu.vram()[self.vram_offset(addr)],
            0xA000..=0xBFFF => match &self.mbc {
                Some(mbc) if mbc.ir_selected() => 0xC0 | self.ir_sees() as u8,
                Some(mbc) => mbc.read_ram_at(addr, self.now()),
                None => 0xFF,
            },
            0xC000..=0xFDFF => self.wram[self.wram_offset(addr)],
            0xFE00..=0xFE9F => self.ppu.oam[addr as usize - 0xFE00],
            0xFEA0..=0xFEFF if self.cgb() => self.unusable[unusable_index(addr)],
            0xFEA0..=0xFEFF => 0x00,
            0xFF00 => 0xC0 | self.joypad_select | self.joypad_lines(),
            0xFF01 => self.serial_data,
            0xFF02 if self.cgb_registers() => self.serial_control | 0x7C,
            0xFF02 => self.serial_control | 0x7E,
            0xFF04..=0xFF07 => self.timer.read(addr),
            0xFF10..=0xFF3F => self.apu.read(addr),
            0xFF0F => self.interrupt_flags | 0xE0,
            0xFF40..=0xFF45 | 0xFF47..=0xFF4B => self.ppu.read(addr),
            0xFF4D if self.cgb_registers() => {
                (self.double_speed as u8) << 7 | 0x7E | self.speed_armed as u8
            }
            // VBK answers a cartridge without CGB support too (mooneye misc/boot_hwio-C).
            0xFF4F if self.cgb() => 0xFE | self.vram_bank,
            0xFF55 if self.cgb_registers() => {
                (!self.hdma.hblank as u8) << 7 | (self.hdma.blocks.wrapping_sub(1) & 0x7F)
            }
            0xFF51..=0xFF54 if self.cgb() => 0xFF,
            0xFF68 | 0xFF6A if self.cgb() => self.ppu.read_palette(addr),
            0xFF69 | 0xFF6B if self.cgb_registers() => self.ppu.read_palette(addr),
            0xFF56 if self.cgb_registers() => {
                let rp = self.infrared.rp;
                let receiving = rp & 0xC0 == 0xC0 && self.ir_sees();
                rp & 0xC1 | 0x3E & !((receiving as u8) << 1)
            }
            0xFF6C if self.cgb_registers() => 0xFE | self.object_priority,
            0xFF70 if self.cgb_registers() => 0xF8 | self.wram_bank,
            0xFF72 | 0xFF73 if self.cgb() => self.scratch[addr as usize - 0xFF72],
            0xFF74 if self.cgb_registers() => self.scratch[2],
            0xFF75 if self.cgb() => 0x8F | self.scratch[3],
            0xFF76 | 0xFF77 if self.cgb() => self.apu.pcm(addr),
            // Unmapped I/O reads as all ones (mooneye unused_hwio-GS).
            0xFF03 | 0xFF08..=0xFF0E | 0xFF4C..=0xFF7F => 0xFF,
            0xFF00..=0xFF7F => self.io[addr as usize - 0xFF00],
            0xFF80..=0xFFFE => self.hram[addr as usize - 0xFF80],
            0xFFFF => self.ie,
        }
    }

    fn store(&mut self, addr: u16, value: u8) {
        if !plain(addr) {
            self.settle();
        }
        self.store_now(addr, value);
    }

    // `store` with the machine brought up to the write's cycle as it needs.
    #[allow(clippy::match_overlapping_arm)]
    pub(crate) fn store_now(&mut self, addr: u16, value: u8) {
        match addr {
            0x0000..=0x1FFF if self.mbc.as_ref().is_some_and(Mbc::has_ir) => {
                self.ir_change(|m| {
                    if let Some(mbc) = &mut m.mbc {
                        mbc.write_register(addr, value);
                    }
                });
                self.map_pages();
            }
            0x0000..=0x7FFF => {
                let now = self.now();
                if let Some(mbc) = &mut self.mbc {
                    mbc.write_register_at(addr, value, now);
                }
                self.map_pages();
            }
            0xA000..=0xBFFF if self.mbc.as_ref().is_some_and(Mbc::ir_selected) => {
                self.ir_change(|m| {
                    if let Some(mbc) = &mut m.mbc {
                        mbc.write_ram(addr, value);
                    }
                });
            }
            0x8000..=0x9FFF => {
                let offset = self.vram_offset(addr);
                self.ppu.write_vram(offset, value);
            }
            0xA000..=0xBFFF => {
                let (now, dots) = (self.now(), self.dots_per_cycle() as u64);
                if let Some(mbc) = &mut self.mbc {
                    mbc.write_ram_at(addr, value, now, dots);
                }
                // TAMA5 switches ROM banks from here.
                if self.mbc.as_ref().is_some_and(Mbc::banks_from_ram) {
                    self.map_pages();
                }
            }
            0xC000..=0xFDFF => {
                let offset = self.wram_offset(addr);
                self.wram[offset] = value;
            }
            0xFE00..=0xFE9F => {
                self.ppu.oam[addr as usize - 0xFE00] = value;
                self.ppu.oam_changed();
            }
            0xFEA0..=0xFEFF if self.cgb() => self.unusable[unusable_index(addr)] = value,
            0xFEA0..=0xFEFF => {}
            0xFF00 => self.update_joypad(|m| m.select_joypad(value)),
            0xFF01 | 0xFF02 => self.write_serial(addr, value),
            0xFF04..=0xFF07 => self.write_timer(addr, value),
            0xFF26 => {
                let div_bit = self.timer.next_apu_clock(self.double_speed);
                self.apu().switch(value & 0x80 != 0, div_bit);
            }
            // Only the frame sequencer reads a length counter: these need no cycles passed first.
            0xFF1B | 0xFF20 => self.apu.write(addr, value),
            0xFF10..=0xFF3F => {
                let moment = Moment {
                    clock_in: Some(self.timer.cycles_to_apu_clock(self.double_speed)),
                    double_speed: self.double_speed,
                };
                self.apu().write_at(addr, value, moment);
            }
            0xFF0F => self.interrupt_flags = value & 0x1F,
            // KEY0: bit 2 is DMG compatibility (Pan Docs, "CGB Registers"); BANK locks it.
            0xFF4C if self.cgb() && self.boot_mapped => self.ppu.compatible = value & 0x04 != 0,
            0xFF50 => {
                if value != 0 {
                    // A DMG's boot ROM hands over with its logo up: hidden from here as after a
                    // skipped boot, so a game drawing over it with the LCD on doesn't show it torn.
                    if self.boot_mapped && !self.cgb() {
                        self.hidden_frames = HIDDEN_FROM_START;
                    }
                    self.boot_mapped = false;
                    self.map_pages();
                }
            }
            0xFF46 => {
                self.io[0x46] = value;
                let locked = self.dma.as_ref().is_some_and(Dma::active);
                self.dma = Some(Dma {
                    source: (value as u16) << 8,
                    index: 0,
                    value: 0xFF,
                    setup: true,
                    locked,
                    moved: false,
                });
                self.map_pages();
            }
            0xFF40..=0xFF4B => {
                if addr == 0xFF40 && value & 0x80 == 0 {
                    self.hidden_frames = 0;
                    if let Some(sgb) = &mut self.sgb {
                        // What it kept while hidden is the boot's leftovers (a logo a game may
                        // have torn drawing over it): the LCD off shows the backdrop instead.
                        if !sgb.shown {
                            sgb.picture.fill(0);
                        }
                        sgb.shown = true;
                    }
                }
                self.interrupt_flags |= self.ppu.write(addr, value)
            }
            0xFF4D if self.cgb_registers() => self.speed_armed = value & 1 != 0,
            0xFF4F if self.cgb_registers() => self.vram_bank = value & 1,
            0xFF51 if self.cgb_registers() => {
                self.hdma.source = self.hdma.source & 0x00F0 | (value as u16) << 8;
            }
            0xFF52 if self.cgb_registers() => {
                self.hdma.source = self.hdma.source & 0xFF00 | (value & 0xF0) as u16
            }
            0xFF53 if self.cgb_registers() => {
                self.hdma.destination = self.hdma.destination & 0x00F0 | (value as u16) << 8;
            }
            0xFF54 if self.cgb_registers() => {
                self.hdma.destination = self.hdma.destination & 0xFF00 | (value & 0xF0) as u16;
            }
            0xFF55 if self.cgb_registers() => self.start_hdma(value),
            0xFF68 | 0xFF6A if self.cgb() => self.ppu.write_palette(addr, value),
            0xFF69 | 0xFF6B if self.cgb_registers() => self.ppu.write_palette(addr, value),
            0xFF56 if self.cgb_registers() => self.ir_change(|m| m.infrared.rp = value & 0xC1),
            0xFF6C if self.cgb_registers() => self.object_priority = value & 1,
            0xFF70 if self.cgb_registers() => {
                self.wram_bank = (value & 7).max(1);
                self.map_pages();
            }
            0xFF72 | 0xFF73 if self.cgb() => self.scratch[addr as usize - 0xFF72] = value,
            0xFF74 if self.cgb_registers() => self.scratch[2] = value,
            0xFF75 if self.cgb() => self.scratch[3] = value & 0x70,
            0xFF76 | 0xFF77 if self.cgb() => {}
            0xFF00..=0xFF7F => self.io[addr as usize - 0xFF00] = value,
            0xFF80..=0xFFFE => self.hram[addr as usize - 0xFF80] = value,
            0xFFFF => self.ie = value,
        }
    }
}

impl Machine {
    fn peek_now(&self, addr: u16) -> u8 {
        if let Some(value) = self.dma_conflict(addr) {
            return value;
        }
        if self.ppu_blocks(addr) {
            return 0xFF;
        }
        if addr == 0xFF0F {
            return self.load(addr) & !self.late_interrupts;
        }
        self.load(self.dma_steered(addr))
    }

    fn write_past(&mut self, addr: u16, value: u8) {
        // A joypad select that pulls no line low changes only what its reads say.
        if addr == 0xFF00 && self.dma.is_none() && !self.hdma.due {
            let (before, kept) = (self.joypad_lines(), self.joypad_select);
            self.joypad_select = value & 0x30;
            // A Super Game Boy watches every write, which can change what the next reads say.
            if self.sgb.is_none() && before & !self.joypad_lines() == 0 && self.pass_counted() {
                return;
            }
            self.joypad_select = kept;
        }
        if matches!(addr, 0xFF42 | 0xFF43 | 0xFF4A | 0xFF4B) && self.write_changes_nothing(addr, value)
        {
            return;
        }
        // Mid-line writes to the PPU's scroll, palette, window and LCDC take effect one dot
        // after the M-cycle (mealybug m3_bgp_change); turning the LCD on or off does not.
        if matches!(addr, 0xFF42 | 0xFF43 | 0xFF47..=0xFF49) && self.write_stays_quiet(addr, value) {
            return;
        }
        let counted = matches!(addr, 0xFF10..=0xFF3F | 0xFF68..=0xFF6B)
            || matches!(addr, 0xFF01 | 0xFF02) && self.link.is_none();
        if counted && self.write_stays_counted(addr, value) {
            return;
        }
        let lcdc_mid_line = addr == 0xFF40 && (self.ppu.read(0xFF40) ^ value) & 0x80 == 0;
        let late_lyc = addr == 0xFF45 && self.slow_cgb();
        if lcdc_mid_line || late_lyc || matches!(addr, 0xFF42 | 0xFF43 | 0xFF47..=0xFF4B) {
            self.tick_to_end();
            self.ppu_write = Some((addr, value));
            return;
        }
        if addr == 0xFF41 {
            if self.slow_cgb() {
                self.tick_to_end();
                self.stat_write = Some(value);
            } else {
                self.settle();
                self.tick_after(|m| m.stat_write = Some(value));
            }
            return;
        }
        // A write that finds HBlank DMA on as its cycle starts can only stop it, even if the
        // block that cycle sets off ends the transfer first.
        let stops_hdma = addr == 0xFF55 && self.hdma.hblank && value & 0x80 == 0;
        self.tick_to_end();
        if stops_hdma {
            // It comes too late for the block of an HBlank that has begun.
            self.look_for_hblank();
            // The length it gives is taken all the same (SameSuite's hdma_mode0).
            if std::mem::take(&mut self.hdma.hblank) {
                self.hdma.blocks = (value & 0x7F) + 1;
            }
            return;
        }
        let blocked = match region(addr) {
            Region::Video => !self.ppu.vram_writable(),
            Region::Oam => !self.ppu.oam_writable(),
            _ => false,
        };
        self.oam_bug(addr, OamAccess::Write);
        self.disturb_dma(addr, Some(value));
        if self.dma_conflict(addr).is_none() && !blocked {
            self.store(self.dma_steered(addr), value);
        }
    }

    fn write_slowly(&mut self, addr: u16, value: u8) {
        if self.dma.is_none() && plain(addr) {
            self.tick();
            #[cfg(any(debug_assertions, test))]
            assert!(self.dma_steered(addr) == addr && self.dma_conflict(addr).is_none());
            return self.store(addr, value);
        }
        self.write_past(addr, value);
    }
}

impl Bus for Machine {
    #[inline(always)]
    fn read(&mut self, addr: u16) -> u8 {
        self.read_as(addr, OamAccess::Read)
    }

    fn peek(&mut self, addr: u16) -> u8 {
        self.catch_up();
        self.flush_apu();
        self.peek_now(addr)
    }

    #[inline(always)]
    fn write(&mut self, addr: u16, value: u8) {
        let page = self.pages[(addr >> 12) as usize];
        if page != UNMAPPED && page & WORK_RAM != 0 && self.pass_counted() {
            self.wram[(page & !WORK_RAM) as usize + (addr as usize & 0x0FFF)] = value;
            return;
        }
        if self.plain_now(addr) && self.pass_counted() {
            return self.store_plain(addr, value);
        }
        if region(addr) == Region::Video && self.pass_open_to_vram() {
            let offset = self.vram_offset(addr);
            self.ppu.write_vram(offset, value);
            return;
        }
        self.write_slowly(addr, value);
    }

    #[inline(always)]
    fn idle(&mut self) {
        self.tick();
    }

    fn idle_at(&mut self, addr: u16) {
        self.tick();
        if region(addr) == Region::Oam {
            self.settle();
            self.oam_bug(addr, OamAccess::Write);
        }
    }

    #[inline(always)]
    fn read_stepping(&mut self, addr: u16) -> u8 {
        self.read_as(addr, OamAccess::ReadStepping)
    }

    #[inline(always)]
    fn opcode_fetched(&mut self) {
        self.look_for_hblank();
        if self.hdma.general {
            self.hdma.due = true;
        }
    }

    fn idle_halting(&mut self) {
        self.halting = true;
        self.idle_halted();
        self.halting = false;
    }

    fn vram_dma_due(&self) -> bool {
        self.hdma.due
    }

    // The waking cycle was the block's start cycle.
    fn run_held_vram_dma(&mut self) {
        self.settle();
        self.hdma.due = false;
        self.copy_hdma_block();
    }

    fn idle_halted(&mut self) {
        // Cycles counted on with the CPU running end where HBlank DMA could find its next
        // HBlank; asleep it finds none, and they are counted anew.
        if self.quiet > 0 && self.hblank_watched && self.pending_interrupts() == 0 {
            self.settle();
        }
        // OAM DMA moves no byte for a halted CPU.
        if self.quiet > 0 && self.dma.is_some() {
            self.settle();
        }
        self.halted = true;
        let second = self.quiet > 0 && self.halt_lags;
        let quiet = self.pass_quietly();
        self.halted = false;
        if quiet && second {
            (self.halt_sample, self.halt_lags) = (self.interrupt_flags, false);
        }
        if quiet {
            // Asleep with its samples at rest, the CPU takes each quiet cycle left as this one.
            let asleep = self.ie & self.interrupt_flags & 0x1F == 0;
            let dots = self.dots_per_cycle() as u64;
            let steps = (self.reach.saturating_sub(self.now()) + dots - 1) >> self.cycle_shift();
            let cycles = if asleep {
                steps.min(self.quiet as u64) as u32
            } else {
                0
            };
            if self.checked_eagerly() {
                for _ in 0..cycles {
                    let passed = self.pass_quietly();
                    assert!(passed, "the quiet cycles ran out");
                }
            } else {
                self.quiet -= cycles;
            }
            return;
        }
        self.halted = true;
        self.tick_cpu_clocked();
        self.halted = false;
    }

    fn pending_interrupts(&self) -> u8 {
        self.ie & self.interrupt_flags & 0x1F
    }

    fn interrupts_at_fetch(&self) -> u8 {
        self.ie & self.fetch_sample & 0x1F
    }

    fn enabled_interrupts(&self) -> u8 {
        self.ie & 0x1F
    }

    fn flags_at_fetch(&self) -> u8 {
        self.fetch_sample & 0x1F
    }

    fn interrupts_at_halt(&self) -> u8 {
        self.ie & self.halt_sample & 0x1F
    }

    fn acknowledge_interrupt(&mut self, bit: u8) {
        // With quiet cycles counted on it lands as the next of them would see it land;
        // `settle` puts back what that cycle has not come to change.
        if self.quiet > 0 && !self.checked_eagerly() {
            // The halted CPU's sample as it stands by now is what `settle` may have to put back.
            if self.halt_lags && self.quiet_from - self.quiet > 1 {
                (self.halt_sample, self.halt_lags) = (self.interrupt_flags, false);
            }
            self.landed = Some((self.quiet, 1 << bit, self.halt_sample, self.fetch_sample));
            self.interrupt_flags &= !(1 << bit);
            (self.halt_sample, self.fetch_sample) = (self.interrupt_flags, self.interrupt_flags);
            return;
        }
        self.settle();
        self.acknowledged = 1 << bit;
    }

    fn speed_switch_armed(&self) -> bool {
        self.cgb() && self.speed_armed
    }

    fn stop(&mut self) {
        self.settle();
        if !self.speed_switch_armed() {
            self.reset_div();
            return;
        }
        self.speed_armed = false;
        // A block the fetch ahead of the stall found due waits the stall out.
        let block_due = self.hdma.due;
        // DIV clears at once; the whole counter restarts in the second cycle from here, which
        // the stall's length then brings round to zero. That cycle comes even when no stall does.
        if self.update_timer(Timer::clear_div) {
            self.interrupt_flags |= INT_TIMER;
        }
        self.counter_restart_in = 2;
        // Leaving double speed, the stall's first two cycles keep that speed.
        let old_speed_cycles = if self.double_speed { 2 } else { 0 };
        for cycle in 0..SPEED_SWITCH_CYCLES {
            // An interrupt ends the stall, and one already waiting leaves none of it.
            let interrupted = self.pending_interrupts() != 0;
            if cycle == old_speed_cycles || interrupted && cycle < old_speed_cycles {
                self.switch_speed();
            }
            if interrupted {
                return;
            }
            let interrupts = self.tick_timer();
            self.tick_display_and_sound(interrupts);
            self.step_dma(false);
        }
        if block_due && self.double_speed {
            // Into double speed the block gets one cycle and the transfer ends there, its
            // length uncounted.
            self.hdma.due = false;
            self.hdma.hblank = false;
            self.tick_cpu_clocked();
            self.copy_hdma_byte();
        }
    }

    fn wakes_from_stop(&self) -> bool {
        self.joypad_lines() != 0x0F
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ppu::INT_STAT;

    fn cgb() -> Machine {
        Machine::post_boot(Chip::Cgb, None)
    }

    fn point_hdma(m: &mut Machine, source: u16, destination: u16) {
        m.store(0xFF51, (source >> 8) as u8);
        m.store(0xFF52, source as u8);
        m.store(0xFF53, (destination >> 8) as u8);
        m.store(0xFF54, destination as u8);
    }

    // An M-cycle in which the CPU fetches an opcode, as a NOP is.
    fn nop(m: &mut Machine) {
        m.tick();
        m.opcode_fetched();
    }

    // A general transfer of so many blocks, through the opcode fetch it waits for and the
    // cycle it then runs ahead of.
    fn general_dma(m: &mut Machine, blocks: u8) {
        m.store(0xFF55, blocks - 1);
        nop(m);
        m.tick();
    }

    // A DMA from `page`, filled with $65, as its first byte has moved: the next cycle moves OAM's
    // second.
    fn dma_from(model: Chip, page: u8) -> Machine {
        let mut m = Machine::post_boot(model, None);
        for offset in 0..DMA_LENGTH as u16 {
            m.store((page as u16) << 8 | offset, 0x65);
        }
        m.write(0xFF46, page);
        m.tick();
        m.tick();
        m
    }

    // OAM DMA copies $65s from $C000 while a general transfer's block reads $D020-$D02F.
    #[test]
    fn an_oam_dma_byte_under_a_vram_dma_block_lands_where_the_block_reads() {
        let oam_after_block_from = |source: u16| {
            let mut m = dma_from(Chip::Cgb, 0xC0);
            for offset in 0..0x10 {
                m.store(source + offset, 0x90 + offset as u8);
            }
            point_hdma(&mut m, source, 0x8000);
            for _ in 0..0x30 {
                m.tick();
            }
            general_dma(&mut m, 1);
            for _ in 0..DMA_LENGTH {
                m.tick();
            }
            m.ppu.oam
        };
        let oam = oam_after_block_from(0xD020);
        // Each copy cycle reads two bytes, and the second is what the bus holds.
        assert_eq!(oam[0x20..0x24], [0x65, 0x91, 0x65, 0x93]);
        assert_eq!(oam[0x2F], 0x9F);
        // The eight bytes OAM DMA had read for those cycles never arrive.
        assert_eq!(oam.iter().filter(|&&byte| byte != 0x65).count(), 8 + 8);
        // Past OAM's end the block's bytes go nowhere.
        let oam = oam_after_block_from(0xD0A0);
        assert_eq!(oam.iter().filter(|&&byte| byte != 0x65).count(), 8);
    }

    #[test]
    fn oam_dma_stands_still_while_the_cpu_is_halted() {
        let mut m = dma_from(Chip::Dmg, 0xC0);
        for _ in 0..DMA_LENGTH {
            m.idle_halted();
        }
        assert_eq!((m.ppu.oam[0], m.ppu.oam[1]), (0x65, 0x00));
        m.tick();
        // Its last byte moved, it lets go of OAM whether the CPU runs or not.
        for _ in 2..DMA_LENGTH {
            m.tick();
        }
        assert_eq!(m.ppu.oam[1], 0x65);
        assert!(m.dma.is_some());
        m.idle_halted();
        assert!(m.dma.is_none());
    }

    // DMA's first byte moves in the cycle ending on line 2's dot `first`; the dot mode 3 ends
    // on, which an object the scan took puts later.
    #[test]
    fn oam_dma_reaches_the_scan_a_dot_late() {
        let mode3_end = |oam: &[(usize, u8)], source: &[(u16, u8)], first: u16| {
            let mut m = Machine::post_boot(Chip::Dmg, None);
            for &(at, byte) in oam {
                m.ppu.oam[at] = byte;
            }
            for &(at, byte) in source {
                m.store(0xC000 + at, byte);
            }
            m.write(0xFF40, 0x93);
            while !(m.ppu.read(0xFF44) == 1 && m.ppu.line_dot() == 444 + first) {
                m.tick();
            }
            m.write(0xFF46, 0xC0);
            while m.ppu.read(0xFF41) & 3 != 3 {
                m.tick();
            }
            while m.ppu.read(0xFF41) & 3 == 3 {
                m.tick();
            }
            m.ppu.line_dot()
        };
        let plain = mode3_end(&[], &[], 0);
        // Entry 2 is scanned on dot 4: DMA's hold is not there yet.
        let entry_2 = [(8, 18), (9, 80)];
        assert!(mode3_end(&entry_2, &[], 4) > plain);
        assert_eq!(mode3_end(&entry_2, &[], 0), plain);
        // Entry 0 is scanned on dot 0: neither is the Y that DMA has just moved.
        assert_eq!(mode3_end(&[(1, 80)], &[(0, 18)], 0), plain);
    }

    #[test]
    fn a_write_on_dmas_bus_is_lost_and_changes_the_byte_reaching_oam() {
        for (model, page, to, reaches_oam) in [
            (Chip::Dmg, 0xC0, 0xC100, 0x45),
            (Chip::Dmg, 0x80, 0x8100, 0x55),
            (Chip::Cgb, 0xC0, 0xC100, 0x65),
            (Chip::Cgb, 0x80, 0x8100, 0x00),
        ] {
            let mut m = dma_from(model, page);
            m.write(to, 0x55);
            assert_eq!(m.load(to), 0x00);
            m.tick();
            assert_eq!(m.ppu.oam[1], reaches_oam, "{model:?} from {page:#04x}");
        }
    }

    #[test]
    fn a_dmg_shares_work_ram_s_bus_with_the_cartridge_and_a_cgb_does_not() {
        for (model, lands) in [(Chip::Dmg, 0x00), (Chip::Cgb, 0x55)] {
            let mut m = dma_from(model, 0x00);
            m.write(0xC100, 0x55);
            assert_eq!(m.load(0xC100), lands, "{model:?}");
        }
    }

    #[test]
    fn a_cgb_read_on_vram_s_bus_zeroes_the_byte_reaching_oam() {
        let mut m = dma_from(Chip::Cgb, 0x80);
        assert_eq!(m.read(0x8100), 0x65);
        m.tick();
        assert_eq!(m.ppu.oam[1], 0x00);
    }

    // DMA reads the cartridge at $1000 up, which has address bit 12 set.
    #[test]
    fn dma_on_the_cartridge_s_bus_steers_a_cgb_s_work_ram_by_its_bit_12() {
        let mut m = Machine::post_boot(Chip::Cgb, None);
        m.store(0xC234, 0x12);
        m.store(0xD234, 0x34);
        m.write(0xFF46, 0x10);
        m.tick();
        m.tick();
        assert_eq!((m.read(0xC234), m.read(0xD234)), (0x34, 0x34));
    }

    #[test]
    fn a_cgb_s_work_ram_is_steered_for_writes_and_through_its_echo() {
        let mut m = Machine::post_boot(Chip::Cgb, None);
        m.write(0xFF46, 0x10);
        m.tick();
        m.tick();
        m.write(0xC234, 0x56);
        assert_eq!((m.load(0xC234), m.load(0xD234)), (0x00, 0x56));
        assert_eq!(m.read(0xE234), 0x56);
    }

    // Entry 39 is on line 8 only while objects are tall; the write comes later run by run.
    #[test]
    fn a_cgb_at_normal_speed_scans_for_tall_objects_a_cycle_longer() {
        let taken = |model| {
            (0..24)
                .filter(|&cycles| {
                    let mut m = Machine::post_boot(model, None);
                    m.ppu.oam[39 * 4..39 * 4 + 2].copy_from_slice(&[12, 40]);
                    m.write(0xFF40, 0x97);
                    while m.ppu.read(0xFF44) != 8 {
                        m.tick();
                    }
                    let line = m.dots;
                    while m.dots - line < 64 + cycles * 4 {
                        m.tick();
                    }
                    m.write(0xFF40, 0x93);
                    while m.ppu.read(0xFF41) & 3 != 0 {
                        m.tick();
                    }
                    m.dots - line > 260
                })
                .count()
        };
        assert_eq!(taken(Chip::Cgb), taken(Chip::Dmg) + 1);
    }

    #[test]
    fn a_button_wakes_a_halted_machine_on_the_next_cycle_on_either_model() {
        for model in [Chip::Dmg, Chip::Cgb] {
            let mut m = Machine::post_boot(model, None);
            m.ie = INT_JOYPAD;
            m.store(0xFF00, 0x10);
            m.tick();
            m.set_buttons(Buttons {
                a: true,
                ..Buttons::default()
            });
            m.tick();
            assert_eq!(m.interrupts_at_halt(), INT_JOYPAD, "{model:?}");
        }
    }

    // TIMA counts counter bit 9 or bit 3 falling. STOP comes four counts either side of the
    // bit's rise.
    #[test]
    fn a_speed_switch_clears_div_and_restarts_the_counter_a_cycle_on() {
        let counted = |tac: u8, cycles_before: u32| {
            let mut m = cgb();
            m.store(0xFF04, 0);
            m.store(0xFF07, tac);
            for _ in 0..cycles_before {
                m.tick();
            }
            let tima = m.load(0xFF05);
            m.speed_armed = true;
            m.stop();
            (m.load(0xFF05).wrapping_sub(tima), m.load(0xFF04))
        };
        // Bit 9 is cleared with DIV: its fall counts once, on top of the stall's 128.
        assert_eq!(counted(0x04, 0x7F), (0x80, 0));
        assert_eq!(counted(0x04, 0x80), (0x81, 0));
        // Bit 3 is not: the restart finds it low a cycle on from $40 and high from $44, and
        // then counts once. The stall's $20000 counts after it end at zero.
        assert_eq!(counted(0x05, 0x10), (0, 0));
        assert_eq!(counted(0x05, 0x11), (1, 0));
    }

    #[test]
    fn an_interrupt_waiting_at_a_speed_switch_leaves_no_stall_but_the_counter_s_restart() {
        for double_speed in [false, true] {
            let mut m = cgb();
            m.set_double_speed(double_speed);
            for _ in 0..0x150 {
                m.tick();
            }
            m.store(0xFFFF, 0x01);
            m.store(0xFF0F, 0x01);
            m.speed_armed = true;
            let dots = m.dots;
            m.stop();
            assert_eq!((m.dots - dots, m.double_speed), (0, !double_speed));
            assert_eq!(m.load(0xFF04), 0);
            // The counter is zero after two cycles and DIV counts 64 on from there.
            for _ in 0..2 + 63 {
                m.tick();
            }
            assert_eq!(m.load(0xFF04), 0);
            m.tick();
            assert_eq!(m.load(0xFF04), 1);
        }
    }

    // TIMA counts every fourth cycle from the counter's restart and overflows on the eighth.
    #[test]
    fn an_interrupt_ends_a_speed_switch_s_stall() {
        let mut m = cgb();
        m.store(0xFF04, 0);
        m.store(0xFF05, 0xF8);
        m.store(0xFF07, 0x05);
        m.store(0xFF0F, 0);
        m.store(0xFFFF, 0x04);
        m.speed_armed = true;
        let dots = m.dots;
        m.stop();
        assert_eq!(((m.dots - dots) / 2, m.double_speed), (2 + 32 + 1, true));
        assert_eq!(m.load(0xFF04), 0);
    }

    // A transfer starts in the cycle that takes the counter to `start`; the cycles to its
    // interrupt, if one comes, with SC rewritten so many cycles ahead of the last bit's.
    #[test]
    fn a_serial_transfer_restarts_the_clock_s_last_stage() {
        let transfer = |start: u16, rewritten: Option<(u8, u16)>| {
            let mut m = Machine::post_boot(Chip::Dmg, None);
            m.store(0xFF04, 0);
            for _ in 0..start / 4 - 1 {
                m.tick();
            }
            m.write(0xFF02, 0x81);
            m.store(0xFF0F, 0);
            for cycles in 1..=0x1000 / 4 {
                match rewritten {
                    Some((value, ahead)) if cycles + ahead == (0x1000 - start) / 4 => {
                        m.write(0xFF02, value)
                    }
                    _ => m.tick(),
                }
                if m.interrupt_flags & INT_SERIAL != 0 {
                    return Some(cycles);
                }
            }
            None
        };
        // The stage flips as counter bit 7 falls, on $100: a start ahead of it has it rise there.
        assert_eq!(transfer(0xFC, None), Some((0x1000 - 0xFC) / 4));
        assert_eq!(transfer(0x100, None), Some(0x1000 / 4));
        // Bits go out only while SC has the transfer on and on the internal clock.
        assert_eq!(transfer(0xFC, Some((0x80, 1))), None);
        assert_eq!(transfer(0xFC, Some((0x01, 1))), None);
        assert_eq!(transfer(0xFC, Some((0x80, 0))), transfer(0xFC, None));
    }

    // Channel 2 with three length ticks is started right after the APU is switched on by a
    // write whose cycle starts with the counter given: the falls of DIV's bit until it stops.
    #[test]
    fn the_frame_sequencer_starts_a_step_back_when_switched_on_with_div_s_bit_high() {
        let falls_to_stop = |counter: u16| {
            let mut m = cgb();
            m.store(0xFF26, 0x00);
            m.timer = Timer::new(counter);
            m.write(0xFF26, 0x80);
            m.store(0xFF16, 0x3D);
            m.store(0xFF17, 0xF0);
            m.store(0xFF19, 0xC0);
            let mut falls = 0;
            while m.load(0xFF26) & 2 != 0 {
                let high = m.timer.apu_clock(false);
                m.tick();
                falls += (high && !m.timer.apu_clock(false)) as u32;
                assert!(falls < 16, "channel 2 never stopped");
            }
            falls
        };
        assert_eq!(falls_to_stop(0x0FF4), 5);
        // The bit rises in the cycle after the write's: starting the channel now clocks its
        // length once more, and two of the next four falls do.
        assert_eq!(falls_to_stop(0x0FF8), 4);
        assert_eq!(falls_to_stop(0x1EE0), 4);
    }

    // Channel 1 sweeps every second sweep step and overflows on its first sweep: the fall of
    // DIV's bit that stops it, and whether it stops in the cycle after that fall's.
    #[test]
    fn a_sweep_overflow_stops_channel_1_a_cycle_after_the_frame_sequencer_s_clock() {
        let stopped_by = |counter: u16| {
            let mut m = cgb();
            m.store(0xFF26, 0x00);
            m.timer = Timer::new(counter);
            m.write(0xFF26, 0x80);
            m.store(0xFF10, 0x20);
            m.store(0xFF12, 0xF0);
            m.store(0xFF14, 0x87);
            let (mut falls, mut fell) = (0, false);
            loop {
                let high = m.timer.apu_clock(false);
                m.tick();
                let fall = high && !m.timer.apu_clock(false);
                falls += fall as u32;
                if m.load(0xFF26) & 1 == 0 {
                    return (falls, fell);
                }
                assert!(falls < 16, "channel 1 never stopped");
                fell = fall;
            }
        };
        // Steps 2 and 6 clock the sweep: the seventh fall from step 0, the eighth from step 7.
        assert_eq!(stopped_by(0x0FF4), (7, true));
        assert_eq!(stopped_by(0x1EE0), (8, true));
    }

    #[test]
    fn the_apu_advances_in_every_double_speed_cycle() {
        let mut m = cgb();
        m.speed_armed = true;
        m.stop();
        let before = m.apu.cycle();
        m.tick();
        assert_eq!(m.apu.cycle() - before, 2);
        m.tick();
        assert_eq!(m.apu.cycle() - before, 4);
    }

    // The APU is switched on in double speed by a write in whose cycle DIV's bit falls.
    #[test]
    fn switching_the_apu_on_drops_a_frame_sequencer_clock_held_back() {
        let cycles_to_stop = |switches: u32| {
            let mut m = cgb();
            m.store(0xFF26, 0x00);
            for _ in 0..switches {
                m.speed_armed = true;
                m.stop();
            }
            m.timer = Timer::new(0x3FFC);
            m.write(0xFF26, 0x80);
            m.store(0xFF16, 0x3D);
            m.store(0xFF17, 0xF0);
            m.store(0xFF19, 0xC0);
            (0..100_000)
                .find(|_| {
                    m.tick();
                    m.load(0xFF26) & 2 == 0
                })
                .expect("channel 2 stops")
        };
        // One switch leaves the delay on, three leave it off: switched on, the APU has neither.
        assert_eq!(cycles_to_stop(1), cycles_to_stop(3));
    }

    #[test]
    fn every_other_switch_to_double_speed_holds_the_frame_sequencer_back_a_cycle() {
        // Channel 2 with two length ticks left: whether it is still on in the cycle in which
        // DIV's bit falls for the last of them, and off in the next.
        let outlives_the_fall = |m: &mut Machine| {
            m.store(0xFF16, 0x3E);
            m.store(0xFF17, 0xF0);
            m.store(0xFF19, 0xC0);
            for _ in 0..100_000 {
                let high = m.timer.apu_clock(m.double_speed);
                m.tick();
                if high && !m.timer.apu_clock(m.double_speed) {
                    let on = m.load(0xFF26) & 2 != 0;
                    m.tick();
                    if m.load(0xFF26) & 2 == 0 {
                        return on;
                    }
                }
            }
            panic!("channel 2 never stopped");
        };
        let switch = |m: &mut Machine| {
            m.speed_armed = true;
            m.stop();
        };
        let mut m = cgb();
        m.store(0xFF26, 0x00);
        m.store(0xFF26, 0x80);
        assert!(!outlives_the_fall(&mut m));
        switch(&mut m);
        assert!(outlives_the_fall(&mut m));
        switch(&mut m);
        assert!(!outlives_the_fall(&mut m));
        switch(&mut m);
        assert!(!outlives_the_fall(&mut m));
        switch(&mut m);
        switch(&mut m);
        assert!(outlives_the_fall(&mut m));
        // Switched on in double speed, the APU starts without the delay.
        m.store(0xFF26, 0x00);
        m.store(0xFF26, 0x80);
        assert!(!outlives_the_fall(&mut m));
    }

    #[test]
    fn leaving_double_speed_stalls_two_cycles_at_that_speed_first() {
        let mut m = cgb();
        let stall = |m: &mut Machine| {
            let (dots, line_dot) = (m.dots, m.ppu.line_dot() as u64);
            m.speed_armed = true;
            m.stop();
            let ppu_dots = (m.ppu.line_dot() as u64 + 456 - line_dot) % 456;
            (m.dots - dots, ppu_dots)
        };
        let cycles = SPEED_SWITCH_CYCLES as u64;
        let (to_double, back) = (cycles * 2, 2 * 2 + (cycles - 2) * 4);
        assert_eq!(stall(&mut m), (to_double, to_double % 456));
        // The PPU has gone three dots less: the CPU's cycles now end a dot off its fourth dots.
        assert_eq!(stall(&mut m), (back, (back - 3) % 456));
        assert_eq!(m.ppu.line_dot() % 4, 1);
    }

    // The window, shown on line 1, is switched back on later run by run on line 2; mode 3 is
    // longer where it shows.
    #[test]
    fn a_cgb_at_normal_speed_takes_the_window_s_enable_three_dots_later() {
        let in_time = |model| {
            let mode3 = |cycles: Option<u64>| {
                let mut m = Machine::post_boot(model, None);
                m.write(0xFF4A, 1);
                m.write(0xFF4B, 46);
                m.write(0xFF40, 0xB1);
                while m.ppu.read(0xFF44) != 2 || m.ppu.read(0xFF41) & 3 != 2 {
                    m.tick();
                }
                let line = m.dots;
                m.write(0xFF40, 0x91);
                while m.ppu.read(0xFF41) & 3 != 0 {
                    if cycles == Some((m.dots - line) / 4) {
                        m.write(0xFF40, 0xB1);
                    } else {
                        m.tick();
                    }
                }
                m.dots - line
            };
            let plain = mode3(None);
            (2..40)
                .filter(|&cycles| mode3(Some(cycles)) > plain)
                .count()
        };
        assert_eq!(in_time(Chip::Cgb) + 1, in_time(Chip::Dmg));
    }

    // WY is written to the line's number later run by run; mode 3 is longer where it counts.
    #[test]
    fn a_cgb_at_normal_speed_takes_a_wy_write_a_cycle_later_than_a_dmg() {
        let in_time = |model| {
            let mode3 = |cycles: Option<u64>| {
                let mut m = Machine::post_boot(model, None);
                m.write(0xFF4A, 0xFF);
                m.write(0xFF4B, 46);
                m.write(0xFF40, 0xB1);
                while m.ppu.read(0xFF44) != 2 || m.ppu.read(0xFF41) & 3 != 2 {
                    m.tick();
                }
                let line = m.dots;
                while m.ppu.read(0xFF41) & 3 != 0 {
                    if cycles == Some((m.dots - line) / 4) {
                        m.write(0xFF4A, 2);
                    } else {
                        m.tick();
                    }
                }
                m.dots - line
            };
            let plain = mode3(None);
            (0..40)
                .filter(|&cycles| mode3(Some(cycles)) > plain)
                .count()
        };
        assert_eq!(in_time(Chip::Cgb) + 1, in_time(Chip::Dmg));
    }

    // The timer overflows again in the cycle after its interrupt's dispatch.
    #[test]
    fn a_cgb_s_acknowledge_takes_the_next_cycle_s_timer_request_with_it() {
        for (model, kept) in [(Chip::Dmg, INT_TIMER), (Chip::Cgb, 0)] {
            let mut m = Machine::post_boot(model, None);
            m.interrupt_flags = INT_TIMER;
            m.acknowledge_interrupt(INT_TIMER.trailing_zeros() as u8);
            m.tick_display_and_sound(INT_TIMER);
            assert_eq!(m.interrupt_flags & INT_TIMER, kept, "{model:?}");
        }
    }

    // The mode 0 interrupt rises on an M-cycle's first dot or, with the PPU a dot on, its last.
    #[test]
    fn a_double_speed_fetch_misses_a_request_raised_on_its_own_dot() {
        let sampled = |shifted: bool| {
            let mut m = cgb();
            m.set_double_speed(true);
            m.store(0xFF41, 0x08);
            if shifted {
                m.ppu.tick(1);
            }
            while m.ppu.read(0xFF44) != 2 || m.ppu.read(0xFF41) & 3 != 3 {
                m.tick();
            }
            m.store(0xFF0F, 0);
            while m.interrupt_flags & INT_STAT == 0 {
                m.tick();
            }
            let on_last_dot = m.late_interrupts & INT_STAT != 0;
            (on_last_dot, m.fetch_sample & INT_STAT != 0)
        };
        let mut results = [sampled(false), sampled(true)];
        results.sort();
        assert_eq!(results, [(false, true), (true, false)]);
    }

    // With SCX=3 STAT shows mode 0 from a line's dot 252, which ends an M-cycle at either speed.
    #[test]
    fn a_stat_read_in_double_speed_sees_the_ppu_a_dot_earlier() {
        let reads: [fn(&mut Machine, u16) -> u8; 2] = [Machine::read, Machine::read_stepping];
        for (double_speed, first_mode_0) in [(false, 252), (true, 254)] {
            for read in reads {
                let mut m = cgb();
                m.store(0xFF43, 3);
                m.set_double_speed(double_speed);
                while m.ppu.read(0xFF44) != 1 || m.ppu.line_dot() != 0 {
                    m.tick();
                }
                let line = m.dots;
                while read(&mut m, 0xFF41) & 3 != 0 {}
                assert_eq!(m.dots - line, first_mode_0, "double={double_speed}");
            }
        }
    }

    // Setting LYC to the line being drawn raises LY=LYC's interrupt as the write lands.
    #[test]
    fn an_lyc_write_lands_a_cycle_later_on_a_cgb_at_normal_speed() {
        // In double speed the write starts two dots past the comparator's own dot.
        for (model, double_speed, cycles_later) in [
            (Chip::Dmg, false, 0),
            (Chip::Cgb, false, 1),
            (Chip::Cgb, true, 0),
        ] {
            let mut m = Machine::post_boot(model, None);
            m.set_double_speed(double_speed);
            m.store(0xFF45, 0xFF);
            m.store(0xFF41, 0x40);
            while m.ppu.read(0xFF41) & 3 != 3 || m.ppu.line_dot() < 80 {
                m.tick();
            }
            if double_speed {
                m.tick();
            }
            m.store(0xFF0F, 0);
            m.write(0xFF45, m.ppu.read(0xFF44));
            for _ in 0..cycles_later {
                assert_eq!(m.interrupt_flags & INT_STAT, 0, "{model:?}");
                m.tick();
            }
            assert_ne!(
                m.interrupt_flags & INT_STAT,
                0,
                "{model:?} double={double_speed}"
            );
        }
    }

    // After a speed round trip a cycle can end on dot 453, the last that finds mode 2's source up.
    #[test]
    fn a_cgb_s_stat_write_lands_with_the_next_cycle_s_first_dot_out_of_step_too() {
        let mut m = cgb();
        for _ in 0..2 {
            m.speed_armed = true;
            m.stop();
        }
        while m.ppu.read(0xFF44) != 2 || m.ppu.line_dot() != 449 {
            m.tick();
        }
        m.store(0xFF0F, 0);
        m.write(0xFF41, 0x20);
        assert_eq!(m.interrupt_flags & INT_STAT, 0);
        m.tick();
        assert_ne!(m.interrupt_flags & INT_STAT, 0);
    }

    // After a speed round trip the write comes a dot off the comparator's clock.
    #[test]
    fn an_lyc_write_out_of_step_waits_for_the_comparator_s_dot_only() {
        let mut m = cgb();
        for _ in 0..2 {
            m.speed_armed = true;
            m.stop();
        }
        m.store(0xFF45, 0xFF);
        m.store(0xFF41, 0x40);
        while m.ppu.read(0xFF41) & 3 != 3 || m.ppu.line_dot() < 80 {
            m.tick();
        }
        m.store(0xFF0F, 0);
        m.write(0xFF45, m.ppu.read(0xFF44));
        assert_eq!(m.interrupt_flags & INT_STAT, 0);
        m.tick();
        assert_ne!(m.interrupt_flags & INT_STAT, 0);
    }

    // Enabling mode 0's interrupt during HBlank raises it as the write lands.
    #[test]
    fn a_stat_write_lands_a_cycle_later_on_a_cgb_at_normal_speed() {
        for (model, double_speed, lands_in_its_cycle) in [
            (Chip::Dmg, false, true),
            (Chip::Cgb, false, false),
            (Chip::Cgb, true, true),
        ] {
            let mut m = Machine::post_boot(model, None);
            m.set_double_speed(double_speed);
            for mode in [3, 0] {
                while m.ppu.read(0xFF41) & 3 != mode {
                    m.tick();
                }
            }
            m.store(0xFF0F, 0);
            m.write(0xFF41, 0x08);
            let raised = m.interrupt_flags & INT_STAT != 0;
            assert_eq!(
                raised, lands_in_its_cycle,
                "{model:?} double={double_speed}"
            );
            m.tick();
            assert_ne!(m.interrupt_flags & INT_STAT, 0);
        }
    }

    // With SCX=3 mode 0's interrupt rises on a dot that ends an M-cycle.
    #[test]
    fn an_interrupt_raised_on_a_cycles_last_dot_misses_that_cycles_read_of_if() {
        let mut m = Machine::post_boot(Chip::Dmg, None);
        m.store(0xFF43, 3);
        m.store(0xFF41, 0x08);
        m.store(0xFF0F, 0);
        let mut read = m.read(0xFF0F);
        while m.interrupt_flags & INT_STAT == 0 {
            read = m.read(0xFF0F);
        }
        assert_eq!(read & INT_STAT, 0);
        assert_eq!(m.load(0xFF0F) & INT_STAT, INT_STAT);
        assert_eq!(m.read(0xFF0F) & INT_STAT, INT_STAT);
    }

    // Mode 0's interrupt rises on a cycle's third dot with SCX=2 and on its fourth with SCX=3.
    // The halted sample of the cycle after has both on a DMG and only the first on a CGB.
    #[test]
    fn a_halted_cgb_samples_two_dots_ahead_of_a_halted_dmg() {
        for (model, scx, sampled) in [
            (Chip::Dmg, 2, INT_STAT),
            (Chip::Dmg, 3, INT_STAT),
            (Chip::Cgb, 2, INT_STAT),
            (Chip::Cgb, 3, 0),
        ] {
            let mut m = Machine::post_boot(model, None);
            m.store(0xFF43, scx);
            m.store(0xFF41, 0x08);
            m.store(0xFF0F, 0);
            while m.interrupt_flags & INT_STAT == 0 {
                m.tick();
            }
            m.tick();
            assert_eq!(m.halt_sample & INT_STAT, sampled, "{model:?} SCX={scx}");
        }
    }

    // TIMA overflowing with the fastest clock: the cycle its interrupt rises in.
    fn overflowing() -> (Machine, u32) {
        let start = || {
            let mut m = Machine::post_boot(Chip::Dmg, None);
            m.store(0xFF05, 0xFF);
            m.store(0xFF07, 0x05);
            m.store(0xFF0F, 0);
            m
        };
        let mut probe = start();
        let mut cycles = 0;
        while probe.load(0xFF0F) & INT_TIMER == 0 {
            probe.tick();
            cycles += 1;
        }
        (start(), cycles)
    }

    #[test]
    fn a_timer_interrupt_rises_between_the_halted_and_the_running_cpus_samples() {
        let (mut m, cycles) = overflowing();
        for _ in 0..cycles {
            m.tick();
        }
        assert_eq!(m.halt_sample & INT_TIMER, 0);
        assert_eq!(m.fetch_sample & INT_TIMER, INT_TIMER);
    }

    // The bit clears after the next cycle's first dot at normal speed, so mode 0's interrupt
    // rising on that dot goes with it, and ahead of the dot in double speed. The timer's
    // interrupt, a dot later, stays.
    #[test]
    fn an_acknowledge_lands_a_quarter_into_the_next_cycle() {
        let (_, cycles) = overflowing();
        for (ticks, kept) in [(0, 0), (cycles - 1, INT_TIMER)] {
            let (mut m, _) = overflowing();
            for _ in 0..ticks {
                m.tick();
            }
            m.store(0xFF0F, INT_TIMER);
            m.acknowledge_interrupt(INT_TIMER.trailing_zeros() as u8);
            assert_eq!(m.load(0xFF0F) & INT_TIMER, INT_TIMER);
            m.tick();
            assert_eq!(m.load(0xFF0F) & INT_TIMER, kept, "after {ticks} cycles");
        }
        for (double_speed, kept) in [(false, 0), (true, INT_STAT)] {
            let start = || {
                let mut m = cgb();
                m.set_double_speed(double_speed);
                m.store(0xFF41, 0x08);
                m.store(0xFF0F, 0);
                m
            };
            let mut probe = start();
            let mut rises_after = 0;
            while probe.interrupt_flags & INT_STAT == 0 {
                rises_after = probe.dots;
                probe.tick();
            }
            let mut m = start();
            while m.dots < rises_after {
                m.tick();
            }
            m.acknowledge_interrupt(INT_STAT.trailing_zeros() as u8);
            m.tick();
            assert_eq!(m.interrupt_flags & INT_STAT, kept, "double={double_speed}");
        }
    }

    #[test]
    fn a_timer_interrupt_rises_before_an_if_write_in_its_cycle() {
        for (early, kept) in [(0, 0), (1, INT_TIMER)] {
            let (mut m, cycles) = overflowing();
            for _ in 0..cycles - 1 - early {
                m.tick();
            }
            m.write(0xFF0F, 0);
            for _ in 0..early {
                m.tick();
            }
            assert_eq!(m.load(0xFF0F) & INT_TIMER, kept, "early={early}");
        }
    }

    #[test]
    fn pcm12_and_pcm34_read_the_channels_digital_outputs_on_a_cgb() {
        // The register is read in the cycles a game's instruction takes, the APU behind by then.
        let outputs = |mut m: Machine| {
            m.eager = false;
            for (addr, value) in [
                (0xFF26, 0x00),
                (0xFF26, 0x80),
                (0xFF11, 0xC0),
                (0xFF12, 0xA0),
                (0xFF13, 0x00),
                (0xFF14, 0x87),
                (0xFF16, 0xC0),
                (0xFF17, 0x50),
                (0xFF18, 0x00),
                (0xFF19, 0x87),
                (0xFF1A, 0x80),
                (0xFF1C, 0x20),
                (0xFF21, 0x70),
                (0xFF23, 0x80),
            ] {
                m.write(addr, value);
            }
            for addr in 0xFF30..=0xFF3F {
                m.store(addr, 0x99);
            }
            m.write(0xFF1D, 0x00);
            m.write(0xFF1E, 0x87);
            // Past the pulses' first step and the wave's first fetch.
            (0..300).for_each(|_| m.tick());
            let pulses = m.read(0xFF76);
            // The noise puts out its volume at some point.
            let mut seen = 0;
            for _ in 0..200 {
                seen |= m.read(0xFF77);
            }
            m.write(0xFF76, 0xFF);
            (pulses, seen)
        };
        assert_eq!(outputs(cgb()), (0x5A, 0x79));
        assert_eq!(outputs(Machine::post_boot(Chip::Dmg, None)), (0xFF, 0xFF));
    }

    #[test]
    fn svbk_banks_d000_and_reads_zero_as_one() {
        let mut m = cgb();
        m.store(0xFF70, 2);
        m.store(0xD000, 0x22);
        m.store(0xFF70, 3);
        m.store(0xD000, 0x33);
        m.store(0xFF70, 0);
        assert_eq!((m.load(0xFF70), m.load(0xD000)), (0xF9, 0x00));
        m.store(0xFF70, 2);
        assert_eq!((m.load(0xD000), m.load(0xF000)), (0x22, 0x22));
    }

    #[test]
    fn a_cheat_picks_a_work_ram_bank_as_svbk_does() {
        for (bank, picked) in [(0, 1), (7, 7), (8, 1), (0xFF, 7)] {
            let mut m = cgb();
            m.poke(Bank::Work(bank), 0xD123, 0x5A);
            m.store(0xFF70, picked);
            assert_eq!(m.load(0xD123), 0x5A, "bank {bank}");
        }
    }

    #[test]
    fn general_dma_copies_into_the_selected_vram_bank() {
        let mut m = cgb();
        for i in 0..0x20 {
            m.store(0xC100 + i, i as u8 + 1);
        }
        m.store(0xFF4F, 1);
        point_hdma(&mut m, 0xC100, 0x8800);
        general_dma(&mut m, 2);
        assert_eq!(m.load(0xFF55), 0xFF);
        assert_eq!((m.ppu.vram()[0x2800], m.ppu.vram()[0x281F]), (1, 0x20));
        assert_eq!(m.ppu.vram()[0x0800], 0);
    }

    #[test]
    fn a_vram_dma_reads_ff_from_vram_and_past_work_ram() {
        for source in [0x9000, 0xE000, 0xFE00, 0xFF80] {
            let mut m = cgb();
            m.store(source, 0x12);
            m.ppu.write_vram(0, 0x34);
            point_hdma(&mut m, source, 0x8000);
            general_dma(&mut m, 1);
            assert_eq!(m.ppu.vram()[0], 0xFF, "{source:04x}");
        }
    }

    // Two blocks to the last sixteen bytes of VRAM, with the destination's high bits differing.
    #[test]
    fn a_vram_dma_s_destination_wraps_in_vram_and_ends_past_ffff() {
        let second_block = |destination: u16| {
            let mut m = cgb();
            m.store(0xC010, 0xCD);
            point_hdma(&mut m, 0xC000, destination);
            general_dma(&mut m, 2);
            m.ppu.vram()[0]
        };
        assert_eq!(
            [0x9FF0, 0xDFF0, 0xFFF0].map(second_block),
            [0xCD, 0xCD, 0x00]
        );
    }

    #[test]
    fn a_vram_dma_takes_a_cycle_to_start() {
        let mut m = cgb();
        point_hdma(&mut m, 0xC000, 0x8000);
        let before = m.dots;
        general_dma(&mut m, 2);
        // The fetch, the cycle to start, two blocks and the cycle they ran ahead of.
        assert_eq!(
            m.dots - before,
            (1 + 1 + 2 * HDMA_BLOCK_CYCLES as u64 + 1) * 4
        );
        while m.ppu.read(0xFF41) & 3 != 2 {
            nop(&mut m);
        }
        m.store(0xFF55, 0x80);
        let before = m.dots;
        for _ in 0..114 {
            nop(&mut m);
        }
        assert_eq!(m.dots - before, (114 + 1 + HDMA_BLOCK_CYCLES as u64) * 4);
    }

    // FF55 is written so many cycles after HBlank DMA is set up for one block; the first write
    // that takes more than its own cycle is the one whose cycle sets the block off.
    #[test]
    fn a_write_stopping_hblank_dma_as_its_last_block_starts_starts_no_general_one() {
        let written = |cycles: u32| {
            let mut m = cgb();
            point_hdma(&mut m, 0xC000, 0x8000);
            while m.ppu.read(0xFF41) & 3 != 2 {
                nop(&mut m);
            }
            m.store(0xFF55, 0x80);
            for _ in 0..cycles {
                nop(&mut m);
            }
            let before = m.dots;
            m.write(0xFF55, 0x00);
            ((m.dots - before) / 4, m.load(0xFF55))
        };
        let stalled = (0..114).map(written).find(|&(cycles, _)| cycles > 1);
        assert_eq!(stalled, Some((1 + 1 + HDMA_BLOCK_CYCLES as u64, 0xFF)));
    }

    // HBlank DMA of so many blocks from $C000, set up as line 1's mode 2 starts.
    fn hblank_dma_at_line_start(blocks: u8) -> Machine {
        let mut m = cgb();
        m.store(0xC000, 0xAB);
        m.store(0xC010, 0xCD);
        point_hdma(&mut m, 0xC000, 0x8000);
        while m.ppu.read(0xFF44) != 1 || m.ppu.line_dot() != 0 {
            nop(&mut m);
        }
        m.store(0xFF55, 0x80 | (blocks - 1));
        m
    }

    #[test]
    fn an_hblank_dma_block_starts_after_the_cycle_it_is_asked_for_in() {
        // STAT shows mode 0 from dot 249 + SCX and the block is asked for two dots on.
        for (scx, asked_in_cycle_to) in [(1, 252), (2, 256)] {
            let mut m = hblank_dma_at_line_start(1);
            m.store(0xFF43, scx);
            while !m.hdma.due {
                nop(&mut m);
            }
            assert_eq!(m.ppu.line_dot(), asked_in_cycle_to);
        }
        let mut m = hblank_dma_at_line_start(1);
        while !m.hdma.due {
            nop(&mut m);
        }
        assert_eq!((m.ppu.line_dot(), m.ppu.vram()[0]), (252, 0));
        let before = m.dots;
        assert_eq!(m.read(0x8000), 0xAB);
        assert_eq!(m.dots - before, (1 + 1 + HDMA_BLOCK_CYCLES as u64) * 4);
    }

    // A block that runs past the line's end comes ahead of a double speed read of LY.
    #[test]
    fn a_read_behind_an_hblank_dma_block_is_taken_in_its_own_cycle() {
        let mut m = cgb();
        m.set_double_speed(true);
        point_hdma(&mut m, 0xC000, 0x8000);
        while m.ppu.read(0xFF44) != 1 || m.ppu.line_dot() != 420 {
            nop(&mut m);
        }
        m.store(0xFF55, 0x80);
        nop(&mut m);
        assert!(m.hdma.due);
        assert_eq!(m.read(0xFF44), 2);
    }

    #[test]
    fn hblank_dma_takes_an_lcd_that_is_off_for_one_long_hblank() {
        let mut m = cgb();
        m.store(0xC000, 0xAB);
        m.store(0xC010, 0xCD);
        point_hdma(&mut m, 0xC000, 0x8000);
        while m.ppu.read(0xFF41) & 3 != 1 {
            m.tick();
        }
        m.store(0xFF40, 0x11);
        m.store(0xFF55, 0x81);
        for _ in 0..300 {
            nop(&mut m);
        }
        assert_eq!((m.ppu.vram()[0], m.ppu.vram()[0x10]), (0xAB, 0x00));
    }

    #[test]
    fn hblank_dma_waits_for_the_cpu_to_fetch_an_opcode() {
        let mut m = hblank_dma_at_line_start(1);
        while m.ppu.line_dot() < 300 {
            m.tick();
        }
        assert!(!m.hdma.due && m.ppu.vram()[0] == 0);
        nop(&mut m);
        assert!(m.hdma.due);
        m.tick();
        assert_eq!(m.ppu.vram()[0], 0xAB);
    }

    // An armed STOP with INC A after it; A after the step and the dots it took.
    fn stop_then_inc_a(m: &mut Machine) -> (u8, u64) {
        m.store(0xD000, 0x10);
        m.store(0xD001, 0x3C);
        m.speed_armed = true;
        let mut cpu = crate::cpu::Cpu::new();
        cpu.regs.pc = 0xD000;
        cpu.regs.a = 0;
        let dots = m.dots;
        cpu.step(m);
        assert_eq!(cpu.regs.pc, 0xD002);
        (cpu.regs.a, m.dots - dots)
    }

    // HALT is fetched from a dot of line 1 with INC A after it; the block is asked for in the
    // cycle to dot 252 and the CPU wakes in line 2's mode 2.
    #[test]
    fn a_block_halt_s_second_fetch_finds_waits_for_the_cpu_to_wake() {
        let halted = |dot: u16, ime: bool| {
            let mut m = hblank_dma_at_line_start(1);
            m.store(0xFF43, 1);
            m.store(0xD000, 0x76);
            m.store(0xD001, 0x3C);
            m.store(0xFFFF, 0x04);
            while m.ppu.line_dot() != dot {
                nop(&mut m);
            }
            let mut cpu = crate::cpu::Cpu::new();
            cpu.regs.pc = 0xD000;
            cpu.regs.sp = 0xDFFF;
            cpu.regs.a = 0;
            cpu.ime = ime;
            while m.ppu.read(0xFF44) != 2 || m.ppu.line_dot() < 60 {
                cpu.step(&mut m);
            }
            let copied_halted = m.ppu.vram()[0] == 0xAB;
            // A halted CPU wakes in the cycle after the one that raises the interrupt.
            m.settle();
            m.interrupt_flags |= 0x04;
            cpu.step(&mut m);
            let dots = m.dots;
            cpu.step(&mut m);
            let waking = (m.dots - dots, m.ppu.vram()[0] == 0xAB, cpu.regs.a);
            cpu.step(&mut m);
            (copied_halted, waking, cpu.regs.a, cpu.regs.pc)
        };
        let halted_from = |dot: u16| halted(dot, false);
        assert_eq!(halted_from(240), (false, (4, false, 1), 1, 0xD003));
        // The block follows the waking cycle, then the opcode HALT fetched with PC held on it.
        assert_eq!(halted_from(244), (false, (4 + 32, true, 1), 2, 0xD002));
        assert_eq!(halted_from(248), (true, (4, true, 1), 1, 0xD003));
        // With IME set that opcode still runs first, and the dispatch follows it.
        assert_eq!(halted(244, true), (false, (4 + 32, true, 1), 1, 0x50));
    }

    // The CPU wakes in the cycle to a dot of line 2, whose HBlank is asked for from dot 251.
    #[test]
    fn an_hblank_that_begins_under_a_block_asks_for_no_other() {
        let blocks_left = |woken_to: u16| {
            let mut m = hblank_dma_at_line_start(3);
            m.store(0xFF43, 1);
            while m.ppu.line_dot() != 248 {
                nop(&mut m);
            }
            nop(&mut m);
            assert!(m.vram_dma_due());
            m.idle_halting();
            while m.ppu.read(0xFF44) != 2 || m.ppu.line_dot() != woken_to - 8 {
                m.idle_halted();
            }
            m.store(0xFFFF, 0x04);
            m.interrupt_flags |= 0x04;
            m.idle_halted();
            m.idle_halted();
            m.run_held_vram_dma();
            for _ in 0..4 {
                nop(&mut m);
            }
            m.load(0xFF55) + 1
        };
        // Woken to dot 216 the block ends on dot 248 and line 2's HBlank gets its own.
        assert_eq!([216, 220].map(blocks_left), [1, 2]);
    }

    #[test]
    fn a_speed_switch_drops_the_byte_after_stop() {
        let stall = SPEED_SWITCH_CYCLES as u64 * 2;
        assert_eq!(stop_then_inc_a(&mut cgb()), (0, 8 + stall));
    }

    // STOP is fetched from a dot of line 1; the block is asked for in the cycle to dot 252.
    #[test]
    fn a_block_stop_s_second_fetch_finds_ends_the_transfer_after_the_switch_to_double_speed() {
        let stopped_from = |dot: u16| {
            let mut m = hblank_dma_at_line_start(2);
            m.store(0xC001, 0xEF);
            m.store(0xFF43, 1);
            while m.ppu.line_dot() != dot {
                nop(&mut m);
            }
            let (a, dots) = stop_then_inc_a(&mut m);
            let stall = SPEED_SWITCH_CYCLES as u64 * 2;
            let copied = [m.ppu.vram()[0], m.ppu.vram()[1]];
            (a, dots - 8 - stall, m.load(0xFF55), copied)
        };
        assert_eq!(stopped_from(240), (0, 0, 0x01, [0, 0]));
        // The opcode fetched runs a cycle after the stall; one byte is copied, no block counted.
        assert_eq!(stopped_from(244), (1, 2, 0x81, [0xAB, 0]));
        // STOP's own fetch finds it: the block runs ahead of the second fetch.
        assert_eq!(stopped_from(248), (0, 36, 0x00, [0xAB, 0xEF]));
    }

    #[test]
    fn a_block_stop_s_second_fetch_finds_runs_after_the_switch_from_double_speed() {
        let double_speed = || {
            let mut m = cgb();
            m.speed_armed = true;
            m.stop();
            m.store(0xC000, 0xAB);
            point_hdma(&mut m, 0xC000, 0x8000);
            while m.ppu.read(0xFF44) != 1 {
                nop(&mut m);
            }
            m.store(0xFF55, 0x80);
            m
        };
        let mut m = double_speed();
        while !m.hdma.due {
            nop(&mut m);
        }
        let asked_in_cycle_to = m.ppu.line_dot();
        let mut m = double_speed();
        while m.ppu.line_dot() != asked_in_cycle_to - 4 {
            nop(&mut m);
        }
        assert_eq!(stop_then_inc_a(&mut m).0, 1);
        assert_eq!((m.load(0xFF55), m.ppu.vram()[0]), (0x00, 0));
        let dots = m.dots;
        nop(&mut m);
        assert_eq!((m.load(0xFF55), m.ppu.vram()[0]), (0xFF, 0xAB));
        assert_eq!(m.dots - dots, 9 * 4 + 4);
    }

    #[test]
    fn hblank_dma_switched_on_again_forgets_the_hblank_its_last_block_ran_in() {
        let mut m = hblank_dma_at_line_start(1);
        while m.ppu.vram()[0] != 0xAB {
            nop(&mut m);
        }
        while m.ppu.read(0xFF44) != 3 || m.ppu.line_dot() != 400 {
            nop(&mut m);
        }
        m.store(0xFF55, 0x80);
        nop(&mut m);
        nop(&mut m);
        assert_eq!(m.ppu.vram()[0x10], 0xCD);
    }

    // The CPU halts in line 1's mode 2 and wakes in the cycle to dot 300 of its HBlank.
    #[test]
    fn hblank_dma_finds_an_hblank_the_cpu_wakes_in() {
        let mut m = hblank_dma_at_line_start(1);
        m.store(0xD000, 0x76);
        m.store(0xFFFF, 0x04);
        let mut cpu = crate::cpu::Cpu::new();
        cpu.regs.pc = 0xD000;
        while m.ppu.line_dot() != 292 {
            cpu.step(&mut m);
        }
        m.settle();
        m.interrupt_flags |= 0x04;
        cpu.step(&mut m);
        cpu.step(&mut m);
        assert_eq!(
            (m.ppu.line_dot(), m.ppu.vram()[0], m.hdma.due),
            (300, 0, true)
        );
        cpu.step(&mut m);
        assert_eq!(m.ppu.vram()[0], 0xAB);
    }

    // Where the machine settles between a dispatch and the cycle after it, as a frame's end
    // can, an acknowledge taken ahead reads as one still to land.
    #[test]
    fn an_acknowledge_taken_ahead_settles_as_one_still_to_land() {
        let settled = |ahead: bool| {
            let mut m = cgb();
            m.interrupt_flags |= INT_STAT;
            m.settle();
            m.eager = false;
            if ahead {
                m.tick();
                assert!(m.quiet > 0, "no quiet cycles to take it in");
            } else {
                m.tick_cpu_clocked();
            }
            m.acknowledge_interrupt(1);
            m.settle();
            (
                m.interrupt_flags,
                m.acknowledged,
                m.halt_sample,
                m.fetch_sample,
            )
        };
        assert_eq!(settled(true), settled(false));
        assert_eq!(settled(true).1, INT_STAT);
    }

    // OAM DMA's bytes passed together in quiet cycles leave what they do one cycle at a time,
    // whatever the CPU does among them.
    #[test]
    fn oam_dma_s_cycles_passed_quietly_move_the_bytes_each_alone_does() {
        let after = |quietly: bool, model: Chip, source: u8, fast: bool, act: u8, cycles: u32| {
            let mut m = Machine::post_boot(model, None);
            m.double_speed = fast;
            for offset in 0..DMA_LENGTH as u16 {
                m.store(0xC100 + offset, (offset as u8).wrapping_mul(7) ^ 0x5A);
            }
            m.settle();
            m.eager = false;
            m.write(0xFF46, source);
            let (mut quiet, mut seen) = (0, 0);
            for cycle in 0..cycles {
                match (cycle == 60, act) {
                    (true, 1) => seen = m.read(0xC105),
                    (true, 2) => m.write(0xC1F0, 0x77),
                    (true, 3) => seen = m.read(0xFF90),
                    (true, 4) => m.idle_halted(),
                    // What a state loaded here goes through.
                    (true, 5) => m.map_pages(),
                    _ if quietly => m.tick(),
                    _ => m.tick_cpu_clocked(),
                }
                quiet += u32::from(m.quiet > 0);
            }
            m.settle();
            let dma = m.dma.as_ref().map(|dma| (dma.index, dma.value, dma.moved));
            let state = (
                m.ppu.oam.to_vec(),
                m.dots,
                dma,
                m.dma_byte,
                m.dma_held,
                seen,
            );
            (state, quiet, m.pages[0xC] == UNMAPPED)
        };
        let machines = [
            (Chip::Cgb, 0xC1, false),
            (Chip::Cgb, 0xC1, true),
            (Chip::Cgb, 0xE1, false),
            (Chip::Dmg, 0xC1, false),
            (Chip::Dmg, 0xE1, false),
        ];
        for (model, source, fast) in machines {
            for act in 0..=5 {
                for cycles in [1, 2, 3, 50, 61, 100, 161, 162, 163, 170] {
                    let quiet = after(true, model, source, fast, act, cycles);
                    let slow = after(false, model, source, fast, act, cycles);
                    let case = format!("{model:?} from {source:#04x}, act {act}, {cycles} cycles");
                    assert_eq!(quiet.0, slow.0, "{case}");
                    assert_eq!(quiet.2, quiet.0.2.is_some(), "{case}");
                }
            }
            let run = |quietly| after(quietly, model, source, fast, 0, 100).1;
            assert!(run(true) > 90 && run(false) == 0);
        }
    }

    // Mode 0's request counted on among quiet cycles shows in the CPU's samples of IF in the
    // cycle it does ticked to, taken or not, and leaves the machine as that does.
    #[test]
    fn mode_0_s_request_counted_on_reaches_the_cpu_as_one_ticked_to_does() {
        use crate::state::Snapshot;
        type Run = (u32, u32, u32);
        let after = |quietly: bool, (model, fast): (Chip, bool), setup: [u8; 7], run: Run| {
            let [scx, lcdc, wy, wx, ie, asleep, gone] = setup;
            let (skew, delay, pause) = run;
            let mut m = Machine::post_boot(model, None);
            m.set_double_speed(fast);
            for (addr, value) in [(0xFF43, scx), (0xFF4A, wy), (0xFF4B, wx), (0xFF40, lcdc)] {
                m.store(addr, value);
            }
            m.store(0xFF41, 0x08);
            // An object on some of the lines to come, and one off the screen's left on others.
            m.ppu.oam[..8].copy_from_slice(&[22, 50, 0, 0, 27, 0, 0, 0]);
            // One on the first line that may leave OAM once the scan has taken it.
            m.ppu.oam[8..10].copy_from_slice(&[19 * gone, 60]);
            // And one the scan comes to late, on the lines the run starts in unless that one is.
            m.ppu.oam[120..122].copy_from_slice(&[19 + 8 * gone, 100]);
            m.ppu.oam_changed();
            m.ie = ie;
            while m.ppu.read(0xFF44) != 3 {
                m.tick_cpu_clocked();
            }
            for _ in 0..skew << u32::from(fast) {
                m.tick_cpu_clocked();
            }
            (m.interrupt_flags, m.halt_sample, m.fetch_sample) = (0, 0, 0);
            m.ppu.oam[8] = 0;
            m.ppu.oam_changed();
            m.settle();
            m.eager = !quietly;
            let (mut seen, mut rises, mut due) = (Vec::new(), 0, 0);
            for cycle in 0..1000 << u32::from(fast) {
                let shown = m.pending_interrupts();
                let sleeps = asleep != 0 && m.interrupts_at_halt() == 0;
                if sleeps {
                    m.idle_halted();
                    seen.push((m.pending_interrupts(), m.interrupts_at_halt(), 0));
                } else {
                    m.tick();
                    seen.push((
                        m.pending_interrupts(),
                        m.interrupts_at_fetch(),
                        m.flags_at_fetch(),
                    ));
                }
                rises += u32::from(m.risen.is_some());
                // The run may end, and what reads the machine then settle it, after any cycle:
                // the request's own, or whichever comes.
                match pause {
                    1 if m.pending_interrupts() & !shown != 0 => m.settle(),
                    2 if cycle % 9 == 8 => m.settle(),
                    _ => {}
                }
                // A dispatch acknowledges it in the cycle it shows or some cycles on.
                if due == 0 && !sleeps && m.interrupts_at_fetch() & INT_STAT != 0 {
                    due = delay + 1;
                }
                if due == 1 {
                    m.acknowledge_interrupt(1);
                }
                due = due.saturating_sub(1);
            }
            m.settle();
            m.ppu.settle_drawing();
            let mut state = Vec::new();
            m.save_to(&mut state);
            ((seen, state), rises)
        };
        let machines = [(Chip::Dmg, false), (Chip::Cgb, false), (Chip::Cgb, true)];
        // No window, one whose line never comes, and ones on the screen, the last from the run's
        // fourth line on.
        let windows = [
            (0x93, 0, 7),
            (0xB3, 144, 7),
            (0xB3, 144, 87),
            (0xB3, 0, 87),
            (0xB3, 0, 7),
            (0xB3, 6, 7),
        ];
        for machine in machines {
            for case in 0..16 * windows.len() {
                let (lcdc, wy, wx) = windows[case % windows.len()];
                let [scx, ie, asleep, gone] =
                    [0, 1, 2, 3].map(|bit| (case / windows.len()) as u8 >> bit & 1);
                let setup = [5 * scx, lcdc, wy, wx, 2 - ie, asleep, gone];
                for (at, skew) in [0, 1, 2, 3, 20, 41, 62, 95].into_iter().enumerate() {
                    let run = (skew, (case + at) as u32 % 5, (case / 5 + at) as u32 % 3);
                    let quiet = after(true, machine, setup, run);
                    let slow = after(false, machine, setup, run);
                    let case = format!("{machine:?}, {setup:02x?}, {run:?}");
                    assert!(quiet.0 == slow.0, "{case}");
                    assert_eq!(slow.1, 0, "{case}");
                    assert!(quiet.1 >= 4 || wy < 144, "{case}: {} foreseen", quiet.1);
                }
            }
        }
    }

    // A scroll written between two lines' pixels lands as one written cycle by cycle does, and
    // the quiet cycles go on past it.
    #[test]
    fn a_scroll_write_between_lines_leaves_the_quiet_cycles_running() {
        let after = |quietly: bool| {
            let mut m = cgb();
            while !m.ppu.idle_between_lines(16, false) {
                m.tick_cpu_clocked();
            }
            m.settle();
            m.eager = false;
            if quietly {
                m.tick();
            } else {
                m.tick_cpu_clocked();
            }
            assert_eq!(m.quiet > 0, quietly);
            m.write(0xFF43, 0x35);
            let still_quiet = m.quiet > 0;
            m.tick();
            let read = m.ppu.read(0xFF43);
            m.settle();
            ((read, m.dots, m.interrupt_flags, m.ppu_write), still_quiet)
        };
        let (quiet, slow) = (after(true), after(false));
        assert_eq!(quiet.0, slow.0);
        assert_eq!(quiet.0.0, 0x35);
        assert!(quiet.1 && !slow.1);
    }

    // A scroll written in a quiet cycle of the scan or of mode 3's first dots leaves the machine
    // as one written cycle by cycle does, and the scan's quiet cycles go on past it.
    #[test]
    fn a_scroll_write_around_the_scan_s_end_lands_as_one_ticked_to_does() {
        use crate::state::Snapshot;
        let after =
            |quietly: bool, (model, fast, odd): (Chip, bool, bool), write: [u8; 3], skew: u32| {
                let [addr, before, value] = write;
                let mut m = Machine::post_boot(model, None);
                // A cycle at the other speed puts the lines' dots two off the cycles' own.
                m.set_double_speed(!fast && odd);
                m.tick_cpu_clocked();
                m.set_double_speed(fast);
                m.store(0xFF00 | addr as u16, before);
                m.store(0xFF41, 0x08);
                while m.ppu.read(0xFF44) != 3 {
                    m.tick_cpu_clocked();
                }
                for _ in 0..skew {
                    m.tick_cpu_clocked();
                }
                m.settle();
                m.eager = !quietly;
                m.tick();
                m.write(0xFF00 | addr as u16, value);
                let still_quiet = m.quiet > 0;
                for _ in 0..300 {
                    m.tick();
                }
                m.settle();
                m.ppu.settle_drawing();
                let mut state = Vec::new();
                m.save_to(&mut state);
                (state, still_quiet)
            };
        let machines = [
            (Chip::Dmg, false, false),
            (Chip::Cgb, false, false),
            (Chip::Cgb, false, true),
            (Chip::Cgb, true, false),
        ];
        let writes = [[0x43, 0, 5], [0x43, 5, 0], [0x43, 3, 0x5C], [0x42, 0, 9]];
        for machine in machines {
            for write in writes {
                for skew in 0..60 {
                    let (quiet, slow) = (
                        after(true, machine, write, skew),
                        after(false, machine, write, skew),
                    );
                    assert!(quiet.0 == slow.0, "{machine:?}, {write:02x?}, skew {skew}");
                    assert!(!slow.1);
                }
                assert!(
                    after(true, machine, write, 4).1,
                    "{machine:?}, {write:02x?}"
                );
            }
        }
    }

    // A joypad select written in a quiet cycle raises what one written cycle by cycle does,
    // and ends the quiet cycles only if it pulls a line low.
    #[test]
    fn a_joypad_select_in_a_quiet_cycle_reads_and_interrupts_as_any_other() {
        let after = |quietly: bool, select: u8| {
            let mut m = cgb();
            m.store(0xFF00, 0x30);
            m.set_buttons(Buttons {
                a: true,
                ..Buttons::default()
            });
            m.interrupt_flags &= !INT_JOYPAD;
            m.settle();
            m.eager = false;
            if quietly {
                m.tick();
            } else {
                m.tick_cpu_clocked();
            }
            assert_eq!(m.quiet > 0, quietly);
            m.write(0xFF00, select);
            let still_quiet = m.quiet > 0;
            let read = m.read(0xFF00);
            m.settle();
            ((m.interrupt_flags & INT_JOYPAD, read, m.dots), still_quiet)
        };
        for (select, falls) in [(0x10, true), (0x20, false), (0x00, true), (0x30, false)] {
            let (quiet, slow) = (after(true, select), after(false, select));
            assert_eq!(quiet.0, slow.0, "select {select:#04x}");
            assert_eq!(quiet.0.0 != 0, falls, "select {select:#04x}");
            assert_eq!(quiet.1, !falls, "select {select:#04x}");
        }
    }

    // Quiet cycles begun with the CPU running end where the line's HBlank begins; asleep, the
    // CPU counts on more than a line of them.
    #[test]
    fn a_sleeping_cpu_s_quiet_cycles_outlast_an_hblank_hblank_dma_waits_for() {
        let cycles = |asleep: bool| {
            let mut m = hblank_dma_at_line_start(2);
            nop(&mut m);
            nop(&mut m);
            m.settle();
            m.eager = false;
            if asleep {
                m.idle_halted();
            } else {
                m.tick();
            }
            m.quiet
        };
        let line = 456 / 4;
        assert!(
            cycles(false) < line && cycles(true) > line,
            "{:?}",
            [false, true].map(cycles)
        );
    }

    // FF55 is written in the cycle ending on a dot of line 1's HBlank.
    #[test]
    fn hblank_dma_switched_on_in_an_hblank_finds_it_a_cycle_on() {
        let copied = |dot: u16| {
            let mut m = cgb();
            m.store(0xC000, 0xAB);
            point_hdma(&mut m, 0xC000, 0x8000);
            while m.ppu.read(0xFF44) != 1 || m.ppu.line_dot() != dot {
                nop(&mut m);
            }
            m.store(0xFF55, 0x80);
            nop(&mut m);
            nop(&mut m);
            m.ppu.vram()[0] == 0xAB
        };
        // It looks as the next cycle ends, when the HBlank must still be on.
        assert_eq!([400, 448, 452].map(copied), [true, true, false]);
    }

    // The CPU halts on a dot of line 1 past the first block, or of line 2, and wakes on line
    // 2's dot 300, in its HBlank.
    #[test]
    fn hblank_dma_stops_with_a_halted_cpu_and_looks_again_as_it_wakes() {
        let second_block = |halted_from: u16, halted_dots: u16| {
            let mut m = hblank_dma_at_line_start(2);
            while m.ppu.vram()[0] != 0xAB || m.ppu.line_dot() != halted_from {
                nop(&mut m);
            }
            for _ in 0..halted_dots / 4 {
                m.idle_halted();
            }
            assert_eq!(m.ppu.line_dot(), 300);
            let halted = m.ppu.vram()[0x10] == 0xCD;
            nop(&mut m);
            nop(&mut m);
            (halted, m.ppu.vram()[0x10] == 0xCD)
        };
        // Halted in line 1's HBlank, which lasts to dot 452, it finds nothing new on waking.
        assert_eq!(second_block(440, 456 - 440 + 300), (false, false));
        assert_eq!(second_block(452, 456 - 452 + 300), (false, false));
        assert_eq!(second_block(0, 300), (false, true));
        assert_eq!(second_block(40, 300 - 40), (false, true));
    }

    #[test]
    fn hblank_dma_copies_a_block_per_line_until_cancelled() {
        let mut m = cgb();
        while m.ppu.read(0xFF41) & 3 != 2 {
            nop(&mut m);
        }
        m.store(0xC000, 0xAB);
        m.store(0xC010, 0xCD);
        point_hdma(&mut m, 0xC000, 0x8000);
        m.store(0xFF55, 0x82);
        assert_eq!(m.load(0xFF55), 0x02);
        // One line is 114 M-cycles at normal speed.
        for _ in 0..114 {
            nop(&mut m);
        }
        assert_eq!((m.load(0xFF55), m.ppu.vram()[0]), (0x01, 0xAB));
        for _ in 0..114 {
            nop(&mut m);
        }
        assert_eq!((m.load(0xFF55), m.ppu.vram()[0x10]), (0x00, 0xCD));
        m.write(0xFF55, 0x05);
        assert_eq!(m.load(0xFF55), 0x85);
    }
    // LYC leaves 0 with the LCD off: switched on, line 0 does not match the LYC left behind.
    #[test]
    fn a_cgb_s_comparator_forgets_the_old_lyc_with_the_lcd_off() {
        let mut m = cgb();
        m.write(0xFF40, 0x11);
        m.write(0xFF41, 0x40);
        m.write(0xFF45, 0x40);
        m.tick();
        m.interrupt_flags = 0;
        m.write(0xFF40, 0x91);
        assert_eq!(m.interrupt_flags & INT_STAT, 0);
    }

    #[test]
    fn a_dmg_powers_on_with_ff_in_one_page_of_work_ram() {
        let read = |model, addr| Machine::post_boot(model, None).load(addr);
        let edges = [0xDDFF, 0xDE00, 0xDEFF, 0xDF00];
        assert_eq!(edges.map(|a| read(Chip::Dmg, a)), [0, 0xFF, 0xFF, 0]);
        assert_eq!(edges.map(|a| read(Chip::Cgb, a)), [0; 4]);
    }

    // A DMG's OAM after a CPU cycle that ends in line 1's fifth scan cycle.
    fn oam_after(cycle: impl FnOnce(&mut Machine)) -> Vec<u8> {
        let mut m = Machine::post_boot(Chip::Dmg, None);
        for (i, byte) in m.ppu.oam.iter_mut().enumerate() {
            *byte = ((i * 53 + 19) ^ (i >> 2)) as u8;
        }
        while m.ppu.read(0xFF44) != 1 {
            m.tick();
        }
        for _ in 0..3 {
            m.tick();
        }
        cycle(&mut m);
        m.ppu.oam.to_vec()
    }

    #[test]
    fn a_dmg_s_scan_is_corrupted_by_the_kind_of_cycle_on_oam_s_page() {
        let untouched = oam_after(|m| m.idle());
        let written = oam_after(|m| m.write(0xFE00, 0));
        let read = oam_after(|m| _ = m.read(0xFE00));
        let stepped = oam_after(|m| _ = m.read_stepping(0xFE00));
        assert!(![&written, &read, &stepped].contains(&&untouched));
        assert_ne!(written, read);
        assert_ne!(read, stepped);
        assert_ne!(stepped, written);
        assert_eq!(oam_after(|m| m.idle_at(0xFEFF)), written);
        assert_eq!(oam_after(|m| m.idle_at(0xFDFF)), untouched);
        assert_eq!(oam_after(|m| m.write(0xFF00, 0x30)), untouched);
        assert_eq!(oam_after(|m| _ = m.read_stepping(0xFF00)), untouched);
    }

    // A CGB after its boot ROM, with a cartridge whose header has this CGB flag.
    fn cgb_with_cartridge(flag: u8) -> Machine {
        let mut rom = vec![0; 0x8000];
        rom[0x143] = flag;
        rom[0x14D] = rom[0x134..0x14D]
            .iter()
            .fold(0u8, |sum, &byte| sum.wrapping_sub(byte).wrapping_sub(1));
        let cartridge = crate::cartridge::Cartridge::new(rom).unwrap();
        Machine::post_boot(Chip::Cgb, Some(Mbc::new(cartridge).unwrap()))
    }

    fn cgb_with_title(title: &[u8], licensee: u8) -> Machine {
        let mut rom = vec![0; 0x8000];
        rom[0x134..0x134 + title.len()].copy_from_slice(title);
        rom[0x14B] = licensee;
        rom[0x14D] = rom[0x134..0x14D]
            .iter()
            .fold(0u8, |sum, &byte| sum.wrapping_sub(byte).wrapping_sub(1));
        let cartridge = crate::cartridge::Cartridge::new(rom).unwrap();
        Machine::post_boot(Chip::Cgb, Some(Mbc::new(cartridge).unwrap()))
    }

    // BG palette 0's colours, then OBJ palette 0's and 1's, as the PPU holds them.
    fn compatibility_colours(m: &mut Machine) -> CompatibilityPalettes {
        let mut colours = [[0; 4]; 3];
        for (p, (index_addr, data_addr, first)) in
            [(0xFF68, 0xFF69, 0), (0xFF6A, 0xFF6B, 0), (0xFF6A, 0xFF6B, 8)].into_iter().enumerate()
        {
            for c in 0..4 {
                let byte = |m: &mut Machine, i: u8| {
                    m.ppu.write_palette(index_addr, first + c as u8 * 2 + i);
                    m.ppu.read_palette(data_addr) as u16
                };
                colours[p][c] = byte(m, 0) | byte(m, 1) << 8;
            }
        }
        colours
    }

    #[test]
    fn a_cgb_colours_a_game_boy_game_by_its_title() {
        let mut red = cgb_with_title(b"POKEMON RED", 0x01);
        assert_eq!(
            compatibility_colours(&mut red),
            compatibility::palettes_of(red.mbc.as_ref().unwrap().cartridge())
        );
        assert_eq!(compatibility_colours(&mut red)[0], [0x7FFF, 0x421F, 0x1CF2, 0x0000]);
        let mut unlicensed = cgb_with_title(b"POKEMON RED", 0x00);
        assert_eq!(compatibility_colours(&mut unlicensed), compatibility::DEFAULT);
    }

    #[test]
    fn a_game_boy_game_on_a_cgb_takes_a_held_choice_and_keeps_bcps_and_ocps() {
        let mut m = cgb_with_title(b"TETRIS", 0x01);
        let indexes = |m: &Machine| [0xFF68, 0xFF6A].map(|addr| m.ppu.read_palette(addr));
        let before = indexes(&m);
        let held = compatibility::Held::DownB.palettes();
        assert!(m.recolour_compatibility(&held));
        assert_eq!(indexes(&m), before);
        assert_eq!(compatibility_colours(&mut m), held);
        assert!(!cgb_with_cartridge(0x80).recolour_compatibility(&held));
        assert!(!Machine::post_boot(Chip::Dmg, None).recolour_compatibility(&held));
    }

    // cgb-acid-hell stores at $FEA0, then at $FEB8, and goes on only if the first byte changed.
    #[test]
    fn a_cgb_keeps_the_area_after_oam_at_addresses_without_bits_3_and_4() {
        let mut cgb = cgb_with_cartridge(0x80);
        cgb.store(0xFEA0, 0x55);
        cgb.store(0xFEB8, 0x44);
        cgb.store(0xFEA1, 0x66);
        cgb.store(0xFEFF, 0x77);
        let read = [0xFEA0, 0xFEA8, 0xFEB0, 0xFEA1, 0xFEC0, 0xFEE7, 0xFEFF].map(|at| cgb.load(at));
        assert_eq!(read, [0x44, 0x44, 0x44, 0x66, 0x00, 0x77, 0x77]);
        let mut dmg = Machine::post_boot(Chip::Dmg, None);
        dmg.store(0xFEA0, 0x55);
        assert_eq!(dmg.load(0xFEA0), 0x00);
    }

    #[test]
    fn a_cgb_leaves_the_logo_s_tiles_unmapped_and_its_palette_indexes() {
        for (flag, indexes) in [(0x00, [0xC8, 0xD0]), (0x80, [0xC0, 0xC1])] {
            let m = cgb_with_cartridge(flag);
            assert_ne!(m.ppu.vram()[0x190..0x1A0], [0; 16]);
            assert_eq!(m.ppu.vram()[0x1800..0x2000], [0; 0x800]);
            assert_eq!(
                [0xFF68, 0xFF6A].map(|addr| m.ppu.read_palette(addr)),
                indexes
            );
        }
    }

    #[test]
    fn a_cgb_s_background_colours_read_back_white_with_the_top_bit_clear() {
        let mut m = cgb_with_cartridge(0x80);
        m.write(0xFF68, 0x3F);
        assert_eq!(m.load(0xFF69), 0x7F);
    }

    #[test]
    fn a_cgb_draws_in_compatibility_for_a_cartridge_without_cgb_support_only() {
        assert!(cgb_with_cartridge(0x00).ppu.compatible);
        assert!(!cgb_with_cartridge(0x80).ppu.compatible);
        assert!(!cgb().ppu.compatible);
        assert!(!Machine::post_boot(Chip::Dmg, None).ppu.compatible);
    }

    // BGP changes the blank background's colour in the cycle to line 1's dot 100. A DMG draws
    // the dot after its write with both values ORed: black a pixel ahead of a CGB, white with it.
    #[test]
    fn a_cgb_takes_a_palette_a_dot_behind_a_dmg() {
        let first_changed = |mut m: Machine, old: u8, new: u8| {
            m.write(0xFF47, old);
            while m.ppu.read(0xFF44) != 1 || m.ppu.line_dot() != 96 {
                m.tick();
            }
            m.write(0xFF47, new);
            while m.ppu.read(0xFF44) != 2 {
                m.tick();
            }
            while m.ppu.read(0xFF44) != 1 {
                m.tick();
            }
            let line = &m.ppu.frame()[crate::WIDTH..2 * crate::WIDTH];
            line.iter().position(|&pixel| pixel == line[159])
        };
        for (old, new, on_dmg) in [(0x00, 0xFF, 9), (0xFF, 0x00, 10)] {
            let dmg = first_changed(Machine::post_boot(Chip::Dmg, None), old, new);
            let cgb = first_changed(cgb_with_cartridge(0x00), old, new);
            assert_eq!((dmg, cgb), (Some(on_dmg), Some(10)));
        }
    }

    // BGP turns the blank background from black to white in the cycle to line 1's dot 92, as the
    // line's first pixel is due. Scrolled by a pixel, the line drops one on the dot the write
    // lands on, and the pixel after it is drawn with the new value alone.
    #[test]
    fn a_dmg_does_not_or_a_palette_write_that_lands_on_a_dropped_pixel() {
        let first_white = |low: u8| {
            let mut m = Machine::post_boot(Chip::Dmg, None);
            m.write(0xFF47, 0xFF);
            m.tick();
            m.write(0xFF43, low);
            while m.ppu.read(0xFF44) != 1 || m.ppu.line_dot() != 88 {
                m.tick();
            }
            m.write(0xFF47, 0x00);
            while m.ppu.read(0xFF44) != 2 {
                m.tick();
            }
            while m.ppu.read(0xFF44) != 1 {
                m.tick();
            }
            let line = &m.ppu.frame()[crate::WIDTH..2 * crate::WIDTH];
            line.iter().position(|&pixel| pixel == line[159])
        };
        assert_eq!([0, 1, 2].map(first_white), [Some(2), Some(0), Some(0)]);
    }

    // LCDC turns a black background off in the cycle to line 1's dot 100.
    #[test]
    fn a_cgb_takes_the_background_s_enable_two_dots_behind_the_rest_of_lcdc() {
        let first_blank = |mut m: Machine| {
            m.ppu.vram_mut()[..0x10].fill(0xFF);
            m.ppu.vram_mut()[0x1800..0x1C00].fill(0);
            m.write(0xFF40, 0x91);
            while m.ppu.read(0xFF44) != 1 || m.ppu.line_dot() != 96 {
                m.tick();
            }
            m.write(0xFF40, 0x90);
            while m.ppu.read(0xFF44) != 2 {
                m.tick();
            }
            while m.ppu.read(0xFF44) != 1 {
                m.tick();
            }
            let line = &m.ppu.frame()[crate::WIDTH..2 * crate::WIDTH];
            line.iter().position(|&pixel| pixel == line[159])
        };
        let dmg = first_blank(Machine::post_boot(Chip::Dmg, None));
        let cgb = first_blank(cgb_with_cartridge(0x00));
        assert_eq!((dmg, cgb), (Some(10), Some(11)));
    }

    // LCDC turns the background to a map of black tiles in the cycle to line 1's dot 100. An
    // object a pixel further right holds the fetches back a dot less.
    #[test]
    fn a_cgb_takes_the_map_selects_two_dots_behind_the_rest_of_lcdc() {
        let first_black = |mut m: Machine, x: u8| {
            m.ppu.vram_mut()[0x10..0x20].fill(0xFF);
            m.ppu.vram_mut()[0x1C00..0x2000].fill(1);
            m.ppu.oam[..4].copy_from_slice(&[17, x, 0, 0]);
            m.write(0xFF40, 0x93);
            while m.ppu.read(0xFF44) != 1 || m.ppu.line_dot() != 96 {
                m.tick();
            }
            m.write(0xFF40, 0x9B);
            while m.ppu.read(0xFF44) != 2 {
                m.tick();
            }
            while m.ppu.read(0xFF44) != 1 {
                m.tick();
            }
            let line = &m.ppu.frame()[crate::WIDTH..2 * crate::WIDTH];
            line.iter().position(|&pixel| pixel == line[159]).unwrap()
        };
        let xs = [0, 1, 2, 3, 4, 5, 6, 7, 8];
        let dmg = xs.map(|x| first_black(Machine::post_boot(Chip::Dmg, None), x));
        let cgb = xs.map(|x| first_black(cgb_with_cartridge(0x00), x));
        assert_eq!(dmg, [8, 8, 8, 16, 16, 16, 16, 16, 16]);
        assert_eq!(cgb, [8, 16, 16, 16, 16, 16, 16, 16, 16]);
    }

    // LCDC flips the tile data select in the cycle to line 1's dot 100, over a map of one tile:
    // black from $8000, blank from $9000. `b` is black, `.` blank, `l` and `h` a pixel with only
    // its low or its high bit. An object a pixel further right holds the fetches back a dot less,
    // so the flip finds each read of the second tile's fetch in turn.
    #[test]
    fn a_cgb_s_tile_data_read_under_a_select_change_gets_the_last_read_on_the_other_side() {
        let second_tile = |tile: u8, x: u8, from: u8, to: u8| {
            let mut m = cgb_with_cartridge(0x00);
            m.ppu.vram_mut()[0x120..0x130].fill(0xFF);
            m.ppu.vram_mut()[0x920..0x930].fill(0xFF);
            m.ppu.vram_mut()[0x1800..0x1C00].fill(tile);
            // The object's row on line 1: nothing in its low byte, $3C in its high.
            m.ppu.vram_mut()[0x52..0x54].copy_from_slice(&[0x00, 0x3C]);
            m.ppu.oam[..4].copy_from_slice(&[16, x, 5, 0]);
            m.write(0xFF47, 0xE4);
            m.tick();
            m.write(0xFF40, from);
            while m.ppu.read(0xFF44) != 1 || m.ppu.line_dot() != 96 {
                m.tick();
            }
            m.write(0xFF40, to);
            while m.ppu.read(0xFF44) != 2 {
                m.tick();
            }
            while m.ppu.read(0xFF44) != 1 {
                m.tick();
            }
            let line = &m.ppu.frame()[crate::WIDTH..2 * crate::WIDTH];
            let letter = |pixel: &u16| match pixel {
                0x7FFF => '.',
                0x1BEF => 'l',
                0x6180 => 'h',
                0x0000 => 'b',
                _ => '?',
            };
            line[8..16].iter().map(letter).collect::<String>()
        };
        let xs = [2, 3, 4, 5];
        // To $9000: the last read there was the map's, so the read gets the tile's number, $12.
        let cleared = xs.map(|x| second_tile(0x12, x, 0x93, 0x83));
        assert_eq!(cleared, ["........", "...l..l.", "llllllll", "lllbllbl"]);
        // To $8000: the last read there was the object's high byte.
        let set = xs.map(|x| second_tile(0x12, x, 0x83, 0x93));
        assert_eq!(set, ["bbbbbbbb", "hhbbbbhh", "hhhhhhhh", "..hhhh.."]);
        // A tile from $80 up has one place for its data, whatever the bit says.
        for x in xs {
            assert_eq!(second_tile(0x92, x, 0x93, 0x83), "bbbbbbbb");
            assert_eq!(second_tile(0x92, x, 0x83, 0x93), "bbbbbbbb");
        }
    }

    // Line 1 starts scrolled by `dropped` pixels and is scrolled a tile further, with other low
    // bits, in the cycle to its dot 240. Its last pixels are the 21st fetch's: black from the
    // map's 22nd column, blank from its 21st.
    #[test]
    fn a_fetch_finds_its_column_by_where_it_stands_among_the_line_s_pixels() {
        let last_is_black = |mut m: Machine, dropped: u8, low: u8| {
            m.ppu.vram_mut()[0x10..0x20].fill(0xFF);
            m.ppu.vram_mut()[0x1800..0x1C00].fill(0);
            m.ppu.write_vram(0x1800 + 21, 1);
            m.write(0xFF47, 0xE4);
            m.tick();
            m.write(0xFF40, 0x91);
            m.tick();
            m.write(0xFF43, dropped);
            while m.ppu.read(0xFF44) != 1 || m.ppu.line_dot() != 236 {
                m.tick();
            }
            m.write(0xFF43, 8 | low);
            while m.ppu.read(0xFF44) != 2 {
                m.tick();
            }
            m.write(0xFF43, 0);
            while m.ppu.read(0xFF44) != 1 {
                m.tick();
            }
            let line = &m.ppu.frame()[crate::WIDTH..2 * crate::WIDTH];
            line[159] != line[100]
        };
        for dropped in 1..8 {
            for low in 0..8 {
                let dmg = last_is_black(Machine::post_boot(Chip::Dmg, None), dropped, low);
                let cgb = last_is_black(cgb_with_cartridge(0x00), dropped, low);
                assert_eq!(
                    (dmg, cgb),
                    (low + 1 >= dropped, low >= dropped),
                    "{dropped} then {low}"
                );
            }
        }
    }

    // The background scrolls onto black tiles, 16 to the right, 8 down or 7 lines down, in the
    // cycle to line 1's dot 100. An object a pixel further right holds the fetches back a dot less.
    #[test]
    fn a_cgb_s_fetches_take_the_scroll_two_dots_behind_a_dmg_s() {
        let first_black = |mut m: Machine, x: u8, (register, value): (u16, u8)| {
            m.ppu.vram_mut()[0x10..0x20].fill(0xFF);
            m.ppu.vram_mut()[0x1800..0x1C00].fill(0);
            for row in 0..8 {
                m.ppu.vram_mut()[0x1810 + row * 32..0x1820 + row * 32].fill(1);
            }
            m.ppu.vram_mut()[0x1820..0x1840].fill(1);
            m.ppu.vram_mut()[0x1900..0x1C00].fill(1);
            m.ppu.oam[..4].copy_from_slice(&[17, x, 0, 0]);
            m.write(0xFF40, 0x93);
            while m.ppu.read(0xFF44) != 1 || m.ppu.line_dot() != 96 {
                m.tick();
            }
            m.write(register, value);
            while m.ppu.read(0xFF44) != 2 {
                m.tick();
            }
            while m.ppu.read(0xFF44) != 1 {
                m.tick();
            }
            let line = &m.ppu.frame()[crate::WIDTH..2 * crate::WIDTH];
            line.iter().position(|&pixel| pixel == line[127]).unwrap()
        };
        let xs = [0, 1, 2, 3, 4, 5, 6, 7, 8];
        for scroll in [(0xFF43, 0x80), (0xFF42, 0x40), (0xFF42, 0x07)] {
            let dmg = xs.map(|x| first_black(Machine::post_boot(Chip::Dmg, None), x, scroll));
            let cgb = xs.map(|x| first_black(cgb_with_cartridge(0x00), x, scroll));
            assert_eq!(dmg, [8, 8, 8, 16, 16, 16, 16, 16, 16], "{scroll:x?}");
            assert_eq!(cgb, [8, 16, 16, 16, 16, 16, 16, 16, 16], "{scroll:x?}");
        }
    }

    // Tile 3 is black: the lower half of a tall object on line 1, or all of a short one. LCDC
    // cuts the one short, or grows the other, in the cycle to each of these dots of the line.
    #[test]
    fn a_cgb_s_object_fetch_takes_the_size_three_dots_behind_a_dmg_s() {
        let old_size_read = |machine: fn() -> Machine, black: u16, x: u8, tall: bool| {
            [120, 124, 128, 132].map(|dot| {
                let mut m = machine();
                m.ppu.vram_mut()[0x20..0x30].copy_from_slice(&[0xFF, 0x00].repeat(8));
                m.ppu.vram_mut()[0x30..0x40].fill(0xFF);
                let (y, tile, lcdc) = if tall { (9, 2, 0x97) } else { (17, 3, 0x93) };
                m.ppu.oam[..4].copy_from_slice(&[y, x, tile, 0]);
                m.write(0xFF48, 0xE4);
                m.write(0xFF40, lcdc);
                while m.ppu.read(0xFF44) != 1 || m.ppu.line_dot() != dot - 4 {
                    m.tick();
                }
                m.write(0xFF40, lcdc ^ 0x04);
                while m.ppu.read(0xFF44) != 2 {
                    m.tick();
                }
                while m.ppu.read(0xFF44) != 1 {
                    m.tick();
                }
                let pixel = m.ppu.frame()[crate::WIDTH + x as usize - 8];
                // A DMG's object pixel carries its palette above the shade.
                (if m.cgb() { pixel } else { pixel & 3 }) == black
            })
        };
        for (x, late) in [(38, true), (39, false)] {
            for tall in [true, false] {
                let dmg = old_size_read(|| Machine::post_boot(Chip::Dmg, None), 3, x, tall);
                let cgb = old_size_read(|| cgb_with_cartridge(0x00), 0, x, tall);
                assert_eq!(dmg, [false, false, true, true], "{x} {tall}");
                assert_eq!(cgb, [false, late, true, true], "{x} {tall}");
            }
        }
    }

    #[test]
    fn a_cartridge_without_cgb_support_cannot_switch_vram_s_bank() {
        for (flag, bank, read) in [(0x00, 0, 0xFE), (0x80, 1, 0xFF)] {
            let mut m = cgb_with_cartridge(flag);
            m.store(0xFF4F, 1);
            assert_eq!((m.vram_bank, m.load(0xFF4F)), (bank, read));
        }
    }

    #[test]
    fn a_cgb_s_own_registers_read_ff_to_a_cartridge_without_cgb_support() {
        let registers = [0xFF4D, 0xFF55, 0xFF69, 0xFF6B, 0xFF6C, 0xFF70, 0xFF74];
        let m = cgb_with_cartridge(0x00);
        assert!(registers.iter().all(|&addr| m.load(addr) == 0xFF));
        // The serial clock's speed bit is not there either; the palette indexes are.
        assert_eq!(m.load(0xFF02) & 0x02, 0x02);
        assert_eq!((m.load(0xFF68), m.load(0xFF6A)), (0xC8, 0xD0));
        assert_eq!(m.load(0xFF00), 0xFF);
        // Written, they change nothing.
        let mut m = cgb_with_cartridge(0x00);
        for (addr, value) in [
            (0xFF02, 0x02),
            (0xFF4D, 0x01),
            (0xFF55, 0x00),
            (0xFF6C, 0x01),
            (0xFF70, 0x07),
        ] {
            m.store(addr, value);
        }
        let state = (
            m.serial_control,
            m.speed_armed,
            m.hdma.general,
            m.object_priority,
            m.wram_bank,
        );
        assert_eq!(state, (0, false, false, 0, 1));
        let m = cgb_with_cartridge(0x80);
        let answering = [0xFF4D, 0xFF6C, 0xFF70, 0xFF74].map(|addr| m.load(addr));
        assert_eq!(answering, [0x7E, 0xFE, 0xF9, 0x00]);
        assert_eq!(m.load(0xFF02) & 0x02, 0x00);
    }
}
