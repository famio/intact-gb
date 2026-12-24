use super::{Machine, Region, UNMAPPED, WORK_RAM, region};
use crate::cpu::{Bus, C, Cpu, H, N, Registers, Z};

// The most M-cycles an instruction takes.
const LONGEST: u32 = 6;

// Where a write lands: an index into work RAM, into high RAM with the top bit, into video RAM
// with the next, or the serial port's data with both.
#[derive(Clone, Copy)]
struct Room(u32);

const HIGH_RAM: u32 = 1 << 31;
const VIDEO_RAM: u32 = 1 << 30;
const SERIAL_DATA: u32 = HIGH_RAM | VIDEO_RAM;

// What an instruction that reaches nothing but mapped pages and high RAM leaves.
struct Plain {
    regs: Registers,
    cycles: u32,
    writes: [(Room, u8); 2],
    written: usize,
    // STAT or LY as the PPU is known to hold it on the read's dot, if read.
    seen: Option<u8>,
}

// `$self.$method::<B>($arg)` for the byte `B` that `$byte` is.
macro_rules! by_byte {
    ($byte:expr, $self:ident.$method:ident $args:tt) => {
        by_byte!(
            $byte, $self.$method $args:
            0x00 0x01 0x02 0x03 0x04 0x05 0x06 0x07 0x08 0x09 0x0A 0x0B 0x0C 0x0D 0x0E 0x0F
            0x10 0x11 0x12 0x13 0x14 0x15 0x16 0x17 0x18 0x19 0x1A 0x1B 0x1C 0x1D 0x1E 0x1F
            0x20 0x21 0x22 0x23 0x24 0x25 0x26 0x27 0x28 0x29 0x2A 0x2B 0x2C 0x2D 0x2E 0x2F
            0x30 0x31 0x32 0x33 0x34 0x35 0x36 0x37 0x38 0x39 0x3A 0x3B 0x3C 0x3D 0x3E 0x3F
            0x40 0x41 0x42 0x43 0x44 0x45 0x46 0x47 0x48 0x49 0x4A 0x4B 0x4C 0x4D 0x4E 0x4F
            0x50 0x51 0x52 0x53 0x54 0x55 0x56 0x57 0x58 0x59 0x5A 0x5B 0x5C 0x5D 0x5E 0x5F
            0x60 0x61 0x62 0x63 0x64 0x65 0x66 0x67 0x68 0x69 0x6A 0x6B 0x6C 0x6D 0x6E 0x6F
            0x70 0x71 0x72 0x73 0x74 0x75 0x76 0x77 0x78 0x79 0x7A 0x7B 0x7C 0x7D 0x7E 0x7F
            0x80 0x81 0x82 0x83 0x84 0x85 0x86 0x87 0x88 0x89 0x8A 0x8B 0x8C 0x8D 0x8E 0x8F
            0x90 0x91 0x92 0x93 0x94 0x95 0x96 0x97 0x98 0x99 0x9A 0x9B 0x9C 0x9D 0x9E 0x9F
            0xA0 0xA1 0xA2 0xA3 0xA4 0xA5 0xA6 0xA7 0xA8 0xA9 0xAA 0xAB 0xAC 0xAD 0xAE 0xAF
            0xB0 0xB1 0xB2 0xB3 0xB4 0xB5 0xB6 0xB7 0xB8 0xB9 0xBA 0xBB 0xBC 0xBD 0xBE 0xBF
            0xC0 0xC1 0xC2 0xC3 0xC4 0xC5 0xC6 0xC7 0xC8 0xC9 0xCA 0xCB 0xCC 0xCD 0xCE 0xCF
            0xD0 0xD1 0xD2 0xD3 0xD4 0xD5 0xD6 0xD7 0xD8 0xD9 0xDA 0xDB 0xDC 0xDD 0xDE 0xDF
            0xE0 0xE1 0xE2 0xE3 0xE4 0xE5 0xE6 0xE7 0xE8 0xE9 0xEA 0xEB 0xEC 0xED 0xEE 0xEF
            0xF0 0xF1 0xF2 0xF3 0xF4 0xF5 0xF6 0xF7 0xF8 0xF9 0xFA 0xFB 0xFC 0xFD 0xFE 0xFF
        )
    };
    ($byte:expr, $self:ident.$method:ident $args:tt: $($known:literal)*) => {
        match $byte {
            $($known => $self.$method::<$known> $args,)*
        }
    };
}

