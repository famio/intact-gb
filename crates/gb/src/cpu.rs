/// One call is one M-cycle (four dots).
pub trait Bus {
    fn read(&mut self, addr: u16) -> u8;
    /// What a read during the last M-cycle would have returned, without running another.
    fn peek(&mut self, addr: u16) -> u8;
    fn write(&mut self, addr: u16, value: u8);
    fn idle(&mut self);
    /// An M-cycle without an access in which the CPU's incrementer has `addr` on the bus.
    fn idle_at(&mut self, _addr: u16) {
        self.idle();
    }
    /// A read in whose M-cycle the incrementer steps the same address.
    fn read_stepping(&mut self, addr: u16) -> u8 {
        self.read(addr)
    }
    /// Called after an M-cycle in which the CPU fetched an opcode, or woke from a halt.
    fn opcode_fetched(&mut self) {}
    /// Whether the last opcode fetch found a VRAM DMA block due. One that HALT's or STOP's
    /// second fetch finds waits out the halt or the stall, and the CPU then runs the opcode
    /// that fetch read.
    fn vram_dma_due(&self) -> bool {
        false
    }
    /// Runs the block held through a halt, as the CPU wakes.
    fn run_held_vram_dma(&mut self) {}
    /// An M-cycle the CPU spends halted.
    fn idle_halted(&mut self) {
        self.idle();
    }
    /// The first of them, which cannot wake it.
    fn idle_halting(&mut self) {
        self.idle_halted();
    }
    /// IE & IF, low five bits.
    fn pending_interrupts(&self) -> u8;
    /// IE & IF as a running CPU sampled them during the last M-cycle, its opcode fetch.
    fn interrupts_at_fetch(&self) -> u8 {
        self.pending_interrupts()
    }
    /// IE & IF as a halted CPU sampled them during the last M-cycle, earlier than a running one.
    fn interrupts_at_halt(&self) -> u8 {
        self.pending_interrupts()
    }
    /// IE, low five bits.
    fn enabled_interrupts(&self) -> u8 {
        0x1F
    }
    /// IF as a running CPU sampled it during the last M-cycle, whatever IE holds.
    fn flags_at_fetch(&self) -> u8 {
        self.pending_interrupts()
    }
    /// Called as a dispatch ends, for the interrupt it served.
    fn acknowledge_interrupt(&mut self, bit: u8);
    /// Whether STOP will switch speed (a CGB with KEY1 armed) rather than stop.
    fn speed_switch_armed(&self) -> bool {
        false
    }
    /// STOP: resets DIV, and when armed switches speed, stalling the CPU.
    fn stop(&mut self) {}
    fn wakes_from_stop(&self) -> bool {
        self.pending_interrupts() != 0
    }
}

pub(crate) const Z: u8 = 0x80;
pub(crate) const N: u8 = 0x40;
pub(crate) const H: u8 = 0x20;
pub(crate) const C: u8 = 0x10;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Registers {
    pub a: u8,
    pub f: u8,
    pub b: u8,
    pub c: u8,
    pub d: u8,
    pub e: u8,
    pub h: u8,
    pub l: u8,
    pub sp: u16,
    pub pc: u16,
}

impl Registers {
    pub(crate) fn bc(&self) -> u16 {
        u16::from_be_bytes([self.b, self.c])
    }
    pub(crate) fn de(&self) -> u16 {
        u16::from_be_bytes([self.d, self.e])
    }
    pub(crate) fn hl(&self) -> u16 {
        u16::from_be_bytes([self.h, self.l])
    }
    pub(crate) fn af(&self) -> u16 {
        u16::from_be_bytes([self.a, self.f])
    }
    pub(crate) fn set_bc(&mut self, v: u16) {
        [self.b, self.c] = v.to_be_bytes();
    }
    pub(crate) fn set_de(&mut self, v: u16) {
        [self.d, self.e] = v.to_be_bytes();
    }
    pub(crate) fn set_hl(&mut self, v: u16) {
        [self.h, self.l] = v.to_be_bytes();
    }
    pub(crate) fn set_af(&mut self, v: u16) {
        let [a, f] = v.to_be_bytes();
        self.a = a;
        self.f = f & 0xF0;
    }

