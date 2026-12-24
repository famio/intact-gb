//! Two Game Boys facing each other, by cable or by infrared light.
//!
//! In one program, [`LinkedPair`] does it all:
//!
//! ```no_run
//! # use intact_gb::{Cartridge, GameBoy, Model, link::LinkedPair};
//! # fn running() -> GameBoy { GameBoy::new(48_000) }
//! let mut pair = LinkedPair::new(running(), running());
//! loop {
//!     pair.run_frame();
//!     for gb in &mut pair.games {
//!         let _rgba = gb.frame();
//!     }
//! #   break;
//! }
//! let [first, second] = pair.into_games();
//! ```
//!
//! To carry a link between two programs, each drives its own Game Boy's ports. While one is
//! connected, [`GameBoy::run_frame`] can stop short, answering `false`: the host brings what the
//! other side sent and calls it again, until it answers `true`.
//!
//! # The cable
//!
//! Either game can clock a transfer, which swaps a byte each way.
//!
//! 1. Connect with [`GameBoy::serial`]'s [`connect`](SerialPort::connect), and keep the
//!    [`LinkSlot`] where the other side's bytes come in: it works from any thread.
//! 2. After each `run_frame`, send what [`take_outgoing`](SerialPort::take_outgoing) gives.
//! 3. When a byte the other side clocked comes, pass it to [`LinkSlot::answer`] and send back what
//!    that gives. `None` means the game is not ready: hold the byte and try again after more has
//!    run, or answer with `0xFF` once it is too late.
//! 4. When the answer to one's own byte comes, pass it to [`reply`](SerialPort::reply). The
//!    frame waits for it meanwhile.
//!
//! A game that waits for the other's clock runs on regardless, so on its own takes about a byte
//! a frame. With [`set_waits`](SerialPort::set_waits) its frame stops there too, for as long as
//! the host cares to wait.
//!
//! # Infrared
//!
//! Light is told in changes, each at a dot (see [`crate::CLOCK_HZ`]) of the side it is on.
//!
//! 1. Connect with [`GameBoy::infrared`]'s [`connect`](InfraredPort::connect).
//! 2. Before each `run_frame`, pass on the changes that came with
//!    [`receive_light`](InfraredPort::receive_light), in this side's dots, and tell how far the
//!    other side's light is known with [`set_limit`](InfraredPort::set_limit).
//! 3. After it, send what [`take_light`](InfraredPort::take_light) gives, and
//!    [`InfraredStatus::dots`], up to which that is all there is.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::{CYCLES_PER_FRAME, GameBoy};

const STATE: u32 = 0x300;
const IDLE: u32 = 0;
const ARMED: u32 = 0x100;
const TAKEN: u32 = 0x200;

/// The serial port as the other Game Boy's clock finds it, shared with whatever carries the
/// other's bytes: armed with the byte to shift out while a transfer waits on the external
/// clock, then holding the byte shifted in until the emulation takes it.
#[derive(Clone, Default)]
pub struct LinkSlot(Arc<AtomicU32>);

impl LinkSlot {
    /// Clocks `byte` in from the other Game Boy, which takes the byte this one had armed: none
    /// unless a transfer waits on the external clock. Safe from any thread.
    pub fn answer(&self, byte: u8) -> Option<u8> {
        let mut seen = self.0.load(Ordering::Acquire);
        loop {
            if seen & STATE != ARMED {
                return None;
            }
            let taken = TAKEN | byte as u32;
            match self.0.compare_exchange_weak(seen, taken, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Some(seen as u8),
                Err(now) => seen = now,
            }
        }
    }

    /// Whether a transfer waits on the external clock with a byte to answer with.
    pub fn armed(&self) -> bool {
        self.0.load(Ordering::Acquire) & STATE == ARMED
    }

    // Sets what the other's clock finds, and returns the byte it shifted in if it took one.
    pub(crate) fn replace(&self, armed: Option<u8>) -> Option<u8> {
        let next = armed.map_or(IDLE, |byte| ARMED | byte as u32);
        let was = self.0.swap(next, Ordering::AcqRel);
        (was & STATE == TAKEN).then_some(was as u8)
    }