// A page of the cartridge's ROM held to fetch from: its bytes while PC's top four bits are
// `page`, which for no page held are none PC has.
#[derive(Clone, Copy)]
struct Code<'a> {
    page: u16,
    bytes: &'a [u8; 0x1000],
}

static NO_CODE: [u8; 0x1000] = [0; 0x1000];

impl<'a> Code<'a> {
    const NONE: Code<'static> = Code {
        page: u16::MAX,
        bytes: &NO_CODE,
    };

    // The page PC is in, if `pages` maps it to `rom`.
    #[inline(always)]
    fn at(pages: &[u32; 16], rom: &'a [u8], pc: u16) -> Code<'a> {
        let start = pages[(pc >> 12) as usize];
        if start == UNMAPPED || start & WORK_RAM != 0 {
            return Code::NONE;
        }
        let bytes = rom.get(start as usize..start as usize + 0x1000);
        match bytes.and_then(|bytes| bytes.try_into().ok()) {
            Some(bytes) => Code {
                page: pc >> 12,
                bytes,
            },
            None => Code::NONE,
        }
    }
}

impl Machine {
    /// Steps the CPU until no quiet cycle is left: short of where whoever runs it stops.
    pub fn run_cpu(&mut self, cpu: &mut Cpu) {
        loop {
            self.run_plainly(cpu);
            cpu.step_inline(self);
            if self.quiet == 0 {
                break;
            }
        }
    }

    #[inline(always)]
    fn plain_byte(&self, addr: u16) -> Option<u8> {
        let page = self.pages[(addr >> 12) as usize];
        if page != UNMAPPED {
            return Some(self.page_byte(page, addr));
        }
        matches!(addr, 0xFF80..=0xFFFE).then(|| self.hram[addr as usize - 0xFF80])
    }

    #[inline(always)]
    fn plain_room(&self, addr: u16) -> Option<Room> {
        let page = self.pages[(addr >> 12) as usize];
        if page != UNMAPPED && page & WORK_RAM != 0 {
            return Some(Room((page & !WORK_RAM) + (addr as u32 & 0x0FFF)));
        }
        matches!(addr, 0xFF80..=0xFFFE).then(|| Room(HIGH_RAM | (addr as u32 - 0xFF80)))
    }

    // Video RAM at `addr` for a write in the cycle that `quiet` cycles are left before, if the
    // PPU, behind, finds it open there: what `pass_open_to_vram` lets through.
    #[inline(always)]
    fn video_room(&self, addr: u16, quiet: u32) -> Option<Room> {
        if region(addr) != Region::Video || self.dma.is_some() {
            return None;
        }
        let behind = (self.caught_up_at.checked_sub(quiet)? + 1) << self.cycle_shift();
        let room = Room(VIDEO_RAM | self.vram_offset(addr) as u32);
        (behind <= self.ppu.vram_open_dots()).then_some(room)
    }

    // The serial port's data while no transfer shifts it, which then holds what was written.
    #[inline(always)]
    fn serial_room(&self, addr: u16) -> Option<Room> {
        let unlinked = self.link.is_none();
        (addr == 0xFF01 && self.serial_bits == 0 && self.dma.is_none() && unlinked)
            .then_some(Room(SERIAL_DATA))
    }