    /// B, C, D, E, H, L and A by an opcode's index for them: not 6, which is (HL).
    #[inline(always)]
    pub(crate) fn reg(&self, index: u8) -> u8 {
        match index & 7 {
            0 => self.b,
            1 => self.c,
            2 => self.d,
            3 => self.e,
            4 => self.h,
            5 => self.l,
            _ => self.a,
        }
    }

    #[inline(always)]
    pub(crate) fn set_reg(&mut self, index: u8, value: u8) {
        match index & 7 {
            0 => self.b = value,
            1 => self.c = value,
            2 => self.d = value,
            3 => self.e = value,
            4 => self.h = value,
            5 => self.l = value,
            _ => self.a = value,
        }
    }

    #[inline(always)]
    pub(crate) fn flag(&self, mask: u8) -> bool {
        self.f & mask != 0
    }

    #[inline(always)]
    pub(crate) fn set_flags(&mut self, z: bool, n: bool, h: bool, c: bool) {
        self.f = (z as u8) << 7 | (n as u8) << 6 | (h as u8) << 5 | (c as u8) << 4;
    }

    #[inline(always)]
    pub(crate) fn condition(&self, cc: u8) -> bool {
        match cc & 3 {
            0 => !self.flag(Z),
            1 => self.flag(Z),
            2 => !self.flag(C),
            _ => self.flag(C),
        }
    }

    #[inline(always)]
    pub(crate) fn pair(&self, index: u8) -> u16 {
        match index & 3 {
            0 => self.bc(),
            1 => self.de(),
            2 => self.hl(),
            _ => self.sp,
        }
    }

    #[inline(always)]
    pub(crate) fn set_pair(&mut self, index: u8, value: u16) {
        match index & 3 {
            0 => self.set_bc(value),
            1 => self.set_de(value),
            2 => self.set_hl(value),
            _ => self.sp = value,
        }
    }

    #[inline(always)]
    pub(crate) fn alu(&mut self, op: u8, value: u8) {
        let a = self.a;
        let carry = self.flag(C) as u8;
        match op & 7 {
            0 | 1 => {
                let c = if op & 7 == 1 { carry } else { 0 };
                let sum = a as u16 + value as u16 + c as u16;
                let result = sum as u8;
                self.set_flags(
                    result == 0,
                    false,
                    (a & 0xF) + (value & 0xF) + c > 0xF,
                    sum > 0xFF,
                );
                self.a = result;
            }
            2 | 3 | 7 => {
                let c = if op & 7 == 3 { carry } else { 0 };
                let result = a.wrapping_sub(value).wrapping_sub(c);
                let half = (a & 0xF) < (value & 0xF) + c;
                let borrow = (a as u16) < value as u16 + c as u16;
                self.set_flags(result == 0, true, half, borrow);
                if op & 7 != 7 {
                    self.a = result;
                }
            }
            4 => {
                self.a = a & value;
                self.set_flags(self.a == 0, false, true, false);
            }
            5 => {
                self.a = a ^ value;
                self.set_flags(self.a == 0, false, false, false);
            }
            _ => {
                self.a = a | value;
                self.set_flags(self.a == 0, false, false, false);
            }
        }
    }

    #[inline(always)]
    pub(crate) fn daa(&mut self) {
        let mut a = self.a;
        let mut carry = self.flag(C);
        if self.flag(N) {
            if carry {
                a = a.wrapping_sub(0x60);
            }
            if self.flag(H) {
                a = a.wrapping_sub(0x06);
            }
        } else {
            if carry || a > 0x99 {
                a = a.wrapping_add(0x60);
                carry = true;
            }
            if self.flag(H) || a & 0x0F > 0x09 {
                a = a.wrapping_add(0x06);
            }
        }
        let n = self.flag(N);
        self.set_flags(a == 0, n, false, carry);
        self.a = a;
    }

    /// RLC, RRC, RL, RR, SLA, SRA, SWAP, SRL by index; sets all flags.
    #[inline(always)]
    pub(crate) fn rotate(&mut self, op: u8, value: u8) -> u8 {
        let carry_in = self.flag(C) as u8;
        let (result, carry) = match op & 7 {
            0 => (value.rotate_left(1), value & 0x80 != 0),
            1 => (value.rotate_right(1), value & 1 != 0),
            2 => (value << 1 | carry_in, value & 0x80 != 0),
            3 => (value >> 1 | carry_in << 7, value & 1 != 0),
            4 => (value << 1, value & 0x80 != 0),
            5 => (value >> 1 | value & 0x80, value & 1 != 0),
            6 => (value.rotate_left(4), false),
            _ => (value >> 1, value & 1 != 0),
        };
        self.set_flags(result == 0, false, false, carry);
        result
    }

