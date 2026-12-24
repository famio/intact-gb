#[derive(Clone, Copy, PartialEq)]
pub struct Timer {
    counter: u16,
    tima: u8,
    tma: u8,
    tac: u8,
    overflowed: bool,
    reloaded: bool,
}

fn apu_bit(double_speed: bool) -> u16 {
    if double_speed { 0x2000 } else { 0x1000 }
}

fn serial_bit(fast: bool) -> u16 {
    if fast { 0x04 } else { 0x80 }
}

impl Timer {
    pub fn new(counter: u16) -> Self {
        Self {
            counter,
            tima: 0,
            tma: 0,
            tac: 0xF8,
            overflowed: false,
            reloaded: false,
        }
    }

    /// DIV bit 4, or bit 5 in double speed, whose falling edge clocks the APU's frame sequencer.
    pub fn apu_clock(&self, double_speed: bool) -> bool {
        self.counter & apu_bit(double_speed) != 0
    }

    /// That bit an M-cycle on.
    pub fn next_apu_clock(&self, double_speed: bool) -> bool {
        self.counter.wrapping_add(4) & apu_bit(double_speed) != 0
    }

    /// The M-cycles until that bit next falls, if nothing writes DIV.
    pub fn cycles_to_apu_clock(&self, double_speed: bool) -> u16 {
        let period = apu_bit(double_speed) * 2;
        (period - self.counter % period).div_ceil(4)
    }

    /// The bit whose falls drive the serial clock's last divider stage: bit 7 of the system
    /// counter, or bit 2 for a CGB's fast clock.
    pub fn serial_clock(&self, fast: bool) -> bool {
        self.counter & serial_bit(fast) != 0
    }

    // The counter's bit TIMA counts the falls of, none with the timer off.
    fn tima_bit(&self) -> u16 {
        const BITS: [u16; 4] = [9, 3, 5, 7];
        if self.tac & 4 != 0 {
            1 << BITS[self.tac as usize & 3]
        } else {
            0
        }
    }

    fn signal(&self) -> bool {
        self.counter & self.tima_bit() != 0
    }

    fn increment(&mut self) {
        let (value, overflow) = self.tima.overflowing_add(1);
        self.tima = value;
        self.overflowed = overflow;
    }

    // An overflow caused by a DIV or TAC write reloads within the same M-cycle.
    fn increment_from_write(&mut self) -> bool {
        self.increment();
        if !self.overflowed {
            return false;
        }
        self.overflowed = false;
        self.tima = self.tma;
        self.reloaded = true;
        true
    }

    /// Advances one M-cycle; returns true when the timer interrupt fires.
    pub fn tick(&mut self) -> bool {
        self.advance(self.counter.wrapping_add(4))
    }

    /// The counter's bits that clock anything as they fall: TIMA as TAC stands, the APU's frame
    /// sequencer and the serial port. Whatever else comes to go by a bit must join them.
    pub fn watched(&self, double_speed: bool, fast_serial: bool) -> u16 {
        self.tima_bit() | apu_bit(double_speed) | serial_bit(fast_serial)
    }

    /// Counts an M-cycle in which nothing but the count happens: no bit of `watched` changes
    /// and no overflow waits. Otherwise does nothing and answers false.
    pub fn tick_quietly(&mut self, watched: u16) -> bool {
        let counter = self.counter.wrapping_add(4);
        if self.overflowed || (self.counter ^ counter) & watched != 0 {
            return false;
        }
        #[cfg(any(debug_assertions, test))]
        {
            let (mut full, tima) = (Timer { ..*self }, self.tima);
            assert!(!full.advance(counter) && full.tima == tima && !full.overflowed);
        }
        self.reloaded = false;
        self.counter = counter;
        true
    }

    /// The counter's bits whose falls clock the APU's frame sequencer and, if `serial` is given
    /// with whether its clock is the fast one, the serial port.
    pub fn clocks(double_speed: bool, serial: Option<bool>) -> u16 {
        apu_bit(double_speed) | serial.map_or(0, serial_bit)
    }

    // M-cycles from this one on ahead of the one in which `bit` next falls.
    fn cycles_to_fall(&self, bit: u16) -> u32 {
        let span = 2 * bit as u32;
        (span - 1 - (self.counter as u32 & (span - 1))) / 4
    }

    /// M-cycles from this one on ahead of the one in which the serial clock's bit falls for the
    /// `nth` time.
    pub fn cycles_to_serial_fall(&self, fast: bool, nth: u32) -> u32 {
        let bit = serial_bit(fast);
        self.cycles_to_fall(bit) + (nth - 1) * (bit as u32 / 2)
    }

    /// How often the serial clock's bit falls in the next `cycles` M-cycles.
    pub fn serial_falls(&self, fast: bool, cycles: u32) -> u32 {
        self.falls(serial_bit(fast), cycles)
    }

    fn falls(&self, bit: u16, cycles: u32) -> u32 {
        let span = bit.trailing_zeros() + 1;
        ((self.counter as u32 + 4 * cycles) >> span) - (self.counter as u32 >> span)
    }