    // As `serial_room`, for a write `write_stays_counted` takes without ending the cycles.
    #[inline(always)]
    fn serial_write_room(&self, addr: u16) -> Option<Room> {
        let counted = self.landing.is_none() && !self.hdma.hblank;
        self.serial_room(addr).filter(|_| counted)
    }

    // Takes the two RAMs apart from the rest, which may stay borrowed.
    #[inline(always)]
    fn room<'m>(wram: &'m mut [u8], hram: &'m mut [u8; 0x7F], room: Room) -> &'m mut u8 {
        if room.0 & HIGH_RAM == 0 {
            &mut wram[room.0 as usize]
        } else {
            &mut hram[(room.0 & !HIGH_RAM) as usize]
        }
    }

    // STAT or LY as a read in the cycle that `quiet` cycles are left before would find it, if
    // the PPU need not catch up to say: what `read_past` answers with in a quiet cycle.
    #[inline(always)]
    fn foreseen(&self, addr: u16, quiet: u32) -> Option<u8> {
        if !matches!(addr, 0xFF41 | 0xFF44) {
            return None;
        }
        let seen = &self.seen[usize::from(addr == 0xFF44)];
        if let Some((value, _)) = seen.get().filter(|&(_, over)| quiet > over) {
            return Some(value);
        }
        // Answered ahead, it is kept for the cycles it holds through.
        let held = self.read_held_ahead(addr, quiet)?;
        seen.set(Some(held));
        Some(held.0)
    }

    // Whether the opcode fetch that leaves `quiet` cycles finds the HBlank the cycles began in.
    #[inline(always)]
    fn fetched_in_hblank(&self, quiet: u32) -> bool {
        self.quiet_from - quiet < self.hblank_for
    }

    // Runs the instructions ahead that `plain_instruction` answers for within the quiet cycles
    // left, as `Cpu::step` would. It leaves a quiet cycle: `run_cpu` steps once more after it,
    // which with none left would be a step past where the CPU is to stop.
    #[inline(always)]
    fn run_plainly(&mut self, cpu: &mut Cpu) {
        if self.quiet <= LONGEST
            || self.checked_eagerly()
            || self.hdma.general
            || self.hdma.due
            || !cpu.runs_plainly()
            || cpu.ime && self.interrupts_at_fetch() != 0
        {
            return;
        }
        // HBlank DMA only ever sees its HBlank end here.
        if self.hdma.hblank && !self.hdma.in_hblank && self.fetched_in_hblank(self.quiet - 1) {
            return;
        }
        #[cfg(any(debug_assertions, test))]
        {
            // What writes the cartridge's mapping is no plain instruction.
            let rom = self.rom.clone();
            while self.quiet > LONGEST {
                let code = Code::at(&self.pages, &rom, cpu.regs.pc);
                let Some(plain) = self.plain_instruction(cpu.regs, self.quiet, code) else {
                    break;
                };
                let quiet = self.quiet;
                let in_hblank = self.hdma.in_hblank && self.fetched_in_hblank(quiet - 1);
                cpu.step(self);
                assert!(cpu.regs == plain.regs, "the registers differ");
                assert!(quiet - self.quiet == plain.cycles, "the cycles differ");
                assert!(cpu.runs_plainly(), "the CPU left its plain run");
                for (room, value) in plain.writes.into_iter().take(plain.written) {
                    let written = match room.0 & SERIAL_DATA {
                        0 | HIGH_RAM => *Self::room(&mut self.wram, &mut self.hram, room),
                        VIDEO_RAM => self.ppu.vram()[(room.0 & !VIDEO_RAM) as usize],
                        _ => self.serial_data,
                    };
                    assert!(written == value, "a write differs");
                }
                let early = plain.seen.filter(|_| self.double_speed);
                assert!(
                    early.is_none_or(|seen| seen == self.early_value),
                    "the early read differs"
                );
                assert!(
                    !self.hdma.hblank || self.hdma.in_hblank == in_hblank,
                    "the HBlank differs"
                );
            }
        }
        #[cfg(not(any(debug_assertions, test)))]
        {
            let (mut regs, mut quiet) = (cpu.regs, self.quiet);
            let mut fetched = None;
            let mut code = Code::NONE;
            while quiet > LONGEST {
                if regs.pc >> 12 != code.page {
                    code = Code::at(&self.pages, &self.rom, regs.pc);
                }
                let Some(plain) = self.plain_instruction(regs, quiet, code) else {
                    break;
                };
                for (room, value) in plain.writes.into_iter().take(plain.written) {
                    if room.0 & VIDEO_RAM != 0 {
                        if room.0 == SERIAL_DATA {
                            self.serial_data = value;
                        } else {
                            self.ppu.write_vram((room.0 & !VIDEO_RAM) as usize, value);
                        }
                    } else {
                        *Self::room(&mut self.wram, &mut self.hram, room) = value;
                    }
                }
                if let Some(seen) = plain.seen.filter(|_| self.double_speed) {
                    self.early_value = seen;
                }
                regs = plain.regs;
                fetched = Some(quiet - 1);
                quiet -= plain.cycles;
            }
            cpu.regs = regs;
            self.quiet = quiet;
            if let Some(quiet) = fetched.filter(|_| self.hdma.hblank) {
                self.hdma.in_hblank &= self.fetched_in_hblank(quiet);
            }
        }
    }

