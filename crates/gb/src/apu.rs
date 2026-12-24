const DUTY: [u8; 4] = [0b0000_0001, 0b1000_0001, 0b1000_0111, 0b0111_1110];
const NOISE_DIVISORS: [u32; 8] = [8, 16, 32, 48, 64, 80, 96, 112];
/// The largest `Apu::level`: four channels at ±15, times a master volume of 8.
pub const FULL_SCALE: i32 = 4 * 15 * 8;
// Wave timing in T-cycles, fitted to Blargg's dmg_sound 09, 10 and 12 together.
const WAVE_TRIGGER_DELAY: i32 = 6;
const WAVE_ACCESS_WINDOW: u64 = 2;
const WAVE_RETRIGGER_WINDOW: i32 = 2;
// T-cycles a pulse channel's first step after a trigger is late by, fitted to gambatte's
// ch1_duty0_pos6_to_pos7_timing. In double speed it is two less for a write halfway between two
// ticks of the channel's 1 MHz clock.
const PULSE_TRIGGER_DELAY: i32 = 5;
const PULSE_TRIGGER_DELAY_DOUBLE_SPEED: i32 = 8;
// How much less late it is on a channel already playing (SameSuite's channel_1_restart).
const PULSE_RETRIGGER_LEAD: i32 = 4;
// How long a return from double speed holds the channels, fitted to its speedchange ROMs.
const SPEED_RETURN_HELD: i32 = 3;
// Bits that always read back as 1, for $FF10-$FF2F.
const READ_MASK: [u8; 0x20] = [
    0x80, 0x3F, 0x00, 0xFF, 0xBF, 0xFF, 0x3F, 0x00, 0xFF, 0xBF, 0x7F, 0xFF, 0x9F, 0xFF, 0xBF, 0xFF,
    0xFF, 0x00, 0x00, 0xBF, 0x00, 0x00, 0x70, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
];

#[derive(Clone, Copy, Default)]
struct Length {
    counter: u16,
    enabled: bool,
}

impl Length {
    /// Returns false when the counter runs out and stops the channel.
    fn clock(&mut self) -> bool {
        if self.enabled && self.counter > 0 {
            self.counter -= 1;
            return self.counter > 0;
        }
        true
    }

    /// Handles the length-enable and trigger bits of an NRx4 write; returns false
    /// when the extra clock this can cause stops the channel.
    fn write_control(&mut self, value: u8, max: u16, extra_clock: bool) -> bool {
        let was_enabled = self.enabled;
        self.enabled = value & 0x40 != 0;
        let trigger = value & 0x80 != 0;
        let mut keeps_running = true;
        if extra_clock && !was_enabled && self.enabled && self.counter > 0 {
            self.counter -= 1;
            keeps_running = self.counter > 0 || trigger;
        }
        if trigger && self.counter == 0 {
            self.counter = if self.enabled && extra_clock {
                max - 1
            } else {
                max
            };
        }
        keeps_running
    }
}

#[derive(Clone, Copy, Default)]
struct Envelope {
    initial: u8,
    up: bool,
    period: u8,
    volume: u8,
    timer: u8,
}

impl Envelope {
    fn write(&mut self, value: u8) {
        self.initial = value >> 4;
        self.up = value & 8 != 0;
        self.period = value & 7;
    }

    fn trigger(&mut self, late: u8) {
        self.volume = self.initial;
        self.timer = self.period + late;
    }