    pub(crate) fn taken(&self) -> bool {
        self.0.load(Ordering::Acquire) & STATE == TAKEN
    }
}

/// The serial port's link to another Game Boy, which while it lasts carries each transfer's
/// byte across instead of shifting in ones.
#[derive(Default)]
pub(crate) struct Link {
    pub slot: LinkSlot,
    // Transfers this Game Boy has clocked, the last of which `outgoing` and `reply` are for.
    pub sent: u32,
    pub outgoing: Option<u8>,
    pub reply: Option<u8>,
    // A transfer this Game Boy clocks has shifted its last bit out with no reply to shift in.
    pub stalled: bool,
    // Whether arming a transfer on the external clock stops the emulation, while `parked`,
    // until the other's clock takes it or the host lets it go.
    pub waits: bool,
    pub parked: bool,
    // When the transfer on the external clock was armed: the other's byte shifts in no sooner
    // than a byte's bits take, so a game that arms and then halts is woken.
    pub armed_at: u64,
    // Bytes shifted in from the other Game Boy.
    pub moved: u32,
}

/// A Game Boy's serial port, for carrying its link: from [`GameBoy::serial`].
pub struct SerialPort<'a> {
    gb: &'a mut GameBoy,
}

impl<'a> SerialPort<'a> {
    pub(crate) fn new(gb: &'a mut GameBoy) -> Self {
        Self { gb }
    }

    /// Plugs a cable in, in place of any before, and gives where the other side's bytes come
    /// in. It stays in as cartridges and states change.
    pub fn connect(&mut self) -> LinkSlot {
        let slot = LinkSlot::default();
        self.set(Some(slot.clone()));
        slot
    }

    /// Pulls the cable out: a transfer waiting for its answer takes in `0xFF`.
    pub fn disconnect(&mut self) {
        self.set(None);
    }

    fn set(&mut self, slot: Option<LinkSlot>) {
        self.gb.machine.set_link(slot.clone());
        self.gb.link = slot;
    }

    /// The byte for the other Game Boy of a transfer this one clocks, once, and its number.
    pub fn take_outgoing(&mut self) -> Option<(u32, u8)> {
        self.gb.machine.take_link_outgoing()
    }

    /// The other Game Boy's byte for transfer `number`. One for any but the last is ignored.
    pub fn reply(&mut self, number: u32, byte: u8) {
        self.gb.machine.link_reply(number, byte);
    }

    /// Whether a transfer the other side is to clock stops the frame until it does. Off, as it
    /// starts, the frame runs on; turned off, it lets go of one stopped so.
    pub fn set_waits(&mut self, waits: bool) {
        self.gb.machine.set_link_waits(waits);
    }
}

/// Where a serial port's link stands: from [`GameBoy::serial_status`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SerialStatus {
    /// A transfer this side clocks holds the frame up until its reply.
    pub awaiting_reply: bool,
    /// A transfer the other side is to clock holds the frame up ([`SerialPort::set_waits`]).
    pub awaiting_clock: bool,
    /// The other side has clocked that one since, so the frame can run on.
    pub clocked: bool,
    /// How many bytes the other side has clocked in since the cable was plugged in, or a
    /// cartridge or a state last changed.
    pub received: u32,
}

impl SerialStatus {
    pub(crate) fn of(gb: &GameBoy) -> Self {
        let parked = gb.machine.link_parked();
        Self {
            awaiting_reply: gb.machine.link_mid_transfer(),
            awaiting_clock: parked.is_some(),
            clocked: parked == Some(true),
            received: gb.machine.link_moved(),
        }
    }
}

/// A Game Boy's infrared port, for carrying its light: from [`GameBoy::infrared`].
pub struct InfraredPort<'a> {
    gb: &'a mut GameBoy,
}

impl<'a> InfraredPort<'a> {
    pub(crate) fn new(gb: &'a mut GameBoy) -> Self {
        Self { gb }
    }