    // The instruction at PC, if it reads only mapped pages, high RAM and the idle serial port's
    // data, writes only those but the pages and video RAM open to it, and leaves IME and the
    // CPU's state alone. Must match `Cpu::execute` cycle for cycle.
    #[inline(always)]
    fn plain_instruction(&self, r: Registers, quiet: u32, code: Code) -> Option<Plain> {
        let opcode = if r.pc >> 12 == code.page {
            code.bytes[(r.pc & 0x0FFF) as usize]
        } else {
            self.plain_byte(r.pc)?
        };
        by_byte!(opcode, self.plain_opcode(r, quiet, code))
    }

    // One copy for each opcode, so that all that is left to decide as it runs is the data's.
    #[inline(always)]
    fn plain_opcode<const OPCODE: u8>(
        &self,
        mut r: Registers,
        quiet: u32,
        code: Code,
    ) -> Option<Plain> {
        let mut writes = [(Room(0), 0); 2];
        let mut written = 0;
        let mut seen = None;
        // A read in the instruction's M-cycle `$cycle`, the opcode's fetch being 0.
        macro_rules! read {
            ($addr:expr, $cycle:expr) => {{
                let addr = $addr;
                match self.plain_byte(addr) {
                    Some(byte) => byte,
                    None => {
                        let byte = self.foreseen(addr, quiet - $cycle)?;
                        seen = Some(byte);
                        byte
                    }
                }
            }};
        }
        // A read of the high page's register at `addr` in M-cycle `$cycle`.
        macro_rules! read_high {
            ($addr:expr, $cycle:expr) => {{
                let addr = $addr;
                match self.serial_room(addr) {
                    Some(_) => self.serial_data,
                    None => read!(addr, $cycle),
                }
            }};
        }
        macro_rules! fetch {
            () => {{
                let byte = if r.pc >> 12 == code.page {
                    code.bytes[(r.pc & 0x0FFF) as usize]
                } else {
                    self.plain_byte(r.pc)?
                };
                r.pc = r.pc.wrapping_add(1);
                byte
            }};
        }
        macro_rules! fetch16 {
            () => {{
                let lo = fetch!();
                let hi = fetch!();
                u16::from_le_bytes([lo, hi])
            }};
        }
        macro_rules! write {
            ($addr:expr, $value:expr) => {{
                writes[written] = (self.plain_room($addr)?, $value);
                written += 1;
            }};
            // The same into video RAM too, open to the write in the instruction's M-cycle
            // `$cycle`.
            ($addr:expr, $value:expr, $cycle:expr) => {{
                let addr = $addr;
                let room = match self.plain_room(addr) {
                    Some(room) => room,
                    None => self.video_room(addr, quiet - $cycle)?,
                };
                writes[written] = (room, $value);
                written += 1;
            }};
        }
        macro_rules! write_high {
            ($addr:expr, $value:expr) => {{
                let addr = $addr;
                let room = match self.plain_room(addr) {
                    Some(room) => room,
                    None => self.serial_write_room(addr)?,
                };
                writes[written] = (room, $value);
                written += 1;
            }};
        }
        macro_rules! reg {
            ($index:expr) => {
                match $index {
                    6 => self.plain_byte(r.hl())?,
                    index => r.reg(index),
                }
            };
        }
        macro_rules! set_reg {
            ($index:expr, $value:expr) => {{
                let value = $value;
                match $index {
                    6 => write!(r.hl(), value),
                    index => r.set_reg(index, value),
                }
            }};
        }
        // The cycle before a push has SP on the bus, which over OAM is not plain.
        macro_rules! push {
            ($value:expr) => {{
                let [hi, lo] = $value.to_be_bytes();
                if region(r.sp) == Region::Oam {
                    return None;
                }
                r.sp = r.sp.wrapping_sub(1);
                write!(r.sp, hi);
                r.sp = r.sp.wrapping_sub(1);
                write!(r.sp, lo);
            }};
        }
        macro_rules! pop {
            () => {{
                let lo = self.plain_byte(r.sp)?;
                r.sp = r.sp.wrapping_add(1);
                let hi = self.plain_byte(r.sp)?;
                r.sp = r.sp.wrapping_add(1);
                u16::from_le_bytes([lo, hi])
            }};
        }

        let opcode = OPCODE;
        r.pc = r.pc.wrapping_add(1);
        let y = (opcode >> 3) & 7;
        let z = opcode & 7;
        let p = y >> 1;
        let cycles = match opcode {
            0x00 => 1,
            0x76 => return None,
            0x40..=0x7F => {
                let value = reg!(z);
                match y {
                    6 => write!(r.hl(), value, 1),
                    _ => r.set_reg(y, value),
                }
                1 + (y == 6 || z == 6) as u32
            }
            0x80..=0xBF => {
                let value = reg!(z);
                r.alu(y, value);
                1 + (z == 6) as u32
            }
            0xC6 | 0xCE | 0xD6 | 0xDE | 0xE6 | 0xEE | 0xF6 | 0xFE => {
                let value = fetch!();
                r.alu(y, value);
                2
            }
            0x06 | 0x0E | 0x16 | 0x1E | 0x26 | 0x2E | 0x36 | 0x3E => {
                let value = fetch!();
                set_reg!(y, value);
                2 + (y == 6) as u32
            }
            0x04 | 0x0C | 0x14 | 0x1C | 0x24 | 0x2C | 0x34 | 0x3C => {
                let result = reg!(y).wrapping_add(1);
                set_reg!(y, result);
                let c = r.flag(C);
                r.set_flags(result == 0, false, result & 0xF == 0, c);
                1 + 2 * (y == 6) as u32
            }
            0x05 | 0x0D | 0x15 | 0x1D | 0x25 | 0x2D | 0x35 | 0x3D => {
                let result = reg!(y).wrapping_sub(1);
                set_reg!(y, result);
                let c = r.flag(C);
                r.set_flags(result == 0, true, result & 0xF == 0xF, c);
                1 + 2 * (y == 6) as u32
            }
            0x01 | 0x11 | 0x21 | 0x31 => {
                let value = fetch16!();
                r.set_pair(p, value);
                3
            }
            0x03 | 0x13 | 0x23 | 0x33 | 0x0B | 0x1B | 0x2B | 0x3B => {
                let value = r.pair(p);
                if region(value) == Region::Oam {
                    return None;
                }
                r.set_pair(
                    p,
                    if opcode & 8 == 0 {
                        value.wrapping_add(1)
                    } else {
                        value.wrapping_sub(1)
                    },
                );
                2
            }
            0x09 | 0x19 | 0x29 | 0x39 => {
                let hl = r.hl();
                let value = r.pair(p);
                let (result, carry) = hl.overflowing_add(value);
                let zero = r.flag(Z);
                r.set_flags(zero, false, (hl & 0xFFF) + (value & 0xFFF) > 0xFFF, carry);
                r.set_hl(result);
                2
            }
            0x02 => {
                write!(r.bc(), r.a, 1);
                2
            }
            0x12 => {
                write!(r.de(), r.a, 1);
                2
            }
            0x22 | 0x32 => {
                let hl = r.hl();
                write!(hl, r.a, 1);
                r.set_hl(if opcode == 0x22 {
                    hl.wrapping_add(1)
                } else {
                    hl.wrapping_sub(1)
                });
                2
            }
            0x0A => {
                r.a = self.plain_byte(r.bc())?;
                2
            }
            0x1A => {
                r.a = self.plain_byte(r.de())?;
                2
            }
            0x2A | 0x3A => {
                let hl = r.hl();
                r.a = self.plain_byte(hl)?;
                r.set_hl(if opcode == 0x2A {
                    hl.wrapping_add(1)
                } else {
                    hl.wrapping_sub(1)
                });
                2
            }
            0x08 => {
                let addr = fetch16!();
                let [hi, lo] = r.sp.to_be_bytes();
                write!(addr, lo);
                write!(addr.wrapping_add(1), hi);
                5
            }
            0x07 | 0x0F | 0x17 | 0x1F => {
                r.a = r.rotate(y, r.a);
                r.f &= !Z;
                1
            }
            0x27 => {
                r.daa();
                1
            }
            0x2F => {
                r.a = !r.a;
                r.f |= N | H;
                1
            }
            0x37 => {
                r.f = (r.f & Z) | C;
                1
            }
            0x3F => {
                r.f = (r.f & (Z | C)) ^ C;
                1
            }
            0x18 | 0x20 | 0x28 | 0x30 | 0x38 => {
                let offset = fetch!() as i8;
                if opcode == 0x18 || r.condition(y) {
                    r.pc = r.pc.wrapping_add(offset as u16);
                    3
                } else {
                    2
                }
            }
            0xC3 => {
                r.pc = fetch16!();
                4
            }
            0xC2 | 0xCA | 0xD2 | 0xDA => {
                let addr = fetch16!();
                if r.condition(y) {
                    r.pc = addr;
                    4
                } else {
                    3
                }
            }
            0xE9 => {
                r.pc = r.hl();
                1
            }
            0xCD | 0xC4 | 0xCC | 0xD4 | 0xDC => {
                let addr = fetch16!();
                if opcode == 0xCD || r.condition(y) {
                    push!(r.pc);
                    r.pc = addr;
                    6
                } else {
                    3
                }
            }
            0xC9 => {
                r.pc = pop!();
                4
            }
            0xC0 | 0xC8 | 0xD0 | 0xD8 => {
                if r.condition(y) {
                    r.pc = pop!();
                    5
                } else {
                    2
                }
            }
            0xC7 | 0xCF | 0xD7 | 0xDF | 0xE7 | 0xEF | 0xF7 | 0xFF => {
                push!(r.pc);
                r.pc = y as u16 * 8;
                4
            }
            0xC1 | 0xD1 | 0xE1 => {
                let value = pop!();
                r.set_pair(p, value);
                3
            }
            0xF1 => {
                let value = pop!();
                r.set_af(value);
                3
            }
            0xC5 | 0xD5 | 0xE5 => {
                push!(r.pair(p));
                4
            }
            0xF5 => {
                push!(r.af());
                4
            }
            0xE0 => {
                let offset = fetch!();
                write_high!(0xFF00 | offset as u16, r.a);
                3
            }
            0xF0 => {
                let offset = fetch!();
                r.a = read_high!(0xFF00 | offset as u16, 2);
                3
            }
            0xE2 => {
                write_high!(0xFF00 | r.c as u16, r.a);
                2
            }
            0xF2 => {
                r.a = read_high!(0xFF00 | r.c as u16, 1);
                2
            }
            0xEA => {
                let addr = fetch16!();
                write!(addr, r.a, 3);
                4
            }
            0xFA => {
                let addr = fetch16!();
                r.a = read!(addr, 3);
                4
            }
            0xE8 => {
                let offset = fetch!();
                r.sp = r.add_to_sp(offset);
                4
            }
            0xF8 => {
                let offset = fetch!();
                let value = r.add_to_sp(offset);
                r.set_hl(value);
                3
            }
            0xF9 => {
                r.sp = r.hl();
                2
            }
            0xCB => {
                let op = fetch!();
                return by_byte!(op, self.plain_bit_opcode(r, quiet));
            }
            // STOP, DI, EI, RETI and the opcodes that lock the CPU.
            _ => return None,
        };
        Some(Plain {
            regs: r,
            cycles,
            writes,
            written,
            seen,
        })
    }