    /// SP plus a signed offset, with the flags of the low byte's sum.
    #[inline(always)]
    pub(crate) fn add_to_sp(&mut self, offset: u8) -> u16 {
        let sp = self.sp;
        let half = (sp & 0xF) + (offset as u16 & 0xF) > 0xF;
        let carry = (sp & 0xFF) + offset as u16 > 0xFF;
        self.set_flags(false, false, half, carry);
        sp.wrapping_add(offset as i8 as u16)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Running,
    Halted,
    Stopped,
    Locked,
}

#[derive(Clone, Debug)]
pub struct Cpu {
    pub regs: Registers,
    pub ime: bool,
    ime_next: bool,
    state: State,
    // An opcode HALT fetched with PC held on it, still to run.
    held: Option<u8>,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu {
    pub fn new() -> Self {
        Self {
            regs: Registers::default(),
            ime: false,
            ime_next: false,
            state: State::Running,
            held: None,
        }
    }

    /// True while EI's one-instruction delay is pending.
    #[cfg(test)]
    pub fn ime_pending(&self) -> bool {
        self.ime_next
    }

    #[cfg(test)]
    pub fn set_ime_pending(&mut self, pending: bool) {
        self.ime_next = pending;
    }

    /// Runs one instruction, one interrupt dispatch, or one cycle while halted or stopped.
    #[cfg(any(debug_assertions, test))]
    pub fn step(&mut self, bus: &mut impl Bus) {
        self.step_inline(bus);
    }

    /// Whether the next step is an instruction's, with no change to IME on the way.
    pub(crate) fn runs_plainly(&self) -> bool {
        self.state == State::Running && self.held.is_none() && !self.ime_next
    }

    #[inline(always)]
    pub(crate) fn step_inline(&mut self, bus: &mut impl Bus) {
        if let Some(opcode) = self.next_opcode(bus) {
            self.execute(opcode, bus);
        }
    }

    // The opcode to execute, none if the step is spent without one.
    #[inline(always)]
    fn next_opcode(&mut self, bus: &mut impl Bus) -> Option<u8> {
        if self.state != State::Running {
            return self.next_opcode_asleep(bus);
        }
        if self.held.is_some() {
            return self.held.take();
        }

        let ime = self.ime;
        if self.ime_next {
            self.ime_next = false;
            self.ime = true;
        }

        let opcode = self.fetch(bus);
        bus.opcode_fetched();
        if ime && bus.interrupts_at_fetch() != 0 {
            self.regs.pc = self.regs.pc.wrapping_sub(1);
            self.dispatch(bus);
            return None;
        }
        Some(opcode)
    }

    #[inline(never)]
    fn next_opcode_asleep(&mut self, bus: &mut impl Bus) -> Option<u8> {
        match self.state {
            State::Locked => bus.idle(),
            State::Stopped => {
                if bus.wakes_from_stop() {
                    self.state = State::Running;
                }
                bus.idle();
            }
            State::Halted => {
                bus.idle_halted();
                if bus.interrupts_at_halt() == 0 {
                    return None;
                }
                // The cycle that woke the CPU was its fetch of the next opcode.
                self.state = State::Running;
                if let Some(opcode) = self.held.take() {
                    bus.run_held_vram_dma();
                    return Some(opcode);
                }
                bus.opcode_fetched();
                if self.ime {
                    self.dispatch(bus);
                    return None;
                }
                let opcode = bus.peek(self.regs.pc);
                self.regs.pc = self.regs.pc.wrapping_add(1);
                return Some(opcode);
            }
            State::Running => {}
        }
        None
    }

    // The four M-cycles after the fetch that saw the interrupt, a dispatch's first: two of
    // waiting, then PC's two bytes.
    fn dispatch(&mut self, bus: &mut impl Bus) {
        self.ime = false;
        self.ime_next = false;
        bus.idle();
        bus.idle_at(self.regs.sp);
        let [hi, lo] = self.regs.pc.to_be_bytes();
        self.regs.sp = self.regs.sp.wrapping_sub(1);
        bus.write(self.regs.sp, hi);
        // Pushing PC's high byte can overwrite IE and cancel the dispatch; the low byte comes too
        // late to.
        let enabled = bus.enabled_interrupts();
        let pending = bus.pending_interrupts();
        self.regs.sp = self.regs.sp.wrapping_sub(1);
        bus.write(self.regs.sp, lo);
        // The vector goes to the highest priority among those and any sampled in this last cycle.
        let latest = pending | bus.flags_at_fetch() & enabled;
        let served = (pending != 0).then(|| latest.trailing_zeros() as u8);
        self.regs.pc = served.map_or(0, |bit| 0x40 + 8 * bit as u16);
        if let Some(bit) = served {
            bus.acknowledge_interrupt(bit);
        }
    }

    #[inline(always)]
    fn fetch(&mut self, bus: &mut impl Bus) -> u8 {
        let value = bus.read_stepping(self.regs.pc);
        self.regs.pc = self.regs.pc.wrapping_add(1);
        value
    }

    #[inline(always)]
    fn fetch16(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = self.fetch(bus);
        let hi = self.fetch(bus);
        u16::from_le_bytes([lo, hi])
    }

    fn push(&mut self, bus: &mut impl Bus, value: u16) {
        let [hi, lo] = value.to_be_bytes();
        self.regs.sp = self.regs.sp.wrapping_sub(1);
        bus.write(self.regs.sp, hi);
        self.regs.sp = self.regs.sp.wrapping_sub(1);
        bus.write(self.regs.sp, lo);
    }

    fn pop(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = bus.read_stepping(self.regs.sp);
        self.regs.sp = self.regs.sp.wrapping_add(1);
        let hi = bus.read(self.regs.sp);
        self.regs.sp = self.regs.sp.wrapping_add(1);
        u16::from_le_bytes([lo, hi])
    }

    fn reg(&mut self, bus: &mut impl Bus, index: u8) -> u8 {
        match index & 7 {
            0 => self.regs.b,
            1 => self.regs.c,
            2 => self.regs.d,
            3 => self.regs.e,
            4 => self.regs.h,
            5 => self.regs.l,
            6 => bus.read(self.regs.hl()),
            _ => self.regs.a,
        }
    }

    fn set_reg(&mut self, bus: &mut impl Bus, index: u8, value: u8) {
        match index & 7 {
            0 => self.regs.b = value,
            1 => self.regs.c = value,
            2 => self.regs.d = value,
            3 => self.regs.e = value,
            4 => self.regs.h = value,
            5 => self.regs.l = value,
            6 => bus.write(self.regs.hl(), value),
            _ => self.regs.a = value,
        }
    }

    fn add_sp_offset(&mut self, bus: &mut impl Bus) -> u16 {
        let offset = self.fetch(bus);
        self.regs.add_to_sp(offset)
    }

    // `execute` from within itself.
    #[inline(never)]
    fn execute_apart(&mut self, opcode: u8, bus: &mut impl Bus) {
        self.execute(opcode, bus);
    }

    #[inline(always)]
    fn execute(&mut self, opcode: u8, bus: &mut impl Bus) {
        let y = (opcode >> 3) & 7;
        let z = opcode & 7;
        let p = y >> 1;
        match opcode {
            0x00 => {}
            0x10 => {
                if bus.speed_switch_armed() {
                    // The byte after STOP is fetched as an opcode before the switch stalls.
                    let next = self.fetch(bus);
                    bus.opcode_fetched();
                    let held = bus.vram_dma_due();
                    bus.stop();
                    if held {
                        self.execute_apart(next, bus);
                    }
                } else {
                    bus.stop();
                    self.state = State::Stopped;
                }
            }
            0x76 => {
                // The next opcode's fetch, PC held: an interrupt sampled on it returns to this
                // HALT, or with IME off lets that opcode run without PC advancing.
                bus.idle();
                bus.opcode_fetched();
                if bus.interrupts_at_fetch() == 0 {
                    if bus.vram_dma_due() {
                        self.held = Some(bus.peek(self.regs.pc));
                    }
                    // A halted CPU first samples interrupts a cycle later.
                    bus.idle_halting();
                    self.state = State::Halted;
                } else if self.ime {
                    self.regs.pc = self.regs.pc.wrapping_sub(1);
                    self.dispatch(bus);
                } else {
                    self.held = Some(bus.peek(self.regs.pc));
                }
            }
            0x40..=0x7F => {
                let value = self.reg(bus, z);
                self.set_reg(bus, y, value);
            }
            0x80..=0xBF => {
                let value = self.reg(bus, z);
                self.regs.alu(y, value);
            }
            0xC6 | 0xCE | 0xD6 | 0xDE | 0xE6 | 0xEE | 0xF6 | 0xFE => {
                let value = self.fetch(bus);
                self.regs.alu(y, value);
            }
            0x06 | 0x0E | 0x16 | 0x1E | 0x26 | 0x2E | 0x36 | 0x3E => {
                let value = self.fetch(bus);
                self.set_reg(bus, y, value);
            }
            0x04 | 0x0C | 0x14 | 0x1C | 0x24 | 0x2C | 0x34 | 0x3C => {
                let result = self.reg(bus, y).wrapping_add(1);
                self.set_reg(bus, y, result);
                let c = self.regs.flag(C);
                self.regs
                    .set_flags(result == 0, false, result & 0xF == 0, c);
            }
            0x05 | 0x0D | 0x15 | 0x1D | 0x25 | 0x2D | 0x35 | 0x3D => {
                let result = self.reg(bus, y).wrapping_sub(1);
                self.set_reg(bus, y, result);
                let c = self.regs.flag(C);
                self.regs
                    .set_flags(result == 0, true, result & 0xF == 0xF, c);
            }
            0x01 | 0x11 | 0x21 | 0x31 => {
                let value = self.fetch16(bus);
                self.regs.set_pair(p, value);
            }
            0x03 | 0x13 | 0x23 | 0x33 => {
                bus.idle_at(self.regs.pair(p));
                self.regs.set_pair(p, self.regs.pair(p).wrapping_add(1));
            }
            0x0B | 0x1B | 0x2B | 0x3B => {
                bus.idle_at(self.regs.pair(p));
                self.regs.set_pair(p, self.regs.pair(p).wrapping_sub(1));
            }
            0x09 | 0x19 | 0x29 | 0x39 => {
                bus.idle();
                let hl = self.regs.hl();
                let value = self.regs.pair(p);
                let (result, carry) = hl.overflowing_add(value);
                let z = self.regs.flag(Z);
                self.regs
                    .set_flags(z, false, (hl & 0xFFF) + (value & 0xFFF) > 0xFFF, carry);
                self.regs.set_hl(result);
            }
            0x02 => bus.write(self.regs.bc(), self.regs.a),
            0x12 => bus.write(self.regs.de(), self.regs.a),
            0x22 | 0x32 => {
                let hl = self.regs.hl();
                bus.write(hl, self.regs.a);
                self.regs.set_hl(if opcode == 0x22 {
                    hl.wrapping_add(1)
                } else {
                    hl.wrapping_sub(1)
                });
            }
            0x0A => self.regs.a = bus.read(self.regs.bc()),
            0x1A => self.regs.a = bus.read(self.regs.de()),
            0x2A | 0x3A => {
                let hl = self.regs.hl();
                self.regs.a = bus.read_stepping(hl);
                self.regs.set_hl(if opcode == 0x2A {
                    hl.wrapping_add(1)
                } else {
                    hl.wrapping_sub(1)
                });
            }
            0x08 => {
                let addr = self.fetch16(bus);
                let [hi, lo] = self.regs.sp.to_be_bytes();
                bus.write(addr, lo);
                bus.write(addr.wrapping_add(1), hi);
            }
            0x07 | 0x0F | 0x17 | 0x1F => {
                self.regs.a = self.regs.rotate(y, self.regs.a);
                self.regs.f &= !Z;
            }
            0x27 => self.regs.daa(),
            0x2F => {
                self.regs.a = !self.regs.a;
                self.regs.f |= N | H;
            }
            0x37 => self.regs.f = (self.regs.f & Z) | C,
            0x3F => self.regs.f = (self.regs.f & (Z | C)) ^ C,
            0x18 => self.jump_relative(bus, true),
            0x20 | 0x28 | 0x30 | 0x38 => {
                let taken = self.regs.condition(y);
                self.jump_relative(bus, taken);
            }
            0xC3 => {
                let addr = self.fetch16(bus);
                bus.idle();
                self.regs.pc = addr;
            }
            0xC2 | 0xCA | 0xD2 | 0xDA => {
                let addr = self.fetch16(bus);
                if self.regs.condition(y) {
                    bus.idle();
                    self.regs.pc = addr;
                }
            }
            0xE9 => self.regs.pc = self.regs.hl(),
            0xCD => {
                let addr = self.fetch16(bus);
                bus.idle_at(self.regs.sp);
                self.push(bus, self.regs.pc);
                self.regs.pc = addr;
            }
            0xC4 | 0xCC | 0xD4 | 0xDC => {
                let addr = self.fetch16(bus);
                if self.regs.condition(y) {
                    bus.idle_at(self.regs.sp);
                    self.push(bus, self.regs.pc);
                    self.regs.pc = addr;
                }
            }
            0xC9 | 0xD9 => {
                self.regs.pc = self.pop(bus);
                bus.idle();
                if opcode == 0xD9 {
                    self.ime = true;
                }
            }
            0xC0 | 0xC8 | 0xD0 | 0xD8 => {
                bus.idle();
                if self.regs.condition(y) {
                    self.regs.pc = self.pop(bus);
                    bus.idle();
                }
            }
            0xC7 | 0xCF | 0xD7 | 0xDF | 0xE7 | 0xEF | 0xF7 | 0xFF => {
                bus.idle_at(self.regs.sp);
                self.push(bus, self.regs.pc);
                self.regs.pc = y as u16 * 8;
            }
            0xC1 | 0xD1 | 0xE1 => {
                let value = self.pop(bus);
                self.regs.set_pair(p, value);
            }
            0xF1 => {
                let value = self.pop(bus);
                self.regs.set_af(value);
            }
            0xC5 | 0xD5 | 0xE5 | 0xF5 => {
                bus.idle_at(self.regs.sp);
                let value = if opcode == 0xF5 {
                    self.regs.af()
                } else {
                    self.regs.pair(p)
                };
                self.push(bus, value);
            }
            0xE0 => {
                let offset = self.fetch(bus);
                bus.write(0xFF00 | offset as u16, self.regs.a);
            }
            0xF0 => {
                let offset = self.fetch(bus);
                self.regs.a = bus.read(0xFF00 | offset as u16);
            }
            0xE2 => bus.write(0xFF00 | self.regs.c as u16, self.regs.a),
            0xF2 => self.regs.a = bus.read(0xFF00 | self.regs.c as u16),
            0xEA => {
                let addr = self.fetch16(bus);
                bus.write(addr, self.regs.a);
            }
            0xFA => {
                let addr = self.fetch16(bus);
                self.regs.a = bus.read(addr);
            }
            0xE8 => {
                self.regs.sp = self.add_sp_offset(bus);
                bus.idle();
                bus.idle();
            }
            0xF8 => {
                let value = self.add_sp_offset(bus);
                bus.idle();
                self.regs.set_hl(value);
            }
            0xF9 => {
                bus.idle();
                self.regs.sp = self.regs.hl();
            }
            0xF3 => {
                self.ime = false;
                self.ime_next = false;
            }
            0xFB => self.ime_next = true,
            0xCB => {
                let op = self.fetch(bus);
                self.execute_cb(op, bus);
            }
            _ => self.state = State::Locked,
        }
    }

    #[inline(always)]
    fn jump_relative(&mut self, bus: &mut impl Bus, taken: bool) {
        let offset = self.fetch(bus) as i8;
        if taken {
            bus.idle();
            self.regs.pc = self.regs.pc.wrapping_add(offset as u16);
        }
    }

    fn execute_cb(&mut self, op: u8, bus: &mut impl Bus) {
        let y = (op >> 3) & 7;
        let z = op & 7;
        let value = self.reg(bus, z);
        match op >> 6 {
            0 => {
                let result = self.regs.rotate(y, value);
                self.set_reg(bus, z, result);
            }
            1 => {
                let c = self.regs.flag(C);
                self.regs.set_flags(value & (1 << y) == 0, false, true, c);
            }
            2 => self.set_reg(bus, z, value & !(1 << y)),
            _ => self.set_reg(bus, z, value | (1 << y)),
        }
    }
}

crate::state::snapshot!(Registers {
    a: u8,
    f: u8,
    b: u8,
    c: u8,
    d: u8,
    e: u8,
    h: u8,
    l: u8,
    sp: u16,
    pc: u16
});
crate::state::snapshot_enum!(State {
    Running,
    Halted,
    Stopped,
    Locked
});
crate::state::snapshot!(Cpu {
    regs: Registers,
    ime: bool,
    ime_next: bool,
    state: State,
    held: Option<u8>,
});