    /// Puts another side in front of it, dark until told otherwise: only then does this side's
    /// light go out. It stays there as cartridges and states change, but neither tells of the
    /// light: after one does, tell each side of the other's [`InfraredStatus::sending`] anew.
    pub fn connect(&mut self) {
        let now = self.start_over(true);
        // The other side starts from darkness: an LED already on goes out as a change.
        if self.gb.machine.ir_state().1 {
            self.gb.machine.infrared.outgoing.push((now, true));
        }
    }

    /// Takes the other side away: the receiver sees darkness and nothing holds the frame up.
    pub fn disconnect(&mut self) {
        let now = self.start_over(false);
        let infrared = &mut self.gb.machine.infrared;
        infrared.limit = None;
        infrared.incoming.clear();
        infrared.receive(now, false);
    }

    fn start_over(&mut self, linked: bool) -> u64 {
        self.gb.machine.ir_settle();
        self.gb.machine.infrared.linked = linked;
        self.gb.machine.infrared.outgoing.clear();
        self.gb.machine.now()
    }

    /// Appends to `out` the changes to the light this side sends since the last call: the dot
    /// each falls on, and whether the light comes on.
    pub fn take_light(&mut self, out: &mut Vec<(u64, bool)>) {
        out.append(&mut self.gb.machine.infrared.outgoing);
    }

    /// The other side's light changes at dot `at` of this one's. Each change comes after the
    /// last; one that comes late changes the light at once.
    pub fn receive_light(&mut self, at: u64, on: bool) {
        // What has passed is taken in, so a receiver the game never touches keeps no backlog.
        self.gb.machine.ir_settle();
        self.gb.machine.infrared.receive(at, on);
    }

    /// The dot up to which the other side's light is known, where the frame stops while the
    /// receiver is on. `None`, as it starts, lets it run on.
    pub fn set_limit(&mut self, limit: Option<u64>) {
        self.gb.machine.infrared.limit = limit;
    }
}

/// Where an infrared port stands: from [`GameBoy::infrared_status`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct InfraredStatus {
    /// The dot the Game Boy has run to, which the light is timed in. It only goes up, except as
    /// a cartridge or a state changes.
    pub dots: u64,
    /// The receiver is on.
    pub sensing: bool,
    /// This side's light is.
    pub sending: bool,
    /// The frame stopped short at [`InfraredPort::set_limit`]'s dot.
    pub waiting: bool,
}

impl InfraredStatus {
    pub(crate) fn of(gb: &GameBoy) -> Self {
        let (sensing, sending) = gb.machine.ir_state();
        Self {
            dots: gb.machine.now(),
            sensing,
            sending,
            waiting: gb.machine.ir_stalled(),
        }
    }
}

// Dots light takes across a pair, which is how far a side whose receiver is on runs ahead of the
// other: short beside the pulses games send, long enough not to swap sides at every instruction.
const LIGHT_DELAY: i64 = 128;

/// Two Game Boys in one program with a cable between them, facing each other's infrared ports.
///
/// Take states of both between frames, and load both. A state does not carry a byte on its way
/// across, so one taken during a transfer loses it, as if the cable had been jolted.
pub struct LinkedPair {
    /// The two, to press buttons on, look at and listen to. Run them with
    /// [`LinkedPair::run_frame`] alone, and leave their ports to it.
    pub games: [GameBoy; 2],
    // A transfer each clocks that the other has not answered.
    clocked: [Option<(u32, u8)>; 2],
}

impl LinkedPair {
    /// Links the two, whatever they were doing.
    pub fn new(first: GameBoy, second: GameBoy) -> Self {
        let mut games = [first, second];
        for gb in &mut games {
            gb.serial().connect();
            gb.infrared().connect();
        }
        Self {
            games,
            clocked: [None; 2],
        }
    }

    /// Pulls the two apart, to go on alone.
    pub fn into_games(mut self) -> [GameBoy; 2] {
        for gb in &mut self.games {
            gb.serial().disconnect();
            gb.infrared().disconnect();
        }
        self.games
    }