    // The same for the opcode after a $CB, PC past both.
    #[inline(always)]
    fn plain_bit_opcode<const OPCODE: u8>(&self, mut r: Registers, _quiet: u32) -> Option<Plain> {
        let seen = None;
        let mut writes = [(Room(0), 0); 2];
        let mut written = 0;
        let (y, z) = ((OPCODE >> 3) & 7, OPCODE & 7);
        let room = if z == 6 { Some(r.hl()) } else { None };
        let value = match room {
            Some(addr) => self.plain_byte(addr)?,
            None => r.reg(z),
        };
        let result = match OPCODE >> 6 {
            0 => Some(r.rotate(y, value)),
            1 => {
                let c = r.flag(C);
                r.set_flags(value & (1 << y) == 0, false, true, c);
                None
            }
            2 => Some(value & !(1 << y)),
            _ => Some(value | (1 << y)),
        };
        match (result, room) {
            (Some(result), Some(addr)) => {
                writes[written] = (self.plain_room(addr)?, result);
                written += 1;
            }
            (Some(result), None) => r.set_reg(z, result),
            (None, _) => {}
        }
        let cycles = match (room, result) {
            (None, _) => 2,
            (Some(_), None) => 3,
            (Some(_), Some(_)) => 4,
        };
        Some(Plain {
            regs: r,
            cycles,
            writes,
            written,
            seen,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Chip;

    // A pointer into work RAM, into high RAM or anywhere.
    fn pointer(random: &mut impl FnMut() -> u16) -> u16 {
        match random() % 4 {
            0 => random(),
            1 => 0xFF80 + random() % 0x7F,
            _ => 0xC000 + random() % 0x2000,
        }
    }

    // The CPU after running to `dots` from power-on over a loop of CALL, RET and JP in work RAM,
    // and the dot it stopped on.
    fn run_to(dots: u64, plainly: bool) -> (Registers, u64) {
        let mut m = Machine::post_boot(Chip::Dmg, None);
        for (at, byte) in [0xCD, 0x06, 0xC0, 0xC3, 0x00, 0xC0, 0xC9]
            .into_iter()
            .enumerate()
        {
            m.store(0xC000 + at as u16, byte);
        }
        let mut cpu = Cpu::new();
        (cpu.regs.pc, cpu.regs.sp) = (0xC000, 0xD000);
        (m.eager, m.bounded, m.reach) = (false, true, m.now() + dots);
        while m.now() < m.reach {
            if plainly {
                m.run_cpu(&mut cpu);
            } else {
                cpu.step(&mut m);
            }
        }
        (cpu.regs, m.now())
    }

    #[test]
    fn a_plain_run_stops_where_single_steps_do() {
        for dots in 1..600 {
            let (stepped, plain) = (run_to(dots, false), run_to(dots, true));
            assert!(stepped == plain, "{dots} dots: {stepped:?} and {plain:?}");
        }
    }

    #[test]
    fn a_plain_instruction_leaves_what_a_step_does() {
        let mut m = Machine::post_boot(Chip::Cgb, None);
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 24) as u16
        };
        let mut compared = [[false; 256]; 2];
        for code in 0..0x200u16 {
            let (prefixed, opcode) = (code >= 0x100, code as u8);
            for _ in 0..64 {
                let [h, l] = pointer(&mut random).to_be_bytes();
                let [b, c] = pointer(&mut random).to_be_bytes();
                let [d, e] = pointer(&mut random).to_be_bytes();
                let (sp, pc) = (pointer(&mut random), 0xC000 + random() % 0x1FF0);
                let regs = Registers {
                    a: random() as u8,
                    f: random() as u8 & 0xF0,
                    b,
                    c,
                    d,
                    e,
                    h,
                    l,
                    sp,
                    pc,
                };
                let operands = pointer(&mut random).to_le_bytes();
                let bytes = if prefixed {
                    [0xCB, opcode, operands[0]]
                } else if random() % 4 == 0 {
                    [opcode, random() as u8, random() as u8]
                } else {
                    [opcode, operands[0], operands[1]]
                };
                for (at, byte) in bytes.into_iter().enumerate() {
                    m.store(pc + at as u16, byte);
                }
                let Some(plain) = m.plain_instruction(regs, LONGEST, Code::NONE) else {
                    continue;
                };
                compared[prefixed as usize][opcode as usize] = true;
                let (mut wram, mut hram) = (m.wram.clone(), m.hram);
                let mut vram = m.ppu.vram().to_vec();
                let mut serial_data = m.serial_data;
                for (room, value) in plain.writes.into_iter().take(plain.written) {
                    if room.0 == SERIAL_DATA {
                        serial_data = value;
                    } else if room.0 & VIDEO_RAM != 0 {
                        vram[(room.0 & !VIDEO_RAM) as usize] = value;
                    } else if room.0 & HIGH_RAM == 0 {
                        wram[room.0 as usize] = value;
                    } else {
                        hram[(room.0 & !HIGH_RAM) as usize] = value;
                    }
                }
                let mut cpu = Cpu::new();
                cpu.regs = regs;
                let start = m.now();
                cpu.step(&mut m);
                let cycles = (m.now() - start) / m.dots_per_cycle() as u64;
                assert!(cpu.regs == plain.regs, "{code:03X}: registers");
                assert!(cycles == plain.cycles as u64, "{code:03X}: cycles");
                assert!(
                    cycles <= LONGEST as u64,
                    "{code:03X}: longer than the longest"
                );
                assert!(m.wram == wram && m.hram == hram, "{code:03X}: memory");
                assert!(m.ppu.vram() == &vram[..], "{code:03X}: video memory");
                assert!(m.serial_data == serial_data, "{code:03X}: serial data");
                assert!(
                    cpu.runs_plainly() && !cpu.ime,
                    "{code:03X}: the CPU's state"
                );
            }
        }
        let left_out = |opcode: u8| {
            matches!(
                opcode,
                0x10 | 0x76
                    | 0xD9
                    | 0xF3
                    | 0xFB
                    | 0xD3
                    | 0xDB
                    | 0xDD
                    | 0xE3
                    | 0xE4
                    | 0xEB
                    | 0xEC
                    | 0xED
                    | 0xF4
                    | 0xFC
                    | 0xFD
            )
        };
        for opcode in 0..=255u8 {
            assert!(
                compared[0][opcode as usize] != left_out(opcode),
                "{opcode:02X}"
            );
            assert!(compared[1][opcode as usize], "CB {opcode:02X}");
        }
    }
}