    fn clock(&mut self) {
        if self.period == 0 {
            return;
        }
        self.timer = self.timer.saturating_sub(1);
        if self.timer == 0 {
            self.timer = self.period;
            if self.up && self.volume < 15 {
                self.volume += 1;
            } else if !self.up && self.volume > 0 {
                self.volume -= 1;
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Sweep {
    period: u8,
    negate: bool,
    shift: u8,
    timer: u8,
    enabled: bool,
    shadow: u16,
    negated_since_trigger: bool,
}

impl Sweep {
    fn reload(&mut self) {
        self.timer = if self.period == 0 { 8 } else { self.period };
    }

    /// The next frequency, or None when it overflows and stops the channel.
    fn next(&mut self) -> Option<u16> {
        let delta = self.shadow >> self.shift;
        let next = if self.negate {
            self.negated_since_trigger = true;
            self.shadow - delta
        } else {
            self.shadow + delta
        };
        (next <= 2047).then_some(next)
    }
}

/// When a register write happens, as far as a trigger's timing goes by it.
#[derive(Clone, Copy, Default)]
pub struct Moment {
    /// The M-cycles to DIV's next edge for the frame sequencer, 1 being the one after the write's.
    pub clock_in: Option<u16>,
    pub double_speed: bool,
}

// What a trigger puts off: the first step in T-cycles, the rest in their own clocks.
struct Late {
    step: i32,
    envelope: u8,
    sweep: u8,
}

#[derive(Clone, Copy, Default)]
struct Square {
    on: bool,
    dac: bool,
    duty: u8,
    length: Length,
    envelope: Envelope,
    frequency: u16,
    timer: i32,
    position: u8,
    // Whether the duty cycle was high at the last step, which is as far as the output follows it:
    // low until the first step after the APU comes on (Pan Docs, "Audio Details"), and unmoved by
    // a new duty until the next (gambatte's ch1_duty0_to_duty3_pos3).
    high: bool,
    sweep: Sweep,
    // The sweep has overflowed on the frame sequencer's clock: the channel stops an M-cycle on.
    stopping: bool,
}

impl Square {
    fn period(&self) -> i32 {
        (2048 - self.frequency as i32) * 4
    }

    // Whether the channel stepped, which changes its output.
    fn tick(&mut self, cycles: i32) -> bool {
        if !self.on {
            return false;
        }
        self.timer -= cycles;
        let stepped = self.timer <= 0;
        while self.timer <= 0 {
            self.timer += self.period();
            self.step(1);
        }
        stepped
    }

    fn step(&mut self, steps: u32) {
        self.position = ((self.position as u32 + steps) & 7) as u8;
        self.high = DUTY[self.duty as usize] >> (7 - self.position) & 1 != 0;
    }

    // How many steps on its output's high bit next changes.
    fn steps_to_change(&self) -> u8 {
        // The next step's in bit 7. Every duty has both, so one of the eight differs.
        let ahead = DUTY[self.duty as usize].rotate_left(self.position as u32 + 1);
        let differs = if self.high { !ahead } else { ahead };
        differs.leading_zeros() as u8 + 1
    }

    fn output(&self) -> u8 {
        if self.on && self.high { self.envelope.volume } else { 0 }
    }

    fn trigger(&mut self, has_sweep: bool, late: Late) {
        self.timer = self.period() + late.step;
        if self.on {
            self.timer -= PULSE_RETRIGGER_LEAD;
        }
        self.on = self.dac;
        self.stopping = false;
        self.envelope.trigger(late.envelope);
        if has_sweep {
            let sweep = &mut self.sweep;
            sweep.shadow = self.frequency;
            sweep.negated_since_trigger = false;
            sweep.reload();
            sweep.timer += late.sweep;
            sweep.enabled = sweep.period != 0 || sweep.shift != 0;
            if sweep.shift != 0 && sweep.next().is_none() {
                self.on = false;
            }
        }
    }

    fn clock_sweep(&mut self) {
        let sweep = &mut self.sweep;
        sweep.timer = sweep.timer.saturating_sub(1);
        if sweep.timer > 0 {
            return;
        }
        sweep.reload();
        if !sweep.enabled || sweep.period == 0 {
            return;
        }
        match sweep.next() {
            None => self.stopping = true,
            Some(next) if sweep.shift != 0 => {
                sweep.shadow = next;
                self.frequency = next;
                self.stopping = sweep.next().is_none();
            }
            Some(_) => {}
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Wave {
    on: bool,
    dac: bool,
    length: Length,
    level: u8,
    frequency: u16,
    timer: i32,
    position: u8,
    sample: u8,
    // Cycle of the last wave RAM fetch, for the DMG's access-while-playing rules.
    fetched_at: u64,
}

impl Wave {
    fn period(&self) -> i32 {
        (2048 - self.frequency as i32) * 2
    }

    fn output(&self) -> u8 {
        if !self.on || self.level == 0 {
            return 0;
        }
        self.sample >> (self.level - 1)
    }
}

#[derive(Clone, Copy, Default)]
struct Noise {
    on: bool,
    dac: bool,
    length: Length,
    envelope: Envelope,
    shift: u8,
    narrow: bool,
    divisor: u8,
    lfsr: u16,
    timer: i32,
}

impl Noise {
    fn period(&self) -> i32 {
        (NOISE_DIVISORS[self.divisor as usize] << self.shift) as i32
    }

    fn tick(&mut self, cycles: i32) -> bool {
        if !self.on || self.shift >= 14 {
            return false;
        }
        self.timer -= cycles;
        let stepped = self.timer <= 0;
        if stepped {
            self.step(self.period());
        }
        stepped
    }

    // The steps a timer that has run out is behind by.
    #[inline]
    fn step(&mut self, period: i32) {
        while self.timer <= 0 {
            self.timer += period;
            let bit = (self.lfsr ^ self.lfsr >> 1) & 1;
            self.lfsr = self.lfsr >> 1 | bit << 14;
            if self.narrow {
                self.lfsr = self.lfsr & !0x40 | bit << 6;
            }
        }
    }

    // Steps the shift register `steps` times, up to 14 at once.
    fn shift_by(&mut self, steps: u32) {
        if self.narrow {
            for _ in 0..steps {
                let bit = (self.lfsr ^ self.lfsr >> 1) & 1;
                self.lfsr = (self.lfsr >> 1 | bit << 14) & !0x40 | bit << 6;
            }
            return;
        }
        // The bits shifted in come from bits no step of these made.
        let made = (self.lfsr ^ self.lfsr >> 1) & ((1 << steps) - 1);
        self.lfsr = self.lfsr >> steps | made << (15 - steps);
    }

    // How many steps from the next on change the output, counting that one: the bit that comes
    // to bit 0 after a step is the one above it now, up to the bits still to be shifted in. With
    // none of those differing, as many as reach the last of them, which changes nothing.
    fn steps_to_change(&self) -> u32 {
        let reach = if self.narrow { 6 } else { 14 };
        let low = self.lfsr & 1;
        let ahead = (self.lfsr >> 1 ^ low.wrapping_neg()) & ((1 << reach) - 1);
        if ahead != 0 { ahead.trailing_zeros() + 1 } else { reach }
    }

    fn output(&self) -> u8 {
        if self.on && self.lfsr & 1 == 0 {
            self.envelope.volume
        } else {
            0
        }
    }
}

pub struct Apu {
    cgb: bool,
    powered: bool,
    regs: [u8; 0x20],
    step: u8,
    // Flips with each switch to double speed; set, the frame sequencer runs an M-cycle late there.
    sequencer_lags: bool,
    // A frame sequencer clock held back an M-cycle.
    clock_due: bool,
    // Whether the pulse channels' 1 MHz clock ticks two T-cycles off `cycle`'s multiples of
    // four: it starts as the APU comes on (SameSuite's channel_1_align) and shifts with each
    // switch to double speed.
    ticks_off: bool,
    square: [Square; 2],
    wave: Wave,
    noise: Noise,
    wave_ram: [u8; 16],
    cycle: u64,
    level: [i32; 2],
    // Set by whatever may change the mix between ticks: a tick that steps no channel mixes
    // only if it is.
    unmixed: bool,
    changes: Vec<(u64, [i32; 2])>,
}

impl Apu {
    /// Power-on state: off, with wave RAM cleared.
    pub fn new(cgb: bool) -> Self {
        Self {
            cgb,
            powered: false,
            regs: [0; 0x20],
            step: 0,
            sequencer_lags: false,
            clock_due: false,
            ticks_off: false,
            square: [Square::default(); 2],
            wave: Wave::default(),
            noise: Noise::default(),
            wave_ram: [0; 16],
            cycle: 0,
            level: [0; 2],
            unmixed: true,
            changes: Vec::new(),
        }
    }

    /// The state the boot ROM hands over in: on, with channel 1 left running silently.
    /// `compatible` is a CGB's to a cartridge without CGB support.
    pub fn post_boot(cgb: bool, compatible: bool) -> Self {
        let mut apu = Self::new(cgb);
        for (addr, value) in [
            (0xFF26, 0x80),
            (0xFF11, 0x80),
            (0xFF12, 0xF3),
            (0xFF14, 0x87),
        ] {
            apu.write(addr, value);
        }
        apu.square[0].envelope.volume = 0;
        apu.write(0xFF24, 0x77);
        apu.write(0xFF25, 0xF3);
        // Channel 1 goes on with the last note's frequency. How far it and the frame sequencer
        // have come is fitted to gambatte's ch1_init_pos and ch2_init_env_counter_timing.
        // A compatible CGB hands over 2008 T-cycles later by DIV, eight of channel 1's steps.
        let (step, position, timer) = match (cgb, compatible) {
            (false, _) => (1, 2, 25),
            (true, false) => (0, 6, 149),
            (true, true) => (1, 6, 157),
        };
        apu.step = step;
        let square = &mut apu.square[0];
        square.frequency = 0x7C1;
        square.step(position);
        square.timer = timer;
        apu
    }

    /// T-cycles since power-on.
    pub fn cycle(&self) -> u64 {
        self.cycle
    }

    /// The mixed output, left and right, within ±`FULL_SCALE`.
    pub fn level(&self) -> [i32; 2] {
        self.mix()
    }

    /// Output changes since the last call, as (cycle, level); the caller must drain every frame.
    pub fn drain_changes(&mut self) -> std::vec::Drain<'_, (u64, [i32; 2])> {
        self.changes.drain(..)
    }

    /// Advances one M-cycle: four T-cycles, or two of them in double speed.
    pub fn tick(&mut self, cycles: u32) {
        self.cycle += cycles as u64;
        let cycles = cycles as i32;
        let mut remix = std::mem::take(&mut self.unmixed);
        for square in &mut self.square {
            remix |= square.tick(cycles);
        }
        remix |= self.tick_wave(cycles);
        remix |= self.noise.tick(cycles);
        if !remix {
            #[cfg(any(debug_assertions, test))]
            assert!(self.mix() == self.level, "the level is stale");
            return;
        }
        let level = self.mix();
        if level != self.level {
            self.level = level;
            self.changes.push((self.cycle, level));
        }
    }

    /// The frame sequencer's step, for telling whether it was clocked.
    #[cfg(any(debug_assertions, test))]
    pub fn sequencer_step(&self) -> u8 {
        self.step
    }

    /// A copy to tick apart from this one, with no changes of output yet.
    #[cfg(any(debug_assertions, test))]
    pub fn without_changes(&self) -> Self {
        Self {
            changes: Vec::new(),
            ..*self
        }
    }

    /// Whether this one stands where `other` does, having put out what it did last.
    #[cfg(any(debug_assertions, test))]
    pub fn same_as(&self, other: &Self) -> bool {
        use crate::state::Snapshot;
        let (mut own, mut theirs) = (Vec::new(), Vec::new());
        self.save_to(&mut own);
        other.save_to(&mut theirs);
        own == theirs && self.level == other.level && self.changes.ends_with(&other.changes)
    }

    /// Whether `start_cycle` has nothing to do until the frame sequencer is clocked again.
    pub fn settled(&self) -> bool {
        !self.clock_due && !self.square[0].stopping
    }

    /// Ticks `count` M-cycles of `cycles` each, in none of which `start_cycle` has anything to
    /// do. A channel that can be heard is looked at only on the steps that change its output;
    /// all of them step in closed form between.
    pub fn pass(&mut self, cycles: u32, mut count: u32) {
        if count > 0 && self.unmixed {
            self.tick(cycles);
            count -= 1;
        }
        if count == 0 {
            return;
        }
        let shift = cycles.trailing_zeros();
        let start = self.cycle;
        let end = (count * cycles) as i64;
        let noise_runs = self.noise.on && self.noise.shift < 14;
        let runs = [self.square[0].on, self.square[1].on, self.wave.on, noise_runs];
        if runs == [false; 4] {
            self.cycle = start + end as u64;
            return;
        }
        // Per side, the level falls by this much for each step up of a channel's digital output.
        let dacs = [
            self.square[0].dac,
            self.square[1].dac,
            self.wave.dac,
            self.noise.dac,
        ];
        let (panning, volume) = (self.regs[0x15], self.regs[0x14]);
        let weight = |ch: usize| {
            [4, 0].map(|side| {
                let heard = dacs[ch] && panning >> (side + ch) & 1 != 0;
                heard as i32 * 2 * ((volume >> side & 7) as i32 + 1)
            })
        };
        let weights = [weight(0), weight(1), weight(2), weight(3)];
        let heard = |ch: usize| weights[ch] != [0; 2];
        let audible = [
            runs[0] && self.square[0].envelope.volume != 0 && heard(0),
            runs[1] && self.square[1].envelope.volume != 0 && heard(1),
            runs[2] && self.wave.level != 0 && heard(2),
            runs[3] && self.noise.envelope.volume != 0 && heard(3),
        ];
        let periods = [
            self.square[0].period() as i64,
            self.square[1].period() as i64,
            self.wave.period() as i64,
            self.noise.period() as i64,
        ];
        // Each channel's next step, in T-cycles from the start, as its timer runs out; the step
        // that next changes its output and the M-cycle that ends in, `NEVER` for none.
        const NEVER: i64 = i64::MAX;
        let mut next = [
            self.square[0].timer as i64,
            self.square[1].timer as i64,
            self.wave.timer as i64,
            self.noise.timer as i64,
        ];
        let mut due = [NEVER; 4];
        // The steps from `next` through the one at `due`.
        let mut jump = [0u32; 4];
        let mut wave_fetched = None;
        let at = |due: i64| {
            if due == NEVER {
                NEVER
            } else {
                (due + cycles as i64 - 1) >> shift
            }
        };
        let after = |next: i64, jump: u32, period: i64| next + (jump as i64 - 1) * period;
        if audible != [false; 4] {
            for (i, square) in self.square.iter().enumerate() {
                if audible[i] {
                    jump[i] = square.steps_to_change() as u32;
                    due[i] = after(next[i], jump[i], periods[i]);
                }
            }
            let edges = if audible[2] { self.wave_edges() } else { 0 };
            if audible[2] && let Some(steps) = self.wave_steps(edges) {
                jump[2] = steps;
                due[2] = after(next[2], steps, periods[2]);
            }
            if audible[3] {
                jump[3] = self.noise.steps_to_change();
                due[3] = after(next[3], jump[3], periods[3]);
            }
            let mut ats = due.map(at);
            let mut level = self.level;
            // Takes channel `$i`'s step that changes its output, and finds its next.
            macro_rules! step {
                (square $i:literal) => {{
                    let square = &mut self.square[$i];
                    let was = square.output() as i32;
                    square.step(jump[$i]);
                    next[$i] = due[$i] + periods[$i];
                    let step = square.output() as i32 - was;
                    level[0] -= weights[$i][0] * step;
                    level[1] -= weights[$i][1] * step;
                    jump[$i] = square.steps_to_change() as u32;
                    due[$i] = after(next[$i], jump[$i], periods[$i]);
                    ats[$i] = at(due[$i]);
                }};
                (wave) => {{
                    let wave = &mut self.wave;
                    let was = wave.output() as i32;
                    wave.position = (wave.position as u32 + jump[2] & 31) as u8;
                    wave.sample = Self::nibble(&self.wave_ram, wave.position);
                    wave_fetched = Some(due[2]);
                    next[2] = due[2] + periods[2];
                    let step = wave.output() as i32 - was;
                    level[0] -= weights[2][0] * step;
                    level[1] -= weights[2][1] * step;
                    (due[2], ats[2]) = match self.wave_steps(edges) {
                        Some(steps) => {
                            jump[2] = steps;
                            let due = after(next[2], steps, periods[2]);
                            (due, at(due))
                        }
                        None => (NEVER, NEVER),
                    };
                }};
                (noise) => {{
                    let noise = &mut self.noise;
                    let was = noise.output() as i32;
                    noise.shift_by(jump[3]);
                    next[3] = due[3] + periods[3];
                    let step = noise.output() as i32 - was;
                    level[0] -= weights[3][0] * step;
                    level[1] -= weights[3][1] * step;
                    jump[3] = noise.steps_to_change();
                    due[3] = after(next[3], jump[3], periods[3]);
                    ats[3] = at(due[3]);
                }};
            }
            // Puts out the level the cycle's steps leave, if they changed it.
            macro_rules! put {
                ($cycle:expr) => {
                    if level != self.level {
                        self.level = level;
                        self.changes.push((start + ($cycle << shift) as u64, level));
                    }
                };
            }
            // The steps of one channel alone, up to the cycle another's next step falls in.
            macro_rules! alone {
                ($limit:expr, $($channel:tt)+) => {
                    while ats[CHANNEL] < $limit {
                        let cycle = ats[CHANNEL];
                        while ats[CHANNEL] == cycle {
                            step!($($channel)+);
                        }
                        put!(cycle);
                    }
                };
            }
            loop {
                let cycle = ats.into_iter().min().unwrap();
                if cycle > count as i64 {
                    break;
                }
                let first = ats.iter().position(|&at| at == cycle).unwrap();
                let others = (0..4)
                    .filter(|&i| i != first)
                    .map(|i| ats[i])
                    .min()
                    .unwrap();
                if cycle < others {
                    let limit = others.min(count as i64 + 1);
                    match first {
                        0 => {
                            const CHANNEL: usize = 0;
                            alone!(limit, square 0);
                        }
                        1 => {
                            const CHANNEL: usize = 1;
                            alone!(limit, square 1);
                        }
                        2 => {
                            const CHANNEL: usize = 2;
                            alone!(limit, wave);
                        }
                        _ => {
                            const CHANNEL: usize = 3;
                            alone!(limit, noise);
                        }
                    }
                    continue;
                }
                while ats[0] == cycle {
                    step!(square 0);
                }
                while ats[1] == cycle {
                    step!(square 1);
                }
                while ats[2] == cycle {
                    step!(wave);
                }
                while ats[3] == cycle {
                    step!(noise);
                }
                put!(cycle);
            }
        }
        // Whatever steps are left, none changing anything heard.
        let left = |next: &mut i64, period: i64| {
            if *next > end {
                return 0;
            }
            let steps = (end - *next) / period + 1;
            *next += steps * period;
            steps
        };
        for (i, square) in self.square.iter_mut().enumerate() {
            if runs[i] {
                let steps = left(&mut next[i], periods[i]);
                if steps > 0 {
                    square.step((steps & 7) as u32);
                }
                square.timer = (next[i] - end) as i32;
            }
        }
        if runs[2] {
            let wave = &mut self.wave;
            let steps = left(&mut next[2], periods[2]);
            if steps > 0 {
                wave.position = ((wave.position as i64 + steps) & 31) as u8;
                wave_fetched = Some(next[2] - periods[2]);
            }
            if let Some(fetched) = wave_fetched {
                wave.fetched_at = start + fetched as u64;
                wave.sample = Self::nibble(&self.wave_ram, wave.position);
            }
            wave.timer = (next[2] - end) as i32;
        }
        if runs[3] {
            let noise = &mut self.noise;
            let mut steps = left(&mut next[3], periods[3]);
            while steps > 0 {
                let run = steps.min(14);
                noise.shift_by(run as u32);
                steps -= run;
            }
            noise.timer = (next[3] - end) as i32;
        }
        self.cycle = start + end as u64;
        #[cfg(any(debug_assertions, test))]
        assert!(self.mix() == self.level, "the level is stale");
    }

    fn nibble(wave_ram: &[u8; 16], position: u8) -> u8 {
        let byte = wave_ram[position as usize / 2];
        if position & 1 == 0 { byte >> 4 } else { byte & 15 }
    }

    // Bit `p` set where the wave channel's output at position `p` differs from the one before.
    fn wave_edges(&self) -> u32 {
        const LOW: u128 = 0x0F0F_0F0F_0F0F_0F0F_0F0F_0F0F_0F0F_0F0F;
        const ONES: u128 = 0x1111_1111_1111_1111_1111_1111_1111_1111;
        // Position `p` in bits 4p..4p+4: each byte holds the earlier position high.
        let bytes = u128::from_le_bytes(self.wave_ram);
        let stream = (bytes & LOW) << 4 | (bytes >> 4) & LOW;
        let heard = ONES * (0xF << (self.wave.level - 1) & 0xF);
        let differs = (stream ^ stream.rotate_left(4)) & heard;
        let any = (differs | differs >> 1 | differs >> 2 | differs >> 3) & ONES;
        let gather = |half: u64| {
            let mut x = half & 0x1111_1111_1111_1111;
            x = (x | x >> 3) & 0x0303_0303_0303_0303;
            x = (x | x >> 6) & 0x000F_000F_000F_000F;
            x = (x | x >> 12) & 0x0000_00FF_0000_00FF;
            ((x | x >> 24) & 0xFFFF) as u32
        };
        gather(any as u64) | gather((any >> 64) as u64) << 16
    }

    // How many of the wave channel's steps from the next on change its output, counting that
    // one, if any do: `edges` as `wave_edges` gives them. Its sample is the one last fetched,
    // which a trigger leaves behind its position.
    fn wave_steps(&self, edges: u32) -> Option<u32> {
        let (shift, position) = (self.wave.level - 1, self.wave.position);
        let now = self.wave.sample >> shift;
        if now == Self::nibble(&self.wave_ram, position) >> shift {
            let ahead = edges.rotate_right((position as u32 + 1) & 31);
            (ahead != 0).then(|| ahead.trailing_zeros() + 1)
        } else {
            (1..=32u8)
                .find(|&k| Self::nibble(&self.wave_ram, position.wrapping_add(k) & 31) >> shift != now)
                .map(u32::from)
        }
    }

    fn tick_wave(&mut self, cycles: i32) -> bool {
        let wave = &mut self.wave;
        if !wave.on {
            return false;
        }
        wave.timer -= cycles;
        let stepped = wave.timer <= 0;
        while wave.timer <= 0 {
            // The fetch lands on the cycle the timer expires, which may be mid-tick.
            wave.fetched_at = self.cycle - (-wave.timer) as u64;
            wave.timer += wave.period();
            wave.position = (wave.position + 1) & 31;
            let byte = self.wave_ram[wave.position as usize / 2];
            wave.sample = if wave.position & 1 == 0 {
                byte >> 4
            } else {
                byte & 15
            };
        }
        stepped
    }

    // Each channel's digital output, 0 to 15.
    fn digital(&self) -> [u8; 4] {
        [
            self.square[0].output(),
            self.square[1].output(),
            self.wave.output(),
            self.noise.output(),
        ]
    }

    /// PCM12 and PCM34, a CGB's view of the channels' digital outputs, two to a byte (Pan Docs,
    /// "Audio Details"). Revisions up to CGB-C garble one read in the M-cycle it changes
    /// (SameSuite's README); how is not known, so it reads as on the later ones.
    pub fn pcm(&self, addr: u16) -> u8 {
        let [one, two, three, four] = self.digital();
        if addr == 0xFF76 { one | two << 4 } else { three | four << 4 }
    }

    // What changes anything this reads outside a channel's step must set `unmixed`.
    fn mix(&self) -> [i32; 2] {
        let digital = self.digital();
        let dacs = [
            self.square[0].dac,
            self.square[1].dac,
            self.wave.dac,
            self.noise.dac,
        ];
        let panning = self.regs[0x15];
        let volume = self.regs[0x14];
        let mut level = [0; 2];
        for (side, shift) in [(0, 4), (1, 0)] {
            // Each DAC maps digital 0..15 to +15..-15, in units of 1/15.
            let sum: i32 = (0..4)
                .filter(|&ch| dacs[ch] && panning >> (shift + ch) & 1 != 0)
                .map(|ch| 15 - 2 * digital[ch] as i32)
                .sum();
            level[side] = sum * ((volume >> shift & 7) as i32 + 1);
        }
        level
    }

    /// Called as each M-cycle starts: what a frame sequencer clock left for the cycle after it.
    pub fn start_cycle(&mut self) {
        let square = &mut self.square[0];
        self.unmixed |= square.stopping;
        square.on &= !std::mem::take(&mut square.stopping);
        if std::mem::take(&mut self.clock_due) {
            self.step_frame_sequencer();
        }
    }

    /// The channels stand still for three T-cycles, as the PPU does.
    pub fn leave_double_speed(&mut self) {
        for square in &mut self.square {
            square.timer += SPEED_RETURN_HELD;
        }
        self.wave.timer += SPEED_RETURN_HELD;
        self.noise.timer += SPEED_RETURN_HELD;
    }

    pub fn enter_double_speed(&mut self) {
        self.sequencer_lags = !self.sequencer_lags;
        self.ticks_off = !self.ticks_off;
    }

    /// Called on each falling edge of DIV bit 4, or bit 5 in double speed, 512 times a second.
    pub fn clock_frame_sequencer(&mut self, double_speed: bool) {
        if double_speed && self.sequencer_lags {
            self.clock_due = true;
        } else {
            self.step_frame_sequencer();
        }
    }

    fn step_frame_sequencer(&mut self) {
        self.unmixed = true;
        if !self.powered {
            return;
        }
        let step = self.step;
        self.step = (step + 1) & 7;
        if step.is_multiple_of(2) {
            for square in &mut self.square {
                square.on &= square.length.clock();
            }
            self.wave.on &= self.wave.length.clock();
            self.noise.on &= self.noise.length.clock();
        }
        if step == 2 || step == 6 {
            self.square[0].clock_sweep();
        }
        if step == 7 {
            for square in &mut self.square {
                square.envelope.clock();
            }
            self.noise.envelope.clock();
        }
    }

    // Writing length enable while the next step does not clock length clocks it once more.
    fn extra_length_clock(&self) -> bool {
        self.step % 2 == 1
    }

    fn wave_ram_index(&self, addr: u16) -> Option<usize> {
        if !self.wave.on {
            return Some(addr as usize - 0xFF30);
        }
        // While playing, any address reaches the byte the channel reads: always on a CGB,
        // only right as the channel reads it on a DMG (Pan Docs, "Audio Registers": FF30).
        let reachable = self.cgb || self.cycle - self.wave.fetched_at < WAVE_ACCESS_WINDOW;
        reachable.then_some(self.wave.position as usize / 2)
    }

    /// Retriggering just before a fetch overwrites the start of wave RAM on the DMG only.
    fn corrupt_wave_ram_on_retrigger(&mut self) {
        if self.cgb || !self.wave.on || self.wave.timer > WAVE_RETRIGGER_WINDOW {
            return;
        }
        let byte = ((self.wave.position + 1) & 31) as usize / 2;
        if byte < 4 {
            self.wave_ram[0] = self.wave_ram[byte];
        } else {
            let block = byte & !3;
            self.wave_ram.copy_within(block..block + 4, 0);
        }
    }

    pub fn read(&self, addr: u16) -> u8 {
        match addr {
            0xFF26 => {
                let status = [
                    self.square[0].on,
                    self.square[1].on,
                    self.wave.on,
                    self.noise.on,
                ]
                .iter()
                .enumerate()
                .fold(0, |bits, (i, &on)| bits | (on as u8) << i);
                (self.powered as u8) << 7 | 0x70 | status
            }
            0xFF10..=0xFF2F => {
                let i = addr as usize - 0xFF10;
                self.regs[i] | READ_MASK[i]
            }
            _ => self.wave_ram_index(addr).map_or(0xFF, |i| self.wave_ram[i]),
        }
    }

    /// A write whose moment makes no difference: any but a trigger.
    pub fn write(&mut self, addr: u16, value: u8) {
        self.write_at(addr, value, Moment::default());
    }

    pub fn write_at(&mut self, addr: u16, value: u8, moment: Moment) {
        self.unmixed |= !matches!(addr, 0xFF1B | 0xFF20);
        match addr {
            0xFF30..=0xFF3F => {
                if let Some(i) = self.wave_ram_index(addr) {
                    self.wave_ram[i] = value;
                }
            }
            0xFF26 => self.switch(value & 0x80 != 0, false),
            0xFF10..=0xFF25 if self.powered => {
                self.regs[addr as usize - 0xFF10] = value;
                self.write_register(addr, value, moment);
            }
            // The DMG keeps length counters writable while the APU is off; a CGB does not.
            0xFF11 | 0xFF16 if !self.cgb => {
                self.square[(addr == 0xFF16) as usize].length.counter = 64 - (value & 63) as u16
            }
            0xFF1B if !self.cgb => self.wave.length.counter = 256 - value as u16,
            0xFF20 if !self.cgb => self.noise.length.counter = 64 - (value & 63) as u16,
            _ => {}
        }
    }

    /// NR52's power bit. `div_bit` is DIV's frame sequencer bit an M-cycle after the write's:
    /// switched on while it is high, the sequencer starts a step back.
    pub fn switch(&mut self, on: bool, div_bit: bool) {
        self.unmixed = true;
        if on == self.powered {
            return;
        }
        if on {
            self.powered = true;
            self.step = if div_bit { 7 } else { 0 };
            self.sequencer_lags = false;
            self.ticks_off = self.cycle & 2 != 0;
            self.clock_due = false;
            return;
        }
        let lengths = [
            self.square[0].length.counter,
            self.square[1].length.counter,
            self.wave.length.counter,
            self.noise.length.counter,
        ];
        self.regs = [0; 0x20];
        self.square = [Square::default(); 2];
        self.wave = Wave::default();
        self.noise = Noise::default();
        self.powered = false;
        // Powering off clears a CGB's length counters too.
        if self.cgb {
            return;
        }
        self.square[0].length.counter = lengths[0];
        self.square[1].length.counter = lengths[1];
        self.wave.length.counter = lengths[2];
        self.noise.length.counter = lengths[3];
        self.powered = false;
    }

    // Whether the frame sequencer is clocked within `cycles` M-cycles of `moment`'s write.
    fn clocked_within(&self, cycles: u16, moment: Moment) -> bool {
        // In double speed the clock can lag the DIV edge `clock_in` counts to.
        let lag = (moment.double_speed && self.sequencer_lags) as u16;
        self.clock_due || moment.clock_in.is_some_and(|clock_in| clock_in + lag <= cycles)
    }

    // The clocks a trigger at `moment` adds to an envelope's first period: the one it is too
    // late for, and one more just before the step that clocks envelopes (Pan Docs, "Audio
    // Details"). A clock in the M-cycle after the write's comes too soon.
    fn envelope_delay(&self, moment: Moment) -> u8 {
        let missed = self.clocked_within(1, moment);
        let next = (self.step + missed as u8) & 7;
        (missed && self.step == 7) as u8 + (next == 7) as u8
    }

    // The clock a trigger at `moment` is too late for its sweep to count: a CGB's takes an
    // M-cycle longer to start (gambatte's ch1_init_reset_sweep_counter_timing).
    fn sweep_delay(&self, moment: Moment) -> u8 {
        let reach = if self.cgb { 2 } else { 1 };
        let missed = self.clocked_within(reach, moment);
        (missed && matches!(self.step, 2 | 6)) as u8
    }

    fn write_register(&mut self, addr: u16, value: u8, moment: Moment) {
        let extra = self.extra_length_clock();
        match addr {
            0xFF10 => {
                let sweep = &mut self.square[0].sweep;
                let leaves_negate = sweep.negate && value & 8 == 0;
                sweep.period = value >> 4 & 7;
                sweep.negate = value & 8 != 0;
                sweep.shift = value & 7;
                if leaves_negate && sweep.negated_since_trigger {
                    self.square[0].on = false;
                }
            }
            0xFF11 | 0xFF16 => {
                let square = &mut self.square[(addr == 0xFF16) as usize];
                square.duty = value >> 6;
                square.length.counter = 64 - (value & 63) as u16;
            }
            0xFF12 | 0xFF17 => {
                let square = &mut self.square[(addr == 0xFF17) as usize];
                square.envelope.write(value);
                square.dac = value & 0xF8 != 0;
                square.on &= square.dac;
            }
            0xFF13 | 0xFF18 => {
                let square = &mut self.square[(addr == 0xFF18) as usize];
                square.frequency = square.frequency & 0x700 | value as u16;
            }
            0xFF14 | 0xFF19 => {
                let first = addr == 0xFF14;
                let late = Late {
                    step: if moment.double_speed {
                        let halfway = (self.cycle & 2 != 0) != self.ticks_off;
                        PULSE_TRIGGER_DELAY_DOUBLE_SPEED - 2 * halfway as i32
                    } else {
                        PULSE_TRIGGER_DELAY
                    },
                    envelope: self.envelope_delay(moment),
                    sweep: self.sweep_delay(moment),
                };
                let square = &mut self.square[!first as usize];
                square.frequency = square.frequency & 0xFF | ((value & 7) as u16) << 8;
                square.on &= square.length.write_control(value, 64, extra);
                if value & 0x80 != 0 {
                    square.trigger(first, late);
                }
            }
            0xFF1A => {
                self.wave.dac = value & 0x80 != 0;
                self.wave.on &= self.wave.dac;
            }
            0xFF1B => self.wave.length.counter = 256 - value as u16,
            0xFF1C => self.wave.level = value >> 5 & 3,
            0xFF1D => self.wave.frequency = self.wave.frequency & 0x700 | value as u16,
            0xFF1E => {
                if value & 0x80 != 0 {
                    self.corrupt_wave_ram_on_retrigger();
                }
                let wave = &mut self.wave;
                wave.frequency = wave.frequency & 0xFF | ((value & 7) as u16) << 8;
                wave.on &= wave.length.write_control(value, 256, extra);
                if value & 0x80 != 0 {
                    wave.on = wave.dac;
                    wave.position = 0;
                    wave.timer = wave.period() + WAVE_TRIGGER_DELAY;
                }
            }
            0xFF20 => self.noise.length.counter = 64 - (value & 63) as u16,
            0xFF21 => {
                self.noise.envelope.write(value);
                self.noise.dac = value & 0xF8 != 0;
                self.noise.on &= self.noise.dac;
            }
            0xFF22 => {
                self.noise.shift = value >> 4;
                self.noise.narrow = value & 8 != 0;
                self.noise.divisor = value & 7;
            }
            0xFF23 => {
                let late = self.envelope_delay(moment);
                let noise = &mut self.noise;
                noise.on &= noise.length.write_control(value, 64, extra);
                if value & 0x80 != 0 {
                    noise.on = noise.dac;
                    noise.envelope.trigger(late);
                    noise.lfsr = 0x7FFF;
                    noise.timer = noise.period();
                }
            }
            _ => {}
        }
    }
}

crate::state::snapshot!(Length {
    counter: u16,
    enabled: bool
});
crate::state::snapshot!(Envelope {
    initial: u8,
    up: bool,
    period: u8,
    volume: u8,
    timer: u8
});
crate::state::snapshot!(Sweep {
    period: u8,
    negate: bool,
    shift: u8,
    timer: u8,
    enabled: bool,
    shadow: u16,
    negated_since_trigger: bool,
});
crate::state::snapshot!(Square {
    on: bool,
    dac: bool,
    duty: u8,
    length: Length,
    envelope: Envelope,
    frequency: u16,
    timer: i32,
    position: u8,
    high: bool,
    sweep: Sweep,
    stopping: bool,
});
crate::state::snapshot!(Wave {
    on: bool,
    dac: bool,
    length: Length,
    level: u8,
    frequency: u16,
    timer: i32,
    position: u8,
    sample: u8,
    fetched_at: u64,
});
crate::state::snapshot!(Noise {
    on: bool,
    dac: bool,
    length: Length,
    envelope: Envelope,
    shift: u8,
    narrow: bool,
    divisor: u8,
    lfsr: u16,
    timer: i32,
});
// The level changes are the host's to turn into samples; a load starts them afresh. It must
// be into an `Apu` with `unmixed` set: the level a state holds may be behind its registers.
crate::state::snapshot!(Apu {
    powered: bool,
    regs: [u8; 0x20],
    step: u8,
    sequencer_lags: bool,
    clock_due: bool,
    ticks_off: bool,
    square: [Square; 2],
    wave: Wave,
    noise: Noise,
    wave_ram: [u8; 16],
    cycle: u64,
    level: [i32; 2],
} skip { cgb, unmixed, changes });

impl Apu {
    /// Whether a loaded state's values stay within what the APU indexes and counts with.
    pub(crate) fn sane(&self) -> bool {
        let square = |s: &Square| s.duty < 4 && s.position < 8;
        let noise = self.noise.divisor < 8 && self.noise.shift < 16;
        self.square.iter().all(square)
            && noise
            && self.wave.position < 32
            && self.wave.fetched_at <= self.cycle
            && self.cycle < 1 << 52
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // T-cycles in an M-cycle at normal speed.
    const CYCLES_PER_TICK: u32 = 4;

    fn powered(panning: u8, volume: u8) -> Apu {
        let mut apu = Apu::new(false);
        apu.write(0xFF26, 0x80);
        apu.write(0xFF24, volume);
        apu.write(0xFF25, panning);
        apu
    }

    /// Channel 1 at the highest frequency, so each tick is one duty step.
    fn square(duty: u8, envelope: u8) -> Apu {
        let mut apu = powered(0x11, 0x77);
        apu.write(0xFF11, duty << 6);
        apu.write(0xFF12, envelope);
        apu.write(0xFF13, 0xFF);
        apu.write(0xFF14, 0x87);
        apu
    }

    #[test]
    fn cycles_passed_together_leave_what_each_ticked_alone_does() {
        use crate::state::Snapshot;
        let playing = |seed: u32| {
            let byte = |n: u32| (seed.wrapping_mul(2_654_435_761).rotate_left(n * 7) >> 8) as u8;
            // Every other seed pans and scales the sides apart.
            let mut apu = if seed % 2 == 0 {
                powered(0xFF, 0x77)
            } else {
                powered(byte(10) | 0x11, byte(11))
            };
            for (i, wave) in (0xFF30..0xFF40).enumerate() {
                apu.write(wave, byte(i as u32));
            }
            let registers = [
                (0xFF11, byte(1)),
                (0xFF12, 0xF0 | byte(2)),
                (0xFF13, byte(3)),
                (0xFF14, 0x80 | byte(4) & 7),
                (0xFF16, byte(5)),
                (0xFF17, 0xF0),
                (0xFF18, byte(6)),
                (0xFF19, 0x87),
                (0xFF1A, 0x80),
                (0xFF1C, 0x20),
                (0xFF1D, byte(7)),
                (0xFF1E, 0x80 | byte(8) & 7),
                // Every third seed leaves the noise running at no volume.
                (0xFF21, if seed % 3 == 0 { 0x08 } else { 0xF0 }),
                (0xFF22, byte(9) & 0x7F),
                (0xFF23, 0x80),
            ];
            for (addr, value) in registers {
                apu.write(addr, value);
            }
            apu
        };
        let mut changes = 0;
        for seed in 1..200u32 {
            for cycles in [2, 4] {
                let (mut each, mut together) = (playing(seed), playing(seed));
                let mut left = 3000;
                while left > 0 {
                    let count = (seed.wrapping_mul(left) % 97).min(left);
                    (0..count).for_each(|_| each.tick(cycles));
                    together.pass(cycles, count);
                    left -= count.max(1).min(left);
                }
                let (mut one, mut other) = (Vec::new(), Vec::new());
                each.save_to(&mut one);
                together.save_to(&mut other);
                assert!(
                    one == other && each.changes == together.changes,
                    "seed {seed}"
                );
                changes += each.changes.len();
            }
        }
        assert!(changes > 10_000, "{changes} changes play too little");
    }

    #[test]
    fn duty_cycles_set_the_share_of_high_steps() {
        for (duty, high) in [(0, 1), (1, 2), (2, 4), (3, 6)] {
            let mut apu = square(duty, 0xF0);
            // The first step is late.
            (0..3).for_each(|_| apu.tick(CYCLES_PER_TICK));
            let steps = (0..8)
                .filter(|_| {
                    apu.tick(CYCLES_PER_TICK);
                    apu.square[0].output() == 15
                })
                .count();
            assert_eq!(steps, high, "duty {duty}");
        }
    }

    #[test]
    fn a_pulse_starts_low_and_takes_a_new_duty_at_its_next_step() {
        // Duty 1 is high at the position the APU comes on at.
        let mut apu = square(1, 0xF0);
        assert_eq!(apu.square[0].output(), 0);
        while apu.square[0].position != 7 {
            apu.tick(CYCLES_PER_TICK);
        }
        assert_eq!(apu.square[0].output(), 15);
        // Duty 3 is low there.
        apu.write(0xFF11, 3 << 6);
        assert_eq!(apu.square[0].output(), 15);
    }

    #[test]
    fn a_trigger_just_before_an_envelope_clock_waits_one_more() {
        let volume_after = |clocks: u8, moment: Moment| {
            let mut apu = square(2, 0x09);
            (0..clocks).for_each(|_| apu.clock_frame_sequencer(false));
            apu.write_at(0xFF14, 0x87, moment);
            (clocks..8).for_each(|_| apu.clock_frame_sequencer(false));
            apu.square[0].envelope.volume
        };
        let soon = Moment {
            clock_in: Some(1),
            ..Moment::default()
        };
        assert_eq!(volume_after(6, Moment::default()), 1);
        // As late as the clock itself, which makes the envelope's the next.
        assert_eq!(volume_after(6, soon), 0);
        assert_eq!(volume_after(7, Moment::default()), 0);
        assert_eq!(volume_after(7, soon), 0);
    }

    // The clock comes an M-cycle after the DIV edge there.
    #[test]
    fn a_trigger_before_a_lagging_clock_misses_it_too() {
        let mut apu = square(2, 0x09);
        apu.write(0xFF10, 0x10);
        (0..2).for_each(|_| apu.clock_frame_sequencer(false));
        apu.enter_double_speed();
        let at_edge = Moment {
            clock_in: Some(4096),
            double_speed: true,
        };
        assert_eq!(apu.sweep_delay(at_edge), 0);
        apu.clock_frame_sequencer(true);
        assert!(apu.clock_due);
        assert_eq!(apu.sweep_delay(at_edge), 1);
        let mut before = square(2, 0x09);
        before.enter_double_speed();
        let soon = Moment {
            clock_in: Some(1),
            ..at_edge
        };
        assert!(!before.clocked_within(1, soon) && before.clocked_within(2, soon));
    }

    #[test]
    fn a_trigger_in_double_speed_goes_by_the_channel_s_own_clock() {
        let delay = |on_at: u32, trigger_at: u32| {
            let mut apu = Apu::new(true);
            apu.tick(on_at);
            apu.write(0xFF26, 0x80);
            apu.write(0xFF12, 0xF0);
            apu.tick(trigger_at);
            let moment = Moment {
                clock_in: None,
                double_speed: true,
            };
            apu.write_at(0xFF14, 0x87, moment);
            apu.square[0].timer - apu.square[0].period()
        };
        for on_at in [4, 6] {
            assert_eq!([delay(on_at, 8), delay(on_at, 10)], [8, 6]);
        }
    }

    #[test]
    fn a_pulse_triggered_while_it_plays_steps_sooner() {
        let mut apu = square(2, 0xF0);
        assert_eq!(apu.square[0].timer, 4 + PULSE_TRIGGER_DELAY);
        apu.write(0xFF14, 0x87);
        assert_eq!(
            apu.square[0].timer,
            4 + PULSE_TRIGGER_DELAY - PULSE_RETRIGGER_LEAD
        );
    }

    #[test]
    fn a_cgb_hands_a_monochrome_game_its_apu_as_much_later_as_div() {
        use crate::machine::{POST_BOOT_DIV_COUNTER_CGB, POST_BOOT_DIV_COUNTER_CGB_COMPATIBLE};
        use crate::timer::Timer;
        let mut native = Apu::post_boot(true, false);
        let mut timer = Timer::new(POST_BOOT_DIV_COUNTER_CGB);
        while timer != Timer::new(POST_BOOT_DIV_COUNTER_CGB_COMPATIBLE) {
            let before = timer.apu_clock(false);
            timer.tick();
            if before && !timer.apu_clock(false) {
                native.clock_frame_sequencer(false);
            }
            native.tick(4);
        }
        let compatible = Apu::post_boot(true, true);
        let stands = |apu: &Apu| (apu.step, apu.square[0].position, apu.square[0].timer);
        assert_eq!(stands(&compatible), stands(&native));
    }

    #[test]
    fn a_return_from_double_speed_holds_the_channels() {
        let mut held = square(2, 0xF0);
        let mut other = square(2, 0xF0);
        held.leave_double_speed();
        held.tick(8);
        other.tick(8 - SPEED_RETURN_HELD as u32);
        assert_eq!(held.square[0].timer, other.square[0].timer);
        assert_eq!(held.square[0].position, other.square[0].position);
    }

    #[test]
    fn dac_maps_silence_to_the_positive_end() {
        let apu = square(0, 0x08);
        assert_eq!(apu.square[0].output(), 0);
        assert_eq!(apu.level(), [15 * 8, 15 * 8]);
    }

    #[test]
    fn panning_and_master_volume_are_per_side() {
        let mut apu = square(0, 0x08);
        apu.write(0xFF25, 0x10);
        apu.write(0xFF24, 0x70);
        assert_eq!(apu.level(), [15 * 8, 0]);
        apu.write(0xFF25, 0x01);
        assert_eq!(apu.level(), [0, 15]);
    }

    // Channel 1's sweep overflows on a frame sequencer clock and the channel is started
    // again, below the overflow, before the stop lands.
    #[test]
    fn a_trigger_clears_a_sweep_stop_on_its_way() {
        let mut apu = square(2, 0x08);
        apu.write(0xFF10, 0x10);
        apu.write(0xFF14, 0x87);
        for _ in 0..2 {
            apu.clock_frame_sequencer(false);
            apu.start_cycle();
        }
        // The third clock is step 2, the first to clock the sweep.
        apu.clock_frame_sequencer(false);
        assert!(apu.square[0].on && apu.square[0].stopping);
        apu.write(0xFF14, 0x81);
        apu.start_cycle();
        assert!(apu.square[0].on);
    }

    #[test]
    fn rising_envelope_climbs_once_per_period() {
        let mut apu = square(2, 0x09);
        for _ in 0..8 {
            apu.clock_frame_sequencer(false);
        }
        assert_eq!(apu.square[0].envelope.volume, 1);
    }

    #[test]
    fn wave_levels_shift_the_sample() {
        for (level, expected) in [(1, 15), (2, 7), (3, 3), (0, 0)] {
            let mut apu = powered(0x44, 0x77);
            for addr in 0xFF30..=0xFF3F {
                apu.write(addr, 0xFF);
            }
            apu.write(0xFF1A, 0x80);
            apu.write(0xFF1C, level << 5);
            apu.write(0xFF1D, 0xFF);
            apu.write(0xFF1E, 0x87);
            for _ in 0..4 {
                apu.tick(CYCLES_PER_TICK);
            }
            assert_eq!(apu.wave.output(), expected, "level {level}");
        }
    }

    #[test]
    fn wave_plays_upper_nibbles_first() {
        let mut apu = powered(0x44, 0x77);
        apu.write(0xFF30, 0x12);
        apu.write(0xFF31, 0x34);
        apu.write(0xFF1A, 0x80);
        apu.write(0xFF1C, 0x20);
        apu.write(0xFF1D, 0xFC);
        apu.write(0xFF1E, 0x87);
        let mut heard = Vec::new();
        while heard.len() < 3 {
            let before = apu.wave.position;
            apu.tick(CYCLES_PER_TICK);
            if apu.wave.position != before {
                heard.push(apu.wave.sample);
            }
        }
        // Sample 0 is skipped after a trigger.
        assert_eq!(heard, [2, 3, 4]);
    }

    fn noise_period(narrow: bool) -> usize {
        let mut apu = powered(0x88, 0x77);
        apu.write(0xFF21, 0xF0);
        apu.write(0xFF22, if narrow { 0x08 } else { 0x00 });
        apu.write(0xFF23, 0x80);
        // In 7-bit mode only the low 7 bits are the sequence's state.
        let mask = if narrow { 0x7F } else { 0x7FFF };
        for _ in 0..100 {
            apu.noise.tick(8);
        }
        let start = apu.noise.lfsr & mask;
        (1..=40_000)
            .find(|_| {
                apu.noise.tick(8);
                apu.noise.lfsr & mask == start
            })
            .unwrap_or(0)
    }

    #[test]
    fn noise_repeats_after_a_full_sequence() {
        assert_eq!(noise_period(false), 32_767);
        assert_eq!(noise_period(true), 127);
    }

    #[test]
    fn wave_edges_mark_each_change_of_output() {
        let mut apu = Apu::new(false);
        for seed in 0..200u32 {
            for (i, byte) in apu.wave_ram.iter_mut().enumerate() {
                *byte = (seed.wrapping_mul(2_654_435_761) >> (i % 24)) as u8 & [0xFF, 0x11, 0xF0][seed as usize % 3];
            }
            for level in 1..4 {
                apu.wave.level = level;
                let out = |p: u8| Apu::nibble(&apu.wave_ram, p & 31) >> (level - 1);
                let expected = (0..32u8).fold(0, |m, p| m | ((out(p) != out(p.wrapping_sub(1))) as u32) << p);
                assert_eq!(apu.wave_edges(), expected, "seed {seed} level {level}");
            }
        }
    }

    #[test]
    fn a_square_finds_its_next_change_of_output() {
        for duty in 0..4 {
            for position in 0..8 {
                let square = Square {
                    duty,
                    position,
                    on: true,
                    ..Square::default()
                };
                let bit = |p: u8| DUTY[duty as usize] >> (7 - (p & 7)) & 1 != 0;
                // What the last step left may be another duty's.
                for high in [false, true] {
                    let square = Square { high, ..square };
                    let first = (1..=8).find(|&k| bit(position + k) != high).unwrap();
                    assert_eq!(
                        square.steps_to_change(),
                        first,
                        "duty {duty} position {position} high {high}"
                    );
                }
            }
        }
    }

    #[test]
    fn noise_finds_its_next_change_and_shifts_in_runs() {
        for narrow in [false, true] {
            let mut noise = Noise {
                narrow,
                lfsr: 0x7FFF,
                ..Noise::default()
            };
            for _ in 0..3000 {
                let mut stepped = noise;
                let due = noise.steps_to_change();
                let mut changed = None;
                for k in 1..=due {
                    stepped.timer = 0;
                    stepped.step(1);
                    if changed.is_none() && stepped.lfsr & 1 != noise.lfsr & 1 {
                        changed = Some(k);
                    }
                }
                assert!(changed.is_none_or(|k| k == due), "the change comes early");
                let reach = if narrow { 6 } else { 14 };
                assert!(changed == Some(due) || due == reach);
                noise.shift_by(due);
                assert_eq!(noise.lfsr, stepped.lfsr);
            }
        }
    }
}