    /// Runs a frame of both. One put in `games` in place of another is linked first.
    pub fn run_frame(&mut self) {
        for gb in &mut self.games {
            if gb.link.is_none() {
                gb.serial().connect();
            }
            if !gb.machine.infrared.linked {
                gb.infrared().connect();
            }
        }
        // The dot each one's frame starts on, by which their dots are told to each other.
        let starts = [0, 1].map(|i| {
            let gb = &self.games[i];
            let begun = if gb.mid_frame() { CYCLES_PER_FRAME as i64 } else { 0 };
            gb.machine.now() as i64 + gb.dot_debt - begun
        });
        for gb in &mut self.games {
            gb.serial().set_waits(true);
            // One let go in the last frame waits again, or it would run through this one and
            // be ready for just the first of the bytes that come in it.
            gb.machine.park_link();
        }
        let mut ended = [false; 2];
        let mut light = Vec::new();
        // A cartridge or a state put in since the last frame changes an LED, or forgets the
        // other's, without a word.
        for (i, other) in [(0, 1), (1, 0)] {
            self.games[i].infrared().take_light(&mut light);
            light.clear();
            let sending = self.games[i].infrared_status().sending;
            let seer = &mut self.games[other];
            if seer.machine.infrared.lit() != sending {
                let now = seer.machine.now();
                seer.infrared().receive_light(now, sending);
            }
        }
        while ended != [true; 2] {
            let before = (self.marks(), ended);
            for (i, other) in [(0, 1), (1, 0)] {
                if ended[i] {
                    continue;
                }
                let known = self.games[other].machine.now() as i64 - starts[other] + LIGHT_DELAY;
                let limit = (!ended[other]).then_some((starts[i] + known) as u64);
                let gb = &mut self.games[i];
                gb.infrared().set_limit(limit);
                ended[i] = gb.run_frame();
                self.clocked[i] = gb.serial().take_outgoing().or(self.clocked[i]);
                gb.infrared().take_light(&mut light);
                for (at, on) in light.drain(..) {
                    let at = at as i64 - starts[i] + starts[other] + LIGHT_DELAY;
                    self.games[other].infrared().receive_light(at as u64, on);
                }
                self.carry();
            }
            if (self.marks(), ended) == before {
                self.let_go();
            }
        }
        for gb in &mut self.games {
            gb.infrared().set_limit(None);
        }
    }

    // What tells that either has moved.
    fn marks(&self) -> [(u64, Option<(u32, u8)>, SerialStatus); 2] {
        [0, 1].map(|i| {
            let gb = &self.games[i];
            (gb.machine.now(), self.clocked[i], gb.serial_status())
        })
    }

    // Swaps the bytes of a transfer one clocks and the other is ready for.
    fn carry(&mut self) {
        for (i, other) in [(0, 1), (1, 0)] {
            // One from before a cartridge or a state changed is no longer waited for.
            let number = self.games[i].machine.link.as_ref().map(|link| link.sent);
            self.clocked[i] = self.clocked[i].filter(|&(sent, _)| Some(sent) == number);
            let slot = self.games[other].link.as_ref();
            if let Some((sent, byte)) = self.clocked[i]
                && let Some(answer) = slot.and_then(|slot| slot.answer(byte))
            {
                self.games[i].serial().reply(sent, answer);
                self.clocked[i] = None;
            }
        }
    }

    // Neither can move: one that clocks a transfer the other was not ready for in time takes in
    // ones, as from an empty port; else none is coming for one that waits to be clocked, which
    // runs on, still ready.
    fn let_go(&mut self) {
        let mut answered = false;
        for (gb, clocked) in self.games.iter_mut().zip(&mut self.clocked) {
            if let Some(link) = gb.machine.link.as_ref().filter(|link| link.stalled) {
                let sent = link.sent;
                gb.serial().reply(sent, 0xFF);
                *clocked = None;
                answered = true;
            }
        }
        if !answered {
            for gb in &mut self.games {
                gb.serial().set_waits(false);
            }
        }
    }
}