    /// How many M-cycles from this one on only count, TIMA with them: in none does a bit of
    /// `clocks` fall or TIMA overflow or reload.
    pub fn quiet_cycles(&self, clocks: u16) -> u32 {
        if self.overflowed {
            return 0;
        }
        let (mut cycles, mut left) = (u32::MAX, clocks);
        while left != 0 {
            let bit = left.isolate_lowest_one();
            cycles = cycles.min(self.cycles_to_fall(bit));
            left ^= bit;
        }
        let tima = self.tima_bit();
        if tima != 0 {
            // TIMA overflows on the fall after it reaches $FF.
            let falls = 0xFF - self.tima as u32;
            cycles = cycles.min(self.cycles_to_fall(tima) + falls * (tima as u32 / 2));
        }
        cycles
    }

    /// Ticks an M-cycle that should be quiet: whether the serial clock's bit fell in it, or
    /// none if it was not quiet, a bit of `clocks` falling or TIMA overflowing or reloading.
    #[cfg(any(debug_assertions, test))]
    pub fn tick_watching(&mut self, clocks: u16, fast_serial: bool) -> Option<bool> {
        let before = self.counter;
        let raised = self.tick() || self.overflowed || self.reloaded;
        let fell = before & !self.counter;
        (!raised && fell & clocks == 0).then_some(fell & serial_bit(fast_serial) != 0)
    }

    /// Counts that many of them at once.
    pub fn pass_quietly(&mut self, cycles: u32) {
        if cycles == 0 {
            return;
        }
        let tima = self.tima_bit();
        if tima != 0 {
            self.tima += self.falls(tima, cycles) as u8;
        }
        self.reloaded = false;
        self.counter = self.counter.wrapping_add((cycles * 4) as u16);
    }

    /// An M-cycle in which the counter restarts from zero instead of counting.
    pub fn restart(&mut self) -> bool {
        self.advance(0)
    }

    fn advance(&mut self, counter: u16) -> bool {
        self.reloaded = false;
        let mut interrupt = false;
        if self.overflowed {
            self.overflowed = false;
            self.tima = self.tma;
            self.reloaded = true;
            interrupt = true;
        }
        let before = self.signal();
        self.counter = counter;
        if before && !self.signal() {
            self.increment();
        }
        interrupt
    }

    /// Clears DIV alone, as a speed switch does ahead of restarting the counter. Returns true
    /// when that raises the timer interrupt.
    pub fn clear_div(&mut self) -> bool {
        let before = self.signal();
        self.counter &= 0x00FF;
        before && !self.signal() && self.increment_from_write()
    }

    pub fn read(&self, addr: u16) -> u8 {
        match addr {
            0xFF04 => (self.counter >> 8) as u8,
            0xFF05 => self.tima,
            0xFF06 => self.tma,
            _ => self.tac | 0xF8,
        }
    }

    /// Returns true when the write itself raises the timer interrupt.
    pub fn write(&mut self, addr: u16, value: u8) -> bool {
        match addr {
            0xFF04 => {
                let before = self.signal();
                self.counter = 0;
                if before {
                    return self.increment_from_write();
                }
            }
            0xFF05 => {
                if !self.reloaded {
                    self.tima = value;
                    self.overflowed = false;
                }
            }
            0xFF06 => {
                self.tma = value;
                if self.reloaded {
                    self.tima = value;
                }
            }
            _ => {
                let before = self.signal();
                self.tac = value | 0xF8;
                if before && !self.signal() {
                    return self.increment_from_write();
                }
            }
        }
        false
    }
}

crate::state::snapshot!(Timer {
    counter: u16,
    tima: u8,
    tma: u8,
    tac: u8,
    overflowed: bool,
    reloaded: bool
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_apu_clock_falls_when_it_is_said_to() {
        for double_speed in [false, true] {
            for start in (0..0x4000).step_by(0x3C) {
                let mut timer = Timer::new(start);
                let cycles = timer.cycles_to_apu_clock(double_speed);
                (1..cycles).for_each(|_| {
                    timer.tick();
                });
                let before = timer.apu_clock(double_speed);
                timer.tick();
                assert!(before && !timer.apu_clock(double_speed), "from {start:04X}");
            }
        }
    }

    #[test]
    fn quiet_cycles_passed_together_leave_what_each_ticked_alone_does() {
        let mut seed = 1u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 8
        };
        let mut passed = 0;
        for _ in 0..20_000 {
            let mut timer = Timer::new(next() as u16);
            timer.tima = next() as u8;
            timer.tac = 0xF8 | next() as u8 & 7;
            let fast = next() & 1 != 0;
            let clocks = Timer::clocks(next() & 1 != 0, (next() & 1 != 0).then_some(fast));
            let quiet = timer.quiet_cycles(clocks);
            let cycles = quiet.min(next() % 5000);
            let (mut each, mut falls) = (timer, 0);
            for _ in 0..cycles {
                let before = each.counter;
                assert!(
                    !each.tick() && !each.overflowed,
                    "an overflow in a quiet cycle"
                );
                assert!(
                    before & !each.counter & clocks == 0,
                    "a clock fell in a quiet cycle"
                );
                falls += u32::from(before & !each.counter & serial_bit(fast) != 0);
            }
            assert!(timer.serial_falls(fast, cycles) == falls);
            timer.pass_quietly(cycles);
            assert!(timer == each);
            // The cycle after the last quiet one is not.
            let before = each.counter;
            let raised = each.tick() || each.overflowed;
            let clocked = before & !each.counter & clocks != 0;
            assert!(
                cycles < quiet || raised || clocked,
                "a quiet cycle left out"
            );
            passed += cycles;
        }
        assert!(passed > 1_000_000, "{passed} cycles pass too few");
    }
}
